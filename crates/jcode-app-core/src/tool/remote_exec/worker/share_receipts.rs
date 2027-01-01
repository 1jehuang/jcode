//! Owner-only, in-memory return path for a short link outage. A fresh
//! connection may take replies from its immediate predecessor, never from
//! itself or an older socket. Supervise live Bash tasks independently from
//! the writer. Never retain a command or title in the completed result cache.
use super::{DeviceLease, Duration, Frame, Instant};
use jcode_serverless::gateway::MobileDevice;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

const KEEP: Duration = Duration::from_secs(60);
const COUNT: usize = 16;
const MAX_BYTES: usize = 64 * 1024;

struct Entry {
    session: String,
    at: Instant,
    frame: Frame,
}

struct Window {
    socket: Uuid,
    lease: DeviceLease,
    entries: VecDeque<Entry>,
    accepts_jobs: bool,
    jobs: HashMap<u64, Job>,
    grace: Option<Grace>,
}

struct Grace {
    until: Instant,
    _watchdog: AbortOnDropHandle<()>,
}

struct Job {
    session: String,
    task: AbortOnDropHandle<u64>,
}

#[derive(Default)]
struct State {
    current: Option<Window>,
    previous: Option<Window>,
}

#[derive(Clone, Default)]
pub(super) struct Cache(Arc<Mutex<State>>);

// Never reuse partially modified authorizations or receipts after a panic.
// Dropping both windows also cancels every outstanding command.
fn lock_state(cache: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    cache.lock().unwrap_or_else(|poison| {
        let mut state = poison.into_inner();
        *state = State::default();
        cache.clear_poison();
        state
    })
}

impl Cache {
    pub(super) fn clear(&self) {
        *lock_state(&self.0) = State::default();
    }

    pub(super) fn origin(&self) -> Option<Uuid> {
        let state = lock_state(&self.0);
        let current = state.current.as_ref()?;
        (!current.lease.remaining().is_zero()).then_some(current.socket)
    }

    pub(super) fn enabled(&self) -> bool {
        self.origin().is_some()
    }

    pub(super) fn connected(&self, socket: Uuid, lease: DeviceLease, accepts_jobs: bool) {
        let mut state = lock_state(&self.0);
        if let Some(old) = &mut state.current {
            if !accepts_jobs || old.grace.as_ref().is_none_or(|g| Instant::now() >= g.until) {
                old.accepts_jobs = false;
                old.jobs.clear();
            }
        }
        state.previous = state.current.replace(Window {
            socket,
            lease,
            entries: VecDeque::new(),
            accepts_jobs,
            jobs: HashMap::new(),
            grace: None,
        });
    }

    /// Transfer ownership of a single accepted command, not permission to
    /// launch another. Older peers and excess concurrent calls keep their
    /// original socket-scoped cancellation policy.
    pub(super) fn start<F>(&self, id: u64, session: &str, work: F) -> Result<(), F>
    where
        F: Future<Output = u64> + Send + 'static,
    {
        let mut state = lock_state(&self.0);
        let Some(window) = state.current.as_mut() else {
            return Err(work);
        };
        window.jobs.retain(|_, job| !job.task.is_finished());
        if !window.accepts_jobs
            || window.lease.remaining().is_zero()
            || window.jobs.len() >= COUNT
            || window.jobs.contains_key(&id)
            || window.grace.is_some()
        {
            return Err(work);
        }
        window.jobs.insert(
            id,
            Job {
                session: session.to_owned(),
                task: AbortOnDropHandle::new(tokio::spawn(work)),
            },
        );
        Ok(())
    }

    pub(super) fn cancel(&self, id: u64) {
        if let Some(window) = lock_state(&self.0).current.as_mut() {
            window.jobs.remove(&id);
            window.entries.retain(
                |entry| !matches!(&entry.frame, Frame::Result { id: old, .. } if *old == id),
            );
        }
    }

    pub(super) fn cancel_previous(&self, id: u64, session: &str) {
        let mut state = lock_state(&self.0);
        if let Some(window) = state.previous.as_mut()
            && window
                .jobs
                .get(&id)
                .is_some_and(|job| job.session == session)
        {
            window.jobs.remove(&id);
        }
    }

    /// An orphan can survive only a brief I/O gap, never a second rotation,
    /// original grant expiry, logout, sleep or a failed protocol check.
    pub(super) fn disconnected(&self) {
        let mut state = lock_state(&self.0);
        // A second loss cannot carry an unclaimed grandparent job forward.
        state.previous = None;
        let Some(window) = state.current.as_mut() else {
            return;
        };
        window.jobs.retain(|_, job| !job.task.is_finished());
        if window.jobs.is_empty() || window.grace.is_some() {
            return;
        }
        let socket = window.socket;
        let until = Instant::now() + MobileDevice::RECONNECT.min(window.lease.remaining());
        let weak = Arc::downgrade(&self.0);
        let watchdog = tokio::spawn(async move {
            tokio::time::sleep_until(until).await;
            if let Some(cache) = weak.upgrade() {
                let mut state = lock_state(&cache);
                let State { current, previous } = &mut *state;
                for window in [current, previous].into_iter().flatten() {
                    if window.socket == socket {
                        window.jobs.clear();
                    }
                }
            }
        });
        window.grace = Some(Grace {
            until,
            _watchdog: AbortOnDropHandle::new(watchdog),
        });
    }

    /// The new connection can only wait for the old execution. Moving the
    /// handle into that wait makes Cancel and a second EOF abort it again.
    pub(super) fn lookup(
        &self,
        id: u64,
        session: String,
    ) -> impl Future<Output = Frame> + Send + use<> {
        let pending = {
            let mut state = lock_state(&self.0);
            state.previous.as_mut().and_then(|window| {
                if window.jobs.get(&id)?.session != session {
                    return None;
                }
                let job = window.jobs.remove(&id)?;
                // Do not race a delayed watchdog on a busy executor.
                if Instant::now() >= window.grace.as_ref()?.until {
                    return None;
                }
                Some((job, window.lease.clone()))
            })
        };
        let cache = self.clone();
        async move {
            if let Some((job, lease)) = pending {
                if lease.remaining().is_zero()
                    || !matches!(
                        tokio::time::timeout(lease.remaining(), job.task).await, Ok(Ok(done)) if done == id
                    )
                {
                    return Frame::ReceiptMiss { id };
                }
            }
            cache
                .take(id, &session)
                .unwrap_or(Frame::ReceiptMiss { id })
        }
    }

    // Keep at most two windows of 1 MiB each. Cap before copying and bind
    // the writer at admission, so a late task cannot write to a new socket.
    pub(super) fn recorder(&self, session: &str) -> Option<impl FnOnce(&Frame) + Send + use<>> {
        let socket = self.origin()?;
        let cache = Arc::downgrade(&self.0);
        let session = session.to_owned();
        Some(move |frame: &Frame| {
            let Frame::Result {
                id,
                output,
                metadata,
                ..
            } = frame
            else {
                return;
            };
            if !frame.completed_owner_bash() || output.len() + session.len() > MAX_BYTES {
                return;
            }
            let Some(cache) = cache.upgrade() else { return };
            let mut state = lock_state(&cache);
            let State { current, previous } = &mut *state;
            let window = current.as_mut().filter(|w| w.socket == socket).or_else(|| {
                previous
                    .as_mut()
                    .filter(|w| w.socket == socket && w.accepts_jobs)
            });
            let Some(window) = window else {
                return;
            };
            if window.lease.remaining().is_zero() {
                return;
            }
            if window.entries.len() == COUNT {
                window.entries.pop_front();
            }
            window.entries.push_back(Entry {
                session,
                at: Instant::now(),
                frame: Frame::Result {
                    id: *id,
                    output: output.clone(),
                    title: None,
                    metadata: metadata.clone(),
                    images: Vec::new(),
                    error: None,
                },
            });
        })
    }

    pub(super) fn take(&self, id: u64, session: &str) -> Option<Frame> {
        let mut state = lock_state(&self.0);
        if state.current.as_ref()?.lease.remaining().is_zero() {
            return None;
        }
        let previous = state.previous.as_mut()?;
        if previous.lease.remaining().is_zero() {
            return None;
        }
        let index = previous.entries.iter().position(|entry| {
            entry.at.elapsed() < KEEP
                && entry.session == session
                && matches!(&entry.frame, Frame::Result { id: old, .. } if *old == id)
        })?;
        Some(previous.entries.remove(index)?.frame)
    }

    // Expire idle output too. A lookup independently checks both deadlines.
    pub(super) async fn expire_idle(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let mut state = lock_state(&self.0);
            let State { current, previous } = &mut *state;
            for window in [current, previous].into_iter().flatten() {
                window
                    .entries
                    .retain(|e| e.at.elapsed() < KEEP && !window.lease.remaining().is_zero());
            }
        }
    }
}

#[cfg(test)]
#[path = "share_job_tests.rs"]
mod job_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn poisoned_cache_revokes_both_generations() {
        let cache = Cache::default();
        for _ in 0..2 {
            let expires = SystemTime::now() + Duration::from_secs(60);
            cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        }
        let broken = cache.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = broken.0.lock().unwrap();
                panic!("interrupted receipt update");
            })
            .join()
            .is_err()
        );
        assert!(!cache.enabled());
        assert!(cache.0.lock().unwrap().previous.is_none());
    }

    fn reply(id: u64) -> Frame {
        Frame::Result {
            id,
            output: "done".into(),
            title: None,
            metadata: Some(serde_json::json!({"exit_code":0})),
            images: vec![],
            error: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn receipts_are_scoped_single_use_bounded_and_only_one_hop() {
        let cache = Cache::default();
        assert!(cache.recorder("a").is_none());
        let expires = SystemTime::now() + Duration::from_secs(300);
        cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        for id in 1..=COUNT as u64 + 1 {
            cache.recorder("a").unwrap()(&reply(id));
        }
        let late = cache.recorder("a").unwrap();
        assert!(cache.take(2, "a").is_none());
        cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        late(&reply(100));
        assert!(cache.take(1, "a").is_none());
        assert!(cache.take(2, "b").is_none());
        assert!(cache.take(2, "a").is_some());
        assert!(cache.take(2, "a").is_none());
        cache.recorder("a").unwrap()(&reply(4));
        cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        assert!(cache.take(100, "a").is_none());
        assert!(cache.take(3, "a").is_none());
        tokio::time::advance(KEEP).await;
        assert!(cache.take(4, "a").is_none());
    }

    #[test]
    fn no_recovery_of_unconfirmed_results_or_expired_leases() {
        let cache = Cache::default();
        let expires = SystemTime::now() + Duration::from_secs(60);
        cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        for metadata in [
            None,
            Some(serde_json::json!({"exit_code":0,"background":true})),
            Some(serde_json::json!({"exit_code":"0"})),
            Some(serde_json::json!({"bash_outcome_unknown":true})),
        ] {
            let mut frame = reply(1);
            if let Frame::Result { metadata: m, .. } = &mut frame {
                *m = metadata;
            }
            cache.recorder("a").unwrap()(&frame);
        }
        let mut big = reply(2);
        if let Frame::Result { output, .. } = &mut big {
            *output = "z".repeat(MAX_BYTES);
        }
        cache.recorder("a").unwrap()(&big);
        let mut titled = reply(4);
        if let Frame::Result { title, .. } = &mut titled {
            *title = Some("x".repeat(MAX_BYTES));
        }
        cache.recorder("a").unwrap()(&titled);
        cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        assert!(cache.take(1, "a").is_none());
        assert!(cache.take(2, "a").is_none());
        assert!(matches!(
            cache.take(4, "a"),
            Some(Frame::Result { title: None, .. })
        ));
        cache.recorder("a").unwrap()(&reply(3));
        cache.0.lock().unwrap().current.as_mut().unwrap().lease =
            DeviceLease::new(SystemTime::UNIX_EPOCH, false);
        assert!(cache.recorder("a").is_none());
        cache.connected(Uuid::new_v4(), DeviceLease::new(expires, false), false);
        assert!(cache.take(3, "a").is_none());
    }
}
