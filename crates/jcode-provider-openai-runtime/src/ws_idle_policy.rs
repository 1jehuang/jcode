use super::*;

pub(super) fn persistent_ws_idle_needs_healthcheck(idle_for: Duration) -> bool {
    idle_for >= Duration::from_secs(WEBSOCKET_PERSISTENT_HEALTHCHECK_IDLE_SECS)
}

pub(super) fn idle_requires_reconnect_with(
    threshold_secs: Option<u64>,
    idle_for: Duration,
) -> bool {
    match threshold_secs {
        Some(secs) => idle_for >= Duration::from_secs(secs),
        None => false,
    }
}

pub(super) fn persistent_ws_idle_requires_reconnect(idle_for: Duration) -> bool {
    idle_requires_reconnect_with(*WEBSOCKET_PERSISTENT_IDLE_RECONNECT_SECS, idle_for)
}
