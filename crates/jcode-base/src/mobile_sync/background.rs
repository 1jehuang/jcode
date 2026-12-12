use super::{
    PERSISTED, SYNC_DEBOUNCE, SYNC_INTERVAL, SyncTiming, daemon_http_client, load_state_snapshot,
    sync_pass,
};
use std::time::Duration;

const DISABLED_POLL_INTERVAL: Duration = Duration::from_secs(300);

pub(super) async fn background_sync() {
    let client = daemon_http_client();
    let mut ticks = tokio::time::interval(SYNC_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if !load_state_snapshot().enabled {
            // Pause the 20s reconciliation timer while mobile sync is disabled;
            // wake promptly on state saves/session persists or check periodically
            // in case another process toggled mobile_sync.json.
            tokio::select! {
                _ = tokio::time::sleep(DISABLED_POLL_INTERVAL) => {}
                _ = PERSISTED.notified() => {}
            }
            continue;
        }
        let reconcile = tokio::select! {
            _ = ticks.tick() => true,
            _ = PERSISTED.notified() => {
                // Skip debounce sleep and sync pass entirely if disabled before debounce.
                if !load_state_snapshot().enabled {
                    continue;
                }
                // A bounded coalescing window, not a trailing debounce:
                // continuous token saves cannot postpone sync forever.
                let mut debounce = SyncTiming::new("debounce_wait");
                tokio::time::sleep(SYNC_DEBOUNCE).await;
                debounce.outcome = "success";
                false
            }
        };
        if !load_state_snapshot().enabled {
            continue;
        }
        // sync_pass records failures and disabled skips without error text.
        if sync_pass(&client, reconcile).await.is_err() {
            crate::logging::debug("mobile sync pass failed (see stage timing)");
        }
    }
}
