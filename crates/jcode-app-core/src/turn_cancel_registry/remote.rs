//! Explicit user cancellation for remotely owned turns.
//!
//! Connection loss and dropping a request are deliberately not cancellation.
//! Callbacks must capture a unique remote turn token, never merely a session ID,
//! so a delayed cancellation cannot interrupt the next turn.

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
    // A daemon stays alive after the turn exits. Detach the bounded sends.
    drop(dispatch(session_id));
}

/// A one-shot client must not tear down its runtime while Stop is in flight.
/// Acceptance acknowledges the request only, not the outcome of any tools.
pub async fn fire_and_wait(session_id: &str) -> bool {
    let deliveries = dispatch(session_id);
    let mut accepted = !deliveries.is_empty();
    for delivery in deliveries {
        accepted &= delivery.await.unwrap_or(false);
    }
    accepted
}

fn dispatch(session_id: &str) -> Vec<Delivery> {
    let callbacks: Vec<Callback> = CALLBACKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(session_id)
        .into_iter()
        .flatten()
        .map(|(_, callback)| Arc::clone(callback))
        .collect();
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
