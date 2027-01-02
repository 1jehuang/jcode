//! Live quota confirmations, separate from cached display snapshots.
use jcode_protocol::{AccountUsageRecovery, UsageRecoveryCursor};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

#[derive(Default)]
struct State {
    sequence: u64,
    unavailable: HashMap<String, u64>,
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
    state.unavailable.insert(key.into(), sequence);
    state.available.remove(key);
    UsageRecoveryCursor {
        daemon: DAEMON.clone(),
        sequence,
    }
}

pub(super) fn record_probe_outcome(
    provider: &str,
    label: &str,
    probe: (Instant, u64),
    has_headroom: bool,
) {
    if has_headroom {
        crate::provider::models::clear_quota_unavailability_after_probe(provider, label, probe.0);
        if crate::provider::models::provider_unavailability_detail_for_account_label(
            provider,
            Some(label),
        )
        .is_some()
        {
            return;
        }
    }
    let key = crate::provider::models::provider_runtime_scope_key(provider, Some(label));
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if state
        .unavailable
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
    if !has_headroom {
        state.unavailable.insert(key.clone(), probe.1);
        state.available.remove(&key);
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
            record_probe_outcome(provider, label, before_denial, true);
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
            record_probe_outcome(provider, label, before_denial, true);
            assert!(find().is_none());
            let fresh = begin_probe();
            record_probe_outcome(provider, label, fresh, true);
            let recovered = find().unwrap().cursor.unwrap();
            assert_eq!(recovered.daemon, denied.daemon);
            assert!(recovered.sequence > denied.sequence);
            record_probe_outcome(provider, label, before_denial, true);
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

    async fn start_live_probe(
        provider: &'static str,
        label: &'static str,
        exhausted: bool,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/usage", listener.local_addr().unwrap());
        let percent = if exhausted { 100 } else { 25 };
        let body = if provider == "claude" {
            serde_json::json!({"five_hour":{"utilization":percent},"seven_day":{"utilization":25}})
        } else {
            serde_json::json!({"rate_limit":{"allowed":!exhausted,"primary_window":{"used_percent":percent,"limit_window_seconds":18000}}})
        }.to_string();
        let (received_tx, received) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 8192];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            received_tx.send(()).unwrap();
            released.await.unwrap();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        });
        // Force a live request without invalidating the generation of other in-flight probes.
        super::super::cache::openai_usage_cache()
            .lock()
            .unwrap()
            .reports
            .remove(&format!("label:{label}"));
        let task = tokio::spawn(async move {
            if provider == "claude" {
                super::super::fetch_anthropic_usage_data_uncached(
                    "fixture-only".into(),
                    format!("label:{label}"),
                    &url,
                )
                .await
                .unwrap();
            } else {
                let credentials = crate::auth::codex::CodexCredentials {
                    access_token: "fixture-only".into(),
                    refresh_token: "fixture-only".into(),
                    id_token: None,
                    account_id: None,
                    expires_at: None,
                };
                let report = super::super::provider_fetch::fetch_openai_usage_for_account_at_url(
                    "OpenAI".into(),
                    credentials,
                    Some(label),
                    &url,
                )
                .await;
                assert!(report.error.is_none(), "{:?}", report.error);
            }
            server.await.unwrap();
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), received)
            .await
            .unwrap()
            .unwrap();
        (release, task)
    }

    async fn finish_probe(
        probe: (
            tokio::sync::oneshot::Sender<()>,
            tokio::task::JoinHandle<()>,
        ),
    ) {
        probe.0.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), probe.1)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn usage_recovery_live_producers_order_exhaustion_and_late_success() {
        let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for provider in ["claude", "openai"] {
                    let label = "ordered-live-recovery";
                    let other_provider = if provider == "claude" {
                        "openai"
                    } else {
                        "claude"
                    };
                    let find = |provider: &str, label: &str| {
                        confirmed_available_accounts()
                            .into_iter()
                            .find(|item| item.provider == provider && item.account_label == label)
                    };
                    record_probe_outcome(provider, "other-live-account", begin_probe(), true);
                    record_probe_outcome(other_provider, label, begin_probe(), true);
                    finish_probe(start_live_probe(provider, label, false).await).await;
                    assert!(find(provider, label).is_some());
                    let older_success = start_live_probe(provider, label, false).await;
                    finish_probe(start_live_probe(provider, label, true).await).await;
                    assert!(
                        find(provider, label).is_none(),
                        "{provider}: newer exhaustion must invalidate success"
                    );
                    finish_probe(older_success).await;
                    assert!(
                        find(provider, label).is_none(),
                        "{provider}: late older success must stay fenced"
                    );
                    assert!(find(provider, "other-live-account").is_some());
                    assert!(find(other_provider, label).is_some());
                    let older_exhausted = start_live_probe(provider, label, true).await;
                    finish_probe(start_live_probe(provider, label, false).await).await;
                    let recovered = find(provider, label).unwrap();
                    finish_probe(older_exhausted).await;
                    assert_eq!(find(provider, label), Some(recovered));
                }
            });
    }

    #[test]
    fn usage_recovery_new_provider_denials_fence_older_live_probes() {
        let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for provider in ["claude", "openai"] {
                    let label = "concurrent-provider-denials";
                    let record = || {
                        crate::provider::models::record_provider_response_failure_for_account_label(
                            provider,
                            Some(label),
                            "usage_limit_reached",
                        )
                        .unwrap()
                    };
                    let find = || {
                        confirmed_available_accounts()
                            .into_iter()
                            .find(|item| item.provider == provider && item.account_label == label)
                    };
                    let first = record();
                    let older_probe = start_live_probe(provider, label, false).await;
                    let newer = record();
                    assert!(newer.sequence > first.sequence);
                    let pool_key = format!("{provider}:{label}");
                    let deadline =
                        crate::provider::models::provider_unavailable_until_unix_ms_for_pool_key(
                            &pool_key,
                        );
                    assert!(deadline.is_some());
                    assert_eq!(
                        crate::provider::models::record_provider_rejection_for_account_label(
                            provider,
                            Some(label),
                            "usage_limit_reached",
                        ),
                        Some(newer.clone())
                    );
                    assert_eq!(
                        crate::provider::models::provider_unavailable_until_unix_ms_for_pool_key(
                            &pool_key
                        ),
                        deadline
                    );
                    finish_probe(older_probe).await;
                    assert!(
                        find().is_none(),
                        "an older probe must not release the new denial"
                    );
                    assert!(
                        crate::provider::models::provider_unavailability_detail_for_account_label(
                            provider,
                            Some(label),
                        )
                        .is_some()
                    );
                    finish_probe(start_live_probe(provider, label, false).await).await;
                    assert!(find().unwrap().cursor.unwrap().sequence > newer.sequence);
                    assert!(record().sequence > newer.sequence);
                    assert!(
                        find().is_none(),
                        "a new denial must invalidate published availability"
                    );
                }
            });
    }
}
