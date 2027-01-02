//! Only the latest auth refresh for a session may publish its final catalog.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use tokio::sync::Notify;

static AUTH_REFRESH_GENERATIONS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
static NEXT_AUTH_REFRESH_GENERATION: AtomicU64 = AtomicU64::new(1);
static SETTLED: Notify = Notify::const_new();

fn generations() -> MutexGuard<'static, HashMap<String, u64>> {
    AUTH_REFRESH_GENERATIONS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Covers selection and final publication, not just the provider's network I/O.
pub(super) struct AuthRefresh {
    session_id: String,
    pub(super) generation: u64,
}

impl AuthRefresh {
    pub(super) fn begin(session_id: &str) -> Self {
        let generation = NEXT_AUTH_REFRESH_GENERATION.fetch_add(1, Ordering::Relaxed);
        generations().insert(session_id.to_owned(), generation);
        Self {
            session_id: session_id.to_owned(),
            generation,
        }
    }

    pub(super) fn is_current(&self) -> bool {
        generations().get(&self.session_id) == Some(&self.generation)
    }

    pub(super) async fn wait_for_session(session_id: &str) {
        loop {
            // Subscribe before checking so a concurrent completion can't be missed.
            let settled = SETTLED.notified();
            if !generations().contains_key(session_id) {
                return;
            }
            settled.await;
        }
    }
}

impl Drop for AuthRefresh {
    fn drop(&mut self) {
        // Cancellation must release waiters, but a superseded login must not
        // release them while its replacement is still selecting a model.
        let mut active = generations();
        if active.get(&self.session_id) == Some(&self.generation) {
            active.remove(&self.session_id);
            drop(active);
            SETTLED.notify_waiters();
        }
    }
}
