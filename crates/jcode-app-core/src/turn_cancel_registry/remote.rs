//! Explicit user cancellation for remotely owned turns.
//!
//! Connection loss and dropping a request are deliberately not cancellation.
//! Callbacks must capture a unique remote turn token, never merely a session ID,
//! so a delayed cancellation cannot interrupt the next turn.

use jcode_agent_runtime::InterruptSignal;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

type Delivery = tokio::task::JoinHandle<bool>;
type Callback = Arc<dyn Fn() -> Option<Delivery> + Send + Sync>;
type Entries = HashMap<String, Vec<(u64, Callback)>>;
static CALLBACKS: LazyLock<Mutex<Entries>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

pub struct RemoteCancelGuard(u64);

/// Register only while the corresponding remote request is in flight.
pub fn register(session_id: &str, callback: Arc<dyn Fn() + Send + Sync>) -> RemoteCancelGuard {
    register_with_delivery(
        session_id,
        Arc::new(move || {
            callback();
            None
        }),
    )
}

pub(crate) fn register_with_delivery(session_id: &str, callback: Callback) -> RemoteCancelGuard {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    CALLBACKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(session_id.to_string())
        .or_default()
        .push((token, callback));
    RemoteCancelGuard(token)
}

/// Signal remote turns only in response to an explicit user Stop.
/// Callbacks run outside the lock and should enqueue bounded network work.
pub fn fire(session_id: &str) {
    fire_with_signals(session_id, &[]);
}

pub(crate) fn fire_with_signals(session_id: &str, signals: &[InterruptSignal]) {
    // A daemon stays alive after the turn exits. Detach the bounded sends.
    drop(dispatch(session_id, signals));
}

/// A one-shot client must not tear down its runtime while Stop is in flight.
/// Acceptance acknowledges the request only, not the outcome of any tools.
pub async fn fire_and_wait(session_id: &str) -> bool {
    let deliveries = dispatch(session_id, &[]);
    let mut accepted = !deliveries.is_empty();
    for delivery in deliveries {
        accepted &= delivery.await.unwrap_or(false);
    }
    accepted
}

fn dispatch(session_id: &str, signals: &[InterruptSignal]) -> Vec<Delivery> {
    // A local wake can immediately drop the relay and unregister its Stop,
    // or even let a new turn register. Pin only the original callbacks while
    // publishing the flags that a later submission must check after registration.
    let mut wakes = Vec::with_capacity(signals.len());
    let entries = CALLBACKS.lock().unwrap_or_else(|error| error.into_inner());
    let callbacks: Vec<Callback> = entries
        .get(session_id)
        .into_iter()
        .flatten()
        .map(|(_, callback)| Arc::clone(callback))
        .collect();
    wakes.extend(signals.iter().map(InterruptSignal::fire_deferred));
    drop(entries);
    drop(wakes);
    callbacks
        .into_iter()
        .filter_map(|callback| callback())
        .collect()
}

pub fn rename(old_id: &str, new_id: &str) {
    if old_id == new_id {
        return;
    }
    let mut callbacks = CALLBACKS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(entries) = callbacks.remove(old_id) {
        callbacks
            .entry(new_id.to_string())
            .or_default()
            .extend(entries);
    }
}

impl Drop for RemoteCancelGuard {
    fn drop(&mut self) {
        CALLBACKS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|_, entries| {
                entries.retain(|(token, _)| *token != self.0);
                !entries.is_empty()
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn interactive_stop_targets_the_relay_that_was_live_before_local_wake() {
        use std::task::{Context, Wake, Waker};

        const SESSION: &str = "remote_cancel_retiring_relay";
        // A notified stream can drop its registration on a different runtime
        // thread before request_cancel resumes. Run that interleaving inline.
        struct Retire {
            guard: Mutex<Option<RemoteCancelGuard>>,
        }
        impl Wake for Retire {
            fn wake(self: Arc<Self>) {
                let mut guard = self.guard.lock().unwrap();
                drop(guard.take());
                *guard = Some(register(
                    SESSION,
                    Arc::new(|| panic!("stopped the next turn")),
                ));
            }
        }

        let signal = InterruptSignal::new();
        let active = InterruptSignal::new();
        let _first = super::super::register_active_turn(SESSION, signal.clone());
        let _second = super::super::register_active_turn(SESSION, active.clone());
        let control = crate::server::SessionControlHandle::cancel_only(
            SESSION,
            Default::default(),
            signal.clone(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let local = signal.clone();
        let guard = register(
            SESSION,
            Arc::new(move || {
                assert!(
                    local.is_set(),
                    "publish local Stop before dispatching remotely"
                );
                count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let waker = Waker::from(Arc::new(Retire {
            guard: Mutex::new(Some(guard)),
        }));
        let mut wake = std::pin::pin!(signal.notified());
        assert!(
            wake.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        control.request_cancel();
        assert_eq!(signal.epoch(), 1);
        assert_eq!(active.epoch(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn explicit_stop_is_scoped_and_drop_is_not_stop() {
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let first_count = Arc::clone(&first);
        let first_guard = register(
            "remote_cancel_first",
            Arc::new(move || {
                first_count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let second_count = Arc::clone(&second);
        let second_guard = register(
            "remote_cancel_second",
            Arc::new(move || {
                second_count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        fire("remote_cancel_first");
        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(second.load(Ordering::SeqCst), 0);
        drop(first_guard);
        fire("remote_cancel_first");
        assert_eq!(first.load(Ordering::SeqCst), 1);
        drop(second_guard);
        assert_eq!(second.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rename_and_cleanup_follow_live_turn_not_old_session() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&count);
        let guard = register(
            "remote_cancel_old",
            Arc::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
            }),
        );
        rename("remote_cancel_old", "remote_cancel_new");
        fire("remote_cancel_old");
        assert_eq!(count.load(Ordering::SeqCst), 0);
        fire("remote_cancel_new");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        drop(guard);
        fire("remote_cancel_new");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
