use super::{
    MAX_PERSISTED_PROMPTS, append_snapshot_locked, append_submission_locked, backfill_history,
    cap_history, load_from_path, read_history,
};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, MutexGuard, Weak,
    atomic::{AtomicU64, Ordering},
};

pub(super) enum PromptHistoryWrite {
    Submission(PathBuf, String),
    Backfill(PathBuf, Vec<String>),
}

impl PromptHistoryWrite {
    fn path(&self) -> &Path {
        match self {
            Self::Submission(path, _) | Self::Backfill(path, _) => path,
        }
    }
}

struct Job {
    write: PromptHistoryWrite,
    persisted: AtomicU64,
}

const MAX_FAILED_BYTES: usize = 64 * 1024 * 1024;
const MAX_FAILED_JOURNALS: usize = 8;
// Captured cold loads must not replay entries evicted from retry retention.
const RETIRED: u64 = u64::MAX;

impl Job {
    fn retained_bytes(&self) -> usize {
        let overhead = std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>();
        match &self.write {
            PromptHistoryWrite::Submission(path, text) => overhead
                .saturating_add(path.capacity())
                .saturating_add(text.capacity()),
            PromptHistoryWrite::Backfill(path, entries) => entries.iter().fold(
                overhead.saturating_add(path.capacity()).saturating_add(
                    entries
                        .capacity()
                        .saturating_mul(std::mem::size_of::<String>()),
                ),
                |bytes, entry| bytes.saturating_add(entry.capacity()),
            ),
        }
    }
}

#[derive(Default)]
struct Recall {
    path: Option<PathBuf>,
    covered: u64,
    saved: Option<(u64, Vec<String>)>,
}

fn lock_recall(recall: &Mutex<Recall>) -> MutexGuard<'_, Recall> {
    match recall.lock() {
        Ok(state) => state,
        Err(error) => {
            crate::logging::warn("prompt history: recovering poisoned recall state");
            error.into_inner()
        }
    }
}

/// One owned writer preserves order and drains accepted writes at App teardown.
#[derive(Default)]
pub(super) struct PromptHistoryWriter {
    sender: Option<std::sync::mpsc::Sender<Arc<Job>>>,
    pending: Vec<Weak<Job>>,
    failed: Vec<Arc<Job>>,
    worker: Option<std::thread::JoinHandle<Vec<Arc<Job>>>>,
    revision: Arc<AtomicU64>,
    recall: Arc<Mutex<Recall>>,
    #[cfg(test)]
    pub(super) before_load: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(test)]
    pub(super) after_load: Option<Box<dyn FnOnce() + Send>>,
}

impl PromptHistoryWriter {
    pub(super) fn finish(&mut self) {
        drop(self.sender.take());
        if let Some(worker) = self.worker.take() {
            match worker.join() {
                Ok(failed) => {
                    let newer = std::mem::take(&mut self.failed);
                    for job in failed.into_iter().chain(newer) {
                        Self::retain_failed(&mut self.failed, job);
                    }
                }
                Err(_) => crate::logging::warn(
                    "prompt history: writer failed while draining accepted writes",
                ),
            }
        }
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(super) fn bind(&self, path: Option<PathBuf>) {
        let previous = {
            let mut recall = lock_recall(&self.recall);
            if recall.path == path {
                return;
            }
            recall.path = path;
            recall.covered = 0;
            recall.saved.take()
        };
        drop(previous);
    }

    fn capture(&mut self) -> Vec<Arc<Job>> {
        self.pending.retain(|job| job.strong_count() > 0);
        self.pending.iter().filter_map(Weak::upgrade).collect()
    }

    fn replay(
        path: &Path,
        mut history: Vec<String>,
        jobs: &[Arc<Job>],
        covered: u64,
    ) -> Vec<String> {
        for job in jobs {
            let persisted = job.persisted.load(Ordering::Acquire);
            if job.write.path() != path
                || persisted == RETIRED
                || (persisted != 0 && persisted <= covered)
            {
                continue;
            }
            match &job.write {
                PromptHistoryWrite::Submission(_, text) => {
                    history.retain(|entry| entry != text);
                    history.push(text.clone());
                    cap_history(&mut history);
                }
                PromptHistoryWrite::Backfill(_, entries) => {
                    history = backfill_history(&history, entries.clone());
                }
            }
        }
        history
    }

    /// Cold session loading never waits on the journal's write lock.
    pub(super) fn load(&mut self, path: &Path) -> (Vec<String>, u64) {
        let pending = self.capture();
        let mut revision = self.revision();
        #[cfg(test)]
        if let Some(hook) = self.before_load.take() {
            hook();
        }
        loop {
            let history = load_from_path(path);
            #[cfg(test)]
            if let Some(hook) = self.after_load.take() {
                hook();
            }
            let after = self.revision();
            if after != revision {
                // Each retry observes completed accepted work; it never waits for a lock.
                revision = after;
                continue;
            }
            let discarded = {
                let mut recall = lock_recall(&self.recall);
                if recall.path.as_deref() == Some(path) {
                    recall.covered = recall.covered.max(revision);
                    if recall
                        .saved
                        .as_ref()
                        .is_some_and(|(saved, _)| *saved <= revision)
                    {
                        recall.saved.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            drop(discarded);
            return (Self::replay(path, history, &pending, revision), revision);
        }
    }

    pub(super) fn take_saved(&mut self, path: &Path) -> Option<(Vec<String>, u64)> {
        let pending = self.capture();
        let (revision, history) = {
            let mut recall = lock_recall(&self.recall);
            if recall.path.as_deref() != Some(path) {
                return None;
            }
            let saved = recall.saved.take()?;
            if saved.0 <= recall.covered {
                return None;
            }
            recall.covered = saved.0;
            saved
        };
        Some((Self::replay(path, history, &pending, revision), revision))
    }

    fn persist(job: &Job, revision: &AtomicU64, recall: &Mutex<Recall>) -> bool {
        let path = job.write.path();
        let saved =
            match &job.write {
                PromptHistoryWrite::Submission(_, text) => append_submission_locked(path, text)
                    .map(|lock| {
                        let history = match read_history(path) {
                            Ok(history) => Some(history),
                            Err(error) => {
                                crate::logging::warn(&format!(
                                    "prompt history: cannot read saved journal: {error}"
                                ));
                                None
                            }
                        };
                        (lock, history)
                    }),
                PromptHistoryWrite::Backfill(_, entries) => append_snapshot_locked(path, entries)
                    .map(|(lock, history)| (lock, Some(history))),
            };
        let Some((_lock, history)) = saved else {
            return false;
        };
        // Publish coverage before releasing the file lock, so another client cannot overtake the ack.
        let revision = revision.fetch_add(1, Ordering::Release) + 1;
        job.persisted.store(revision, Ordering::Release);
        if let Some(history) = history {
            let previous = {
                let mut recall = lock_recall(recall);
                if recall.path.as_deref() == Some(path) && revision > recall.covered {
                    recall.saved.replace((revision, history))
                } else {
                    None
                }
            };
            drop(previous);
        }
        true
    }

    fn retain_failed(failed: &mut Vec<Arc<Job>>, job: Arc<Job>) {
        failed.push(job);
        let mut discarded = 0;
        {
            let mut journals = std::collections::HashSet::new();
            for job in failed.iter().rev() {
                let path = job.write.path();
                if journals.contains(path) || journals.len() < MAX_FAILED_JOURNALS {
                    journals.insert(path);
                } else {
                    job.persisted.store(RETIRED, Ordering::Release);
                }
            }
        }
        let (mut bytes, mut count) = (0usize, 0usize);
        for job in failed.iter().rev() {
            if job.persisted.load(Ordering::Acquire) == 0 {
                let size = job.retained_bytes();
                if count < MAX_PERSISTED_PROMPTS && size <= MAX_FAILED_BYTES - bytes {
                    bytes += size;
                    count += 1;
                } else {
                    job.persisted.store(RETIRED, Ordering::Release);
                    // Preserve a contiguous newest tail once its byte budget is exhausted.
                    if size <= MAX_FAILED_BYTES {
                        count = MAX_PERSISTED_PROMPTS;
                    }
                }
            }
        }
        failed.retain(|job| {
            let keep = job.persisted.load(Ordering::Acquire) == 0;
            if !keep {
                discarded += 1;
            }
            keep
        });
        if discarded != 0 {
            crate::logging::warn(
                "prompt history: evicting older unsaved recall beyond retry limits",
            );
        }
    }

    pub(super) fn enqueue(&mut self, write: PromptHistoryWrite) {
        self.pending.retain(|job| job.strong_count() > 0);
        let job = Arc::new(Job {
            write,
            persisted: AtomicU64::new(0),
        });
        self.pending.push(Arc::downgrade(&job));
        if self.sender.is_none() {
            let (sender, receiver) = std::sync::mpsc::channel::<Arc<Job>>();
            let revision = Arc::clone(&self.revision);
            let recall = Arc::clone(&self.recall);
            let mut failed = self.failed.clone();
            let worker = std::thread::Builder::new()
                .name("jcode-prompt-history".into())
                .spawn(move || {
                    for job in receiver {
                        let mut blocked = false;
                        for prior in failed
                            .iter()
                            .filter(|prior: &&Arc<Job>| prior.write.path() == job.write.path())
                        {
                            if !Self::persist(prior, &revision, &recall) {
                                blocked = true;
                                break;
                            }
                        }
                        failed.retain(|prior| prior.persisted.load(Ordering::Acquire) == 0);
                        if blocked || !Self::persist(&job, &revision, &recall) {
                            Self::retain_failed(&mut failed, job);
                        }
                    }
                    failed
                });
            match worker {
                Ok(worker) => {
                    self.failed.clear();
                    self.sender = Some(sender);
                    self.worker = Some(worker);
                }
                Err(error) => {
                    Self::retain_failed(&mut self.failed, job);
                    crate::logging::warn(&format!("prompt history: cannot start writer: {error}"));
                    return;
                }
            }
        }
        // shortcut: queued writes stay in memory; failed retries are bounded, not crash-durable.
        if let Some(sender) = &self.sender
            && let Err(error) = sender.send(job)
        {
            Self::retain_failed(&mut self.failed, error.0);
            crate::logging::warn("prompt history: writer stopped before accepting a write");
            self.finish();
        }
    }
}

impl Drop for PromptHistoryWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
#[path = "prompt_history_failed_tests.rs"]
mod failed_tests;
