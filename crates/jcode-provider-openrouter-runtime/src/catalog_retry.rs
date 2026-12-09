use super::*;

/// Exponential backoff for repeatedly failing catalog refreshes: 60s, 2m, 4m,
/// ... capped at one hour. A single success resets the profile to the base
/// retry interval.
pub(super) fn profile_catalog_retry_delay_secs(consecutive_failures: u32) -> u64 {
    const MAX_RETRY_SECS: u64 = 60 * 60;
    MODEL_CATALOG_REFRESH_RETRY_SECS
        .saturating_mul(1u64 << consecutive_failures.min(8))
        .min(MAX_RETRY_SECS)
}

pub(super) fn finish_profile_catalog_refresh_with_outcome(profile_id: &str, succeeded: bool) {
    if let Ok(mut state) = global_profile_catalog_refresh().lock() {
        state.in_flight.remove(profile_id);
        if succeeded {
            state.consecutive_failures.remove(profile_id);
        } else {
            let entry = state
                .consecutive_failures
                .entry(profile_id.to_string())
                .or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }
}
