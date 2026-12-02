//! Ephemeral foreground blocking waits, independent of the agent mutex.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
static WAITS: LazyLock<Mutex<HashMap<String, Vec<Wait>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CHANGES: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// Subscribers observe entry and cleanup without waiting for another tool event.
pub fn subscribe_changes() -> tokio::sync::watch::Receiver<u64> {
    CHANGES.subscribe()
}

pub fn session_ids() -> Vec<String> {
    WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect()
}

// Keep independent channels so another session cannot overwrite an unobserved
// notification. Entries without foreground subscribers are pruned on access.
static USER_INPUT: LazyLock<Mutex<HashMap<String, tokio::sync::watch::Sender<u64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Wakes foreground waits in `session_id` because the user sent a message.
/// A blocking wait must not hold user input hostage until it times out.
pub fn notify_user_input(session_id: &str) {
    let mut channels = USER_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    channels.retain(|_, sender| sender.receiver_count() > 0);
    if let Some(sender) = channels.get(session_id) {
        sender.send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}

/// Resolves when the user sends a message to `session_id` after this call.
pub fn user_input_arrived(session_id: &str) -> impl std::future::Future<Output = ()> + use<> {
    let mut channels = USER_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    channels.retain(|_, sender| sender.receiver_count() > 0);
    let mut rx = channels
        .entry(session_id.to_owned())
        .or_insert_with(|| tokio::sync::watch::channel(0).0)
        .subscribe();
    drop(channels);
    async move {
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn notify_change() {
    CHANGES.send_modify(|generation| *generation = generation.wrapping_add(1));
}

struct Wait {
    token: u64,
    reason: String,
    started: Instant,
}

/// Cancellation, errors and normal completion all drop this registration.
#[must_use]
pub struct WaitGuard {
    session_id: String,
    token: u64,
}

pub fn register(session_id: &str, reason: &str) -> WaitGuard {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(session_id.to_owned())
        .or_default()
        .push(Wait {
            token,
            reason: reason.to_owned(),
            started: Instant::now(),
        });
    notify_change();
    WaitGuard {
        session_id: session_id.to_owned(),
        token,
    }
}

/// Snapshot a reason and its monotonic age together, never from persisted state.
pub fn current(session_id: &str) -> Option<(String, u64)> {
    WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .and_then(|waits| waits.last())
        .map(|wait| (wait.reason.clone(), wait.started.elapsed().as_secs()))
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = waits.get_mut(&self.session_id) {
            active.retain(|wait| wait.token != self.token);
            if active.is_empty() {
                waits.remove(&self.session_id);
            }
            drop(waits);
            notify_change();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn entry_and_cleanup_notify_subscribers() {
        let mut changes = subscribe_changes();
        let guard = register("wait_registry_notifications", "waiting");
        changes.changed().await.unwrap();
        assert!(
            session_ids()
                .iter()
                .any(|sid| sid == "wait_registry_notifications")
        );
        drop(guard);
        changes.changed().await.unwrap();
        assert_eq!(current("wait_registry_notifications"), None);
    }

    #[tokio::test]
    async fn user_input_wakes_only_matching_session() {
        let wait = user_input_arrived("wait_registry_user_input");
        tokio::pin!(wait);
        notify_user_input("wait_registry_other_session");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut wait)
                .await
                .is_err()
        );
        notify_user_input("wait_registry_user_input");
        tokio::time::timeout(std::time::Duration::from_secs(1), wait)
            .await
            .expect("user input should wake the wait");
    }

    #[tokio::test]
    async fn notifications_for_other_sessions_cannot_overwrite_pending_input() {
        let first = user_input_arrived("wait_registry_coalesced_first");
        let second = user_input_arrived("wait_registry_coalesced_second");
        notify_user_input("wait_registry_coalesced_first");
        notify_user_input("wait_registry_coalesced_second");
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(first, second);
        })
        .await
        .expect("both sessions must observe input sent before either future is polled");
    }

    #[tokio::test]
    async fn new_subscriber_does_not_observe_previous_input() {
        let previous = user_input_arrived("wait_registry_fresh_input");
        notify_user_input("wait_registry_fresh_input");
        let mut fresh = Box::pin(user_input_arrived("wait_registry_fresh_input"));
        tokio::time::timeout(std::time::Duration::from_secs(1), previous)
            .await
            .expect("existing subscriber must observe input");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut fresh)
                .await
                .is_err()
        );
        notify_user_input("wait_registry_fresh_input");
        tokio::time::timeout(std::time::Duration::from_secs(1), fresh)
            .await
            .expect("new subscriber must observe subsequent input");
    }

    #[test]
    fn stale_guard_cannot_erase_new_wait() {
        let session = "wait_registry_replacement";
        let old = register(session, "old");
        let new = register(session, "new");
        drop(old);
        assert_eq!(current(session), Some(("new".into(), 0)));
        drop(new);
        assert_eq!(current(session), None);
    }

    #[test]
    fn overlapping_wait_completion_restores_older_active_wait() {
        let sid = "wait_registry_overlapping";
        let first = register(sid, "first task");
        let second = register(sid, "second task");
        assert_eq!(current(sid).unwrap().0, "second task");
        drop(second);
        assert_eq!(current(sid).unwrap().0, "first task");
        drop(first);
        assert_eq!(current(sid), None);
    }

    #[test]
    fn reports_monotonic_age() {
        let session = "wait_registry_age";
        let guard = register(session, "waiting");
        WAITS
            .lock()
            .unwrap()
            .get_mut(session)
            .unwrap()
            .last_mut()
            .unwrap()
            .started = Instant::now() - std::time::Duration::from_secs(5);
        assert_eq!(current(session), Some(("waiting".into(), 5)));
        drop(guard);
        assert_eq!(current(session), None);
    }

    #[tokio::test]
    async fn cancellation_clears_wait() {
        let session = "wait_registry_cancel";
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _guard = register(session, "waiting");
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        rx.await.unwrap();
        assert!(current(session).is_some());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(current(session), None);
    }
}
