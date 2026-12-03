//! Live quota confirmations, separate from cached display snapshots.
use jcode_protocol::{AccountUsageRecovery, UsageRecoveryCursor};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

#[derive(Default)]
struct State {
    sequence: u64,
    denied: HashMap<String, u64>,
    available: HashMap<String, AccountUsageRecovery>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
static DAEMON: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().to_string());

/// Current daemon order for diagnostics, not the fence of an already failed turn.
pub fn usage_recovery_cursor() -> UsageRecoveryCursor {
    let state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    UsageRecoveryCursor {
        daemon: DAEMON.clone(),
        sequence: state.sequence,
    }
}

pub(super) fn begin_probe() -> (Instant, u64) {
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    state.sequence += 1;
    (Instant::now(), state.sequence)
}

pub(crate) fn record_denial(key: &str) -> UsageRecoveryCursor {
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    state.sequence += 1;
    let sequence = state.sequence;
    state.denied.insert(key.into(), sequence);
    state.available.remove(key);
    UsageRecoveryCursor {
        daemon: DAEMON.clone(),
        sequence,
    }
}

pub(super) fn record_available(provider: &str, label: &str, probe: (Instant, u64)) {
    crate::provider::models::clear_quota_unavailability_after_probe(provider, label, probe.0);
    if crate::provider::models::provider_unavailability_detail_for_account_label(
        provider,
        Some(label),
    )
    .is_some()
    {
        return;
    }
    let key = crate::provider::models::provider_runtime_scope_key(provider, Some(label));
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if state
        .denied
        .get(&key)
        .is_some_and(|denied| probe.1 <= *denied)
    {
        return;
    }
    if state
        .available
        .get(&key)
        .and_then(|item| item.cursor.as_ref())
        .is_some_and(|cursor| cursor.sequence >= probe.1)
    {
        return;
    }
    state.available.insert(
        key,
        AccountUsageRecovery {
            provider: provider.into(),
            account_label: label.into(),
            checked_at_unix_ms: 0,
            cursor: Some(UsageRecoveryCursor {
                daemon: DAEMON.clone(),
                sequence: probe.1,
            }),
        },
    );
}

/// Cached reports do not advance the causal order of the last live probe.
pub fn confirmed_available_accounts() -> Vec<AccountUsageRecovery> {
    STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .available
        .values()
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_recovery_invalidates_success_and_rejects_inflight_probes_after_denial() {
        for provider in ["openai", "claude"] {
            let label = "background-recovery-test";
            let find = || {
                confirmed_available_accounts()
                    .into_iter()
                    .find(|item| item.provider == provider && item.account_label == label)
            };
            let before_denial = begin_probe();
            record_available(provider, label, before_denial);
            assert!(find().is_some());
            crate::provider::models::record_provider_unavailable_for_account_label(
                provider,
                Some(label),
                "usage_limit_reached",
            );
            let denied = crate::provider::models::record_provider_rejection_for_account_label(
                provider,
                Some(label),
                "usage_limit_reached",
            )
            .expect("the account denial has a stable fence");
            assert!(
                find().is_none(),
                "a later denial invalidates a published success"
            );
            // Even explicitly clearing the cooldown must not revive an in-flight old probe.
            if provider == "openai" {
                crate::provider::models::clear_openai_provider_unavailability_for_account_label(
                    Some(label),
                );
            } else {
                crate::provider::models::clear_claude_provider_unavailability_for_account_label(
                    Some(label),
                );
            }
            record_available(provider, label, before_denial);
            assert!(find().is_none());
            let fresh = begin_probe();
            record_available(provider, label, fresh);
            let recovered = find().unwrap().cursor.unwrap();
            assert_eq!(recovered.daemon, denied.daemon);
            assert!(recovered.sequence > denied.sequence);
            record_available(provider, label, before_denial);
            assert_eq!(find().unwrap().cursor, Some(recovered));
            crate::provider::models::record_provider_unavailable_for_account_label(
                provider,
                Some("another-recovery-account"),
                "usage_limit_reached",
            );
            assert!(
                find().is_some(),
                "another login cannot invalidate this account"
            );
        }
    }
}
