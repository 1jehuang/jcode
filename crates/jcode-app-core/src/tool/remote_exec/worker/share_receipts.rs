//! Owner-only, in-memory return path for a short link outage. A fresh
//! connection may take replies from its immediate predecessor, never from
//! itself or an older socket. Store only the chat, RPC ID, output and exit
//! status. In particular, Bash titles can contain the full command.
use super::{Duration, Frame, Instant, SystemTime};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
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
    expires: SystemTime,
    entries: VecDeque<Entry>,
}

#[derive(Default)]
struct State {
    current: Option<Window>,
    previous: Option<Window>,
}

#[derive(Default)]
pub(super) struct Cache(Arc<Mutex<State>>);

impl Cache {
    pub(super) fn clear(&self) {
        *self.0.lock().unwrap() = State::default();
    }

    pub(super) fn origin(&self) -> Option<Uuid> {
        let state = self.0.lock().unwrap();
        let current = state.current.as_ref()?;
        (SystemTime::now() < current.expires).then_some(current.socket)
    }

    pub(super) fn enabled(&self) -> bool {
        self.origin().is_some()
    }

    pub(super) fn connected(&self, socket: Uuid, expires: SystemTime) {
        let mut state = self.0.lock().unwrap();
        state.previous = state.current.replace(Window {
            socket,
            expires,
            entries: VecDeque::new(),
        });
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
            let mut state = cache.lock().unwrap();
            let Some(window) = state.current.as_mut() else {
                return;
            };
            if window.socket != socket || SystemTime::now() >= window.expires {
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
        let mut state = self.0.lock().unwrap();
        let previous = state.previous.as_mut()?;
        if SystemTime::now() >= previous.expires {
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
            let mut state = self.0.lock().unwrap();
            let State { current, previous } = &mut *state;
            for window in [current, previous].into_iter().flatten() {
                window
                    .entries
                    .retain(|e| e.at.elapsed() < KEEP && SystemTime::now() < window.expires);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        cache.connected(Uuid::new_v4(), expires);
        for id in 1..=COUNT as u64 + 1 {
            cache.recorder("a").unwrap()(&reply(id));
        }
        let late = cache.recorder("a").unwrap();
        assert!(cache.take(2, "a").is_none());
        cache.connected(Uuid::new_v4(), expires);
        late(&reply(100));
        assert!(cache.take(1, "a").is_none());
        assert!(cache.take(2, "b").is_none());
        assert!(cache.take(2, "a").is_some());
        assert!(cache.take(2, "a").is_none());
        cache.recorder("a").unwrap()(&reply(4));
        cache.connected(Uuid::new_v4(), expires);
        assert!(cache.take(100, "a").is_none());
        assert!(cache.take(3, "a").is_none());
        tokio::time::advance(KEEP).await;
        assert!(cache.take(4, "a").is_none());
    }

    #[test]
    fn no_recovery_of_unconfirmed_results_or_expired_leases() {
        let cache = Cache::default();
        let expires = SystemTime::now() + Duration::from_secs(60);
        cache.connected(Uuid::new_v4(), expires);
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
        cache.connected(Uuid::new_v4(), expires);
        assert!(cache.take(1, "a").is_none());
        assert!(cache.take(2, "a").is_none());
        assert!(matches!(
            cache.take(4, "a"),
            Some(Frame::Result { title: None, .. })
        ));
        cache.recorder("a").unwrap()(&reply(3));
        cache.0.lock().unwrap().current.as_mut().unwrap().expires = SystemTime::UNIX_EPOCH;
        assert!(cache.recorder("a").is_none());
        cache.connected(Uuid::new_v4(), expires);
        assert!(cache.take(3, "a").is_none());
    }
}
