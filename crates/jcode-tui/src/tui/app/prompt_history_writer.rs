use super::{
    append_snapshot_to_path, append_to_path, backfill_history, cap_history, load_from_path,
};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, Ordering},
};

pub(super) enum PromptHistoryWrite {
    Submission(PathBuf, String),
    Backfill(PathBuf, Vec<String>),
}

/// One owned writer preserves order and drains accepted writes at App teardown.
#[derive(Default)]
pub(super) struct PromptHistoryWriter {
    sender: Option<std::sync::mpsc::Sender<Arc<PromptHistoryWrite>>>,
    pending: Vec<Weak<PromptHistoryWrite>>,
    worker: Option<std::thread::JoinHandle<()>>,
    revision: Arc<AtomicU64>,
}

impl PromptHistoryWriter {
    pub(super) fn finish(&mut self) {
        drop(self.sender.take());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            crate::logging::warn("prompt history: writer failed while draining accepted writes");
        }
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(super) fn load(&mut self, path: &Path) -> Vec<String> {
        self.pending.retain(|job| job.strong_count() > 0);
        // Capture accepted writes before reading disk, including the in-flight job.
        let pending: Vec<_> = self.pending.iter().filter_map(Weak::upgrade).collect();
        let mut history = load_from_path(path);
        for job in pending {
            match job.as_ref() {
                PromptHistoryWrite::Submission(target, text) if target == path => {
                    history.retain(|entry| entry != text);
                    history.push(text.clone());
                    cap_history(&mut history);
                }
                PromptHistoryWrite::Backfill(target, entries) if target == path => {
                    history = backfill_history(&history, entries.clone());
                }
                _ => {}
            }
        }
        history
    }

    pub(super) fn enqueue(&mut self, job: PromptHistoryWrite) {
        if self.sender.is_none() {
            let (sender, receiver) = std::sync::mpsc::channel::<Arc<PromptHistoryWrite>>();
            let revision = Arc::clone(&self.revision);
            let worker = std::thread::Builder::new()
                .name("jcode-prompt-history".into())
                .spawn(move || {
                    for job in receiver {
                        match job.as_ref() {
                            PromptHistoryWrite::Submission(path, text) => {
                                append_to_path(path, text)
                            }
                            PromptHistoryWrite::Backfill(path, entries) => {
                                drop(append_snapshot_to_path(path, entries));
                            }
                        }
                        revision.fetch_add(1, Ordering::Release);
                    }
                });
            match worker {
                Ok(worker) => {
                    self.sender = Some(sender);
                    self.worker = Some(worker);
                }
                Err(error) => {
                    crate::logging::warn(&format!("prompt history: cannot start writer: {error}"));
                    return;
                }
            }
        }
        self.pending.retain(|job| job.strong_count() > 0);
        let job = Arc::new(job);
        self.pending.push(Arc::downgrade(&job));
        // shortcut: queued writes wait in memory; use a durable spool if indefinite locks must be supported.
        if let Some(sender) = &self.sender
            && sender.send(job).is_err()
        {
            crate::logging::warn("prompt history: writer stopped before accepting a write");
        }
    }
}

impl Drop for PromptHistoryWriter {
    fn drop(&mut self) {
        self.finish();
    }
}
