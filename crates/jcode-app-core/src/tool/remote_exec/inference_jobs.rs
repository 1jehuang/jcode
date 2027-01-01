//! Device-owned inference. One table belongs to one application attachment,
//! not to a TCP connection or a process-wide session name. Only PendingWorker
//! can carry the table onto an authenticated replacement connection.
use super::*;
use crate::message::StreamEvent;
use std::collections::{HashSet, VecDeque};
use std::sync::Weak;
use tokio::time::{Duration, Instant};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

pub(super) const GRACE: Duration = Duration::from_secs(30);
const MAX_JOBS: usize = 16;
const MAX_IDS: usize = 100_000;
const MAX_EVENTS: usize = 8192;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL: usize = 32 * 1024 * 1024;

type Writer = mpsc::UnboundedSender<Frame>;

// Deliberately not a nested Frame. A retained item can never carry an Infer,
// a command or a transport control. Both JSON and Form use the same schema.
#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Part {
    Event {
        event: Box<StreamEvent>,
        input_includes_cache: Option<bool>,
    },
    Callback {
        request_id: String,
        tool_name: String,
        input: Value,
    },
    End {
        error: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Answer {
    pub request_id: String,
    pub content: String,
    pub is_error: bool,
}

impl Part {
    pub(super) fn frame(self, id: u64) -> Frame {
        match self {
            Self::Event {
                event,
                input_includes_cache,
            } => Frame::InferEvent {
                id,
                event,
                input_includes_cache,
            },
            Self::Callback {
                request_id,
                tool_name,
                input,
            } => Frame::InferCallback {
                id,
                request_id,
                tool_name,
                input,
            },
            Self::End { error } => Frame::InferEnd { id, error },
        }
    }
}

/// The ordinary path still streams directly to its socket. A job task holds
/// only a weak table reference: dropping the turn aborts it, not vice versa.
pub(super) enum Output {
    Direct(Writer),
    Job(Weak<InferenceJobs>, u64),
}
impl Output {
    pub(super) fn send(&self, frame: Frame) -> Result<(), ()> {
        let (owner, id) = match self {
            Self::Direct(writer) => return writer.send(frame).map_err(|_| ()),
            Self::Job(owner, id) => (owner, *id),
        };
        let part = match frame {
            Frame::InferEvent {
                event,
                input_includes_cache,
                ..
            } => Part::Event {
                event,
                input_includes_cache,
            },
            Frame::InferCallback {
                request_id,
                tool_name,
                input,
                ..
            } => Part::Callback {
                request_id,
                tool_name,
                input,
            },
            Frame::InferEnd { error, .. } => Part::End { error },
            _ => return Err(()),
        };
        owner.upgrade().ok_or(())?.publish(id, part)
    }
}

struct Job {
    _task: AbortOnDropHandle<()>,
    lifetime: CancellationToken,
    callbacks: worker_callbacks::ReturnPaths,
    // A weak writer never keeps a dead socket's flush loop alive.
    writer: Option<mpsc::WeakUnboundedSender<Frame>>,
    expires: Option<Instant>,
    events: VecDeque<(Part, usize)>,
    bytes: usize,
    produced: u64,
    acked: u64,
    terminal: bool,
    callback: Option<(u64, String)>,
    answered: Option<(u64, String)>,
}

impl Job {
    fn send(&self, frame: Frame) {
        if let Some(writer) = self.writer.as_ref().and_then(|w| w.upgrade()) {
            // A failed send is not a failed inference. The item stays in the
            // journal until the original reader acknowledges its sequence.
            if writer.send(frame).is_err() {
                crate::logging::debug(
                    "Inference writer closed; retaining the unacknowledged suffix",
                );
            }
        }
    }

    fn acknowledge(&mut self, id: u64, through: u64, answer: Option<Answer>) -> Result<()> {
        anyhow::ensure!(
            (self.acked..=self.produced).contains(&through),
            "invalid inference prefix"
        );
        if let Some(answer) = answer {
            // A reply may have crossed the lost link. A subsequent callback
            // can already be queued, so keep these two identities separate.
            let key = (through, answer.request_id.clone());
            if self.answered.as_ref() != Some(&key) {
                anyhow::ensure!(
                    self.callback.as_ref() == Some(&key),
                    "wrong inference callback"
                );
                self.callbacks
                    .deliver(id, answer.request_id, answer.content, answer.is_error)?;
                self.answered = self.callback.take();
            }
        }
        while self.acked < through {
            let (_, bytes) = self
                .events
                .pop_front()
                .context("missing inference prefix")?;
            self.bytes -= bytes;
            self.acked += 1;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Table {
    jobs: HashMap<u64, Job>,
    // Keep tombstones for the attachment, including cancelled and expired IDs.
    seen: HashSet<u64>,
}

pub(crate) struct InferenceJobs {
    pub(super) pin: uuid::Uuid,
    state: StdMutex<Table>,
}
impl Default for InferenceJobs {
    fn default() -> Self {
        Self {
            pin: uuid::Uuid::new_v4(),
            state: StdMutex::default(),
        }
    }
}

// A closed transport cannot deliver this notice, but must not revoke
// unrelated jobs which are about to detach on the same I/O failure.
fn unavailable(writer: &Writer, id: u64) -> Result<()> {
    if writer.send(Frame::InferGone { id }).is_err() {
        crate::logging::debug("Inference writer closed before unavailable notice");
    }
    Ok(())
}

impl InferenceJobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, Table> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, id: u64, part: Part) -> Result<(), ()> {
        let size = serde_json::to_vec(&part)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        let mut state = self.lock();
        let total = state.jobs.values().map(|j| j.bytes).sum::<usize>();
        let job = state.jobs.get_mut(&id).ok_or(())?;
        if job.terminal || job.lifetime.is_cancelled() {
            return Err(());
        }
        if job.events.len() >= MAX_EVENTS
            || size > MAX_BYTES - job.bytes
            || size > MAX_TOTAL - total
            || job
                .expires
                .is_some_and(|deadline| deadline <= Instant::now())
        {
            // Never evict a prefix and pretend that a truncated stream ended.
            job.send(Frame::InferGone { id });
            state.jobs.remove(&id);
            return Err(());
        }
        job.produced += 1;
        let seq = job.produced;
        if let Part::Callback { request_id, .. } = &part {
            job.callback = Some((seq, request_id.clone()));
        }
        job.terminal = matches!(part, Part::End { .. });
        job.bytes += size;
        job.events.push_back((part.clone(), size));
        job.send(Frame::InferPart { id, seq, part });
        Ok(())
    }

    pub(super) fn start<F>(
        self: &Arc<Self>,
        id: u64,
        writer: &Writer,
        callbacks: worker_callbacks::ReturnPaths,
        lifetime: CancellationToken,
        future: F,
    ) -> Result<()>
    where
        F: std::future::Future<Output = u64> + Send + 'static,
    {
        let mut state = self.lock();
        anyhow::ensure!(
            state.seen.len() < MAX_IDS && state.seen.insert(id),
            "repeated inference start"
        );
        if state.jobs.len() >= MAX_JOBS {
            return unavailable(writer, id);
        }
        // Publication and registration share this lock, even for a provider
        // that immediately returns an error or a cached response.
        let weak = Arc::downgrade(self);
        let live = lifetime.clone();
        let task = tokio::spawn(async move {
            use futures::FutureExt;
            // Revoke even a completed but unacknowledged result when its
            // owning desktop turn ends. No strong cycle through the table.
            tokio::select! {
                biased;
                _ = live.cancelled() => (),
                result = std::panic::AssertUnwindSafe(future).catch_unwind() => {
                    if result.is_ok() { live.cancelled().await; }
                }
            }
            if let Some(pool) = weak.upgrade()
                && let Some(job) = pool.lock().jobs.remove(&id)
                && !job.terminal
            {
                job.send(Frame::InferGone { id });
            }
        });
        state.jobs.insert(
            id,
            Job {
                _task: AbortOnDropHandle::new(task),
                lifetime,
                callbacks,
                writer: Some(writer.downgrade()),
                expires: None,
                events: VecDeque::new(),
                bytes: 0,
                produced: 0,
                acked: 0,
                terminal: false,
                callback: None,
                answered: None,
            },
        );
        Ok(())
    }

    pub(super) fn cancel(&self, id: u64) {
        self.lock().jobs.remove(&id);
    }

    pub(super) fn acknowledge(&self, id: u64, through: u64, answer: Option<Answer>) -> Result<()> {
        let mut state = self.lock();
        let Some(job) = state.jobs.get_mut(&id) else {
            // Buffered acknowledgements can cross a journal overflow.
            anyhow::ensure!(
                state.seen.contains(&id),
                "unknown inference acknowledgement"
            );
            return Ok(());
        };
        anyhow::ensure!(job.writer.is_some(), "detached inference acknowledgement");
        job.acknowledge(id, through, answer)?;
        if job.terminal && job.acked == job.produced {
            state.jobs.remove(&id);
        }
        Ok(())
    }

    pub(super) fn resume(
        &self,
        id: u64,
        through: u64,
        answer: Option<Answer>,
        writer: &Writer,
    ) -> Result<()> {
        let mut state = self.lock();
        let Some(job) = state.jobs.get_mut(&id) else {
            return unavailable(writer, id);
        };
        anyhow::ensure!(job.writer.is_none(), "inference is already attached");
        if job.lifetime.is_cancelled()
            || !job
                .expires
                .is_some_and(|deadline| Instant::now() < deadline)
        {
            state.jobs.remove(&id);
            return unavailable(writer, id);
        }
        job.acknowledge(id, through, answer)?;
        anyhow::ensure!(
            !job.terminal || through < job.produced,
            "already consumed inference"
        );
        job.writer = Some(writer.downgrade());
        job.expires = None;
        // No interleaving of newly produced events with the retained suffix.
        for (i, (part, _)) in job.events.iter().enumerate() {
            job.send(Frame::InferPart {
                id,
                seq: through + i as u64 + 1,
                part: part.clone(),
            });
        }
        Ok(())
    }

    pub(super) fn detach(self: &Arc<Self>) {
        let deadline = Instant::now() + GRACE;
        let mut state = self.lock();
        if state.jobs.is_empty() {
            return;
        }
        for job in state.jobs.values_mut() {
            // Another failed reconnect must not extend an unclaimed job.
            if job.writer.take().is_some() {
                job.expires = Some(deadline);
            }
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(pool) = weak.upgrade() {
                pool.lock()
                    .jobs
                    .retain(|_, job| job.expires.is_none_or(|t| t > Instant::now()));
            }
        });
    }
}

/// Revoke on a cancellation or protocol failure. Only an I/O gap on an
/// admitted socket is allowed to leave a detached job behind.
pub(super) struct Connection(pub Option<Arc<InferenceJobs>>);
impl Connection {
    pub(super) fn lost(&mut self) {
        if let Some(jobs) = self.0.take() {
            jobs.detach();
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(jobs) = &self.0 {
            jobs.lock().jobs.clear();
        }
    }
}

#[cfg(test)]
mod tests;
