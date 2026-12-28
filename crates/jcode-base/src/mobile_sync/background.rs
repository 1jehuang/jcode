use super::*;
use std::fs::File;

/// Keep the same owner *between* ticks. A per-pass lock would let staggered
/// daemons scan the same home in turn, each with its own fresh retry budget.
/// This is not the state lock: saves, opt-out and progress writes must never
/// wait for a background request. Closing the file on exit or cancellation
/// allows a peer to take over on its next tick, without a stale PID or timer.
#[derive(Default)]
struct PeriodicSync {
    owner: Option<(PathBuf, File)>,
    next_entitlement_check: Option<Instant>,
}

impl PeriodicSync {
    fn try_claim(&mut self, home: &Path) -> Result<bool> {
        if self.owner.as_ref().is_some_and(|(dir, _)| dir == home) {
            return Ok(true);
        }
        *self = Self::default();
        self.owner = locks::try_background_lock(home)?.map(|file| (home.to_owned(), file));
        Ok(self.owner.is_some())
    }

    async fn tick(&mut self, client: &reqwest::Client) -> Result<SyncReport> {
        if !self.try_claim(&storage::jcode_dir()?)? {
            return Ok(SyncReport::default());
        }
        // A daemon without credentials must not block a peer signed in via env.
        if !crate::subscription_catalog::has_credentials() {
            *self = Self::default();
            return Ok(SyncReport::default());
        }
        let now = Instant::now();
        if self.next_entitlement_check.is_none_or(|due| now >= due) {
            auto_enable_if_entitled(client).await;
            self.next_entitlement_check = Some(now + Duration::from_secs(10 * 60));
        }
        sync_pass(client, true).await
    }
}

pub(super) async fn background_sync() {
    let client = daemon_http_client();
    let mut periodic = PeriodicSync::default();
    let mut ticks = tokio::time::interval(SYNC_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let reconcile = tokio::select! {
            _ = ticks.tick() => true,
            _ = PERSISTED.notified() => {
                // A bounded coalescing window, not a trailing debounce:
                // continuous token saves cannot postpone sync forever.
                let mut debounce = SyncTiming::new("debounce_wait");
                tokio::time::sleep(SYNC_DEBOUNCE).await;
                debounce.outcome = "success";
                false
            }
        };
        let result = if reconcile {
            periodic.tick(&client).await
        } else {
            // Save hints are process-local. Never gate them on periodic ownership.
            sync_pass(&client, false).await
        };
        if result.is_err() {
            crate::logging::debug("mobile sync coordination or pass failed");
        }
    }
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
