use super::*;

pub(super) fn runtime_provider_unavailability(
    provider: &str,
) -> Option<RuntimeProviderUnavailability> {
    let key = current_provider_runtime_scope_key(provider);
    runtime_provider_unavailability_for_key(&key)
}

pub(super) fn runtime_provider_unavailability_for_key(
    key: &str,
) -> Option<RuntimeProviderUnavailability> {
    let mut unavailable = match ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write() {
        Ok(unavailable) => unavailable,
        Err(error) => {
            crate::logging::warn(&format!("Provider availability lock poisoned: {error}"));
            return None;
        }
    };
    if let Some(entry) = unavailable.get(key) {
        if entry.recorded_at.elapsed() <= PROVIDER_RUNTIME_UNAVAILABLE_TTL {
            return Some(entry.clone());
        }
        unavailable.remove(key);
    }
    None
}

/// Snapshot a local pool identity's cooldown as a stable absolute deadline.
/// This never reads credentials, changes the active account, or exposes the
/// recorded error, which may contain account-specific diagnostic material.
pub fn provider_unavailable_until_unix_ms_for_pool_key(pool_key: &str) -> Option<u64> {
    let (provider, label) = pool_key
        .split_once(':')
        .map_or((pool_key, None), |(provider, label)| {
            (provider, Some(label))
        });
    let scope = if label.is_some() {
        provider_runtime_scope_key(provider, label)
    } else {
        current_provider_runtime_scope_key(provider)
    };
    let entry = runtime_provider_unavailability_for_key(&scope)?;
    let deadline = entry
        .observed_at
        .checked_add(PROVIDER_RUNTIME_UNAVAILABLE_TTL)?;
    // A pre-epoch clock reading cannot be advertised as an unsigned deadline.
    let Ok(elapsed) = deadline.duration_since(SystemTime::UNIX_EPOCH) else {
        return None;
    };
    let millis = elapsed.as_millis();
    Some(millis.min(u128::from(u64::MAX)) as u64)
}

pub fn record_provider_unavailable_for_account(provider: &str, reason: &str) {
    let key = current_provider_runtime_scope_key(provider);
    record_provider_unavailable_for_key(key, reason);
}

/// Record a session-bound login failure without changing global auth selection.
pub fn record_provider_unavailable_for_account_label(
    provider: &str,
    label: Option<&str>,
    reason: &str,
) {
    record_provider_unavailable_for_key(provider_runtime_scope_key(provider, label), reason);
}

pub(super) fn record_provider_unavailable_for_key(key: String, reason: &str) {
    // The local request guard already consults quota on each attempt. Echoing
    // its refusal as a runtime denial would outlive a reset or a fresh sample.
    let reason = reason.trim();
    if reason == "OAuth usage exhausted"
        || reason.ends_with(" is unavailable: OAuth usage exhausted")
    {
        return;
    }
    if key.trim().is_empty() {
        return;
    }

    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write() {
        unavailable.insert(
            key,
            RuntimeProviderUnavailability {
                reason: reason.to_string(),
                recorded_at: Instant::now(),
                observed_at: SystemTime::now(),
            },
        );
        crate::provider::bump_catalog_generation();
    }
}

/// A billing refusal can be resolved by a top-up that jcode never observes, so
/// it must not justify skipping the request that would discover the new
/// balance. The needles are deliberately money-specific: a plan/quota message
/// that merely mentions "billing details" (OpenAI's `insufficient_quota`) must
/// keep skipping, or every quota-limited account starts retrying each turn.
fn is_billing_failure(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    [
        "credit",
        "payment",
        "insufficient balance",
        "billing error",
        "billing hard limit",
        "billing_not_active",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// A cached provider cooldown only justifies skipping the request when it
/// reports plan/quota exhaustion. Billing, auth and transport failures must
/// reach the provider again: after a top-up or a fixed key there is no event
/// that clears the marker, so the next turn has to be the probe.
pub fn should_skip_provider_request(reason: &str) -> bool {
    if is_billing_failure(reason) {
        return false;
    }
    is_quota_failure(reason)
        || jcode_provider_core::failover::is_definitive_usage_exhaustion(reason)
}

pub fn clear_provider_unavailable_for_account(provider: &str) {
    let key = current_provider_runtime_scope_key(provider);
    if key.trim().is_empty() {
        return;
    }

    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write()
        && unavailable.remove(&key).is_some()
    {
        crate::provider::bump_catalog_generation();
    }
}

/// An accepted request cannot erase a denial observed by another session after
/// this request started. Explicit earned resets still use unconditional clears.
pub(crate) fn clear_provider_unavailability_after_request(
    provider: &str,
    label: Option<&str>,
    started: Instant,
) {
    let key = match label {
        Some(label) => provider_runtime_scope_key(provider, Some(label)),
        None => current_provider_runtime_scope_key(provider),
    };
    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write()
        && unavailable
            .get(&key)
            .is_some_and(|entry| entry.recorded_at <= started)
    {
        unavailable.remove(&key);
        crate::provider::bump_catalog_generation();
    }
}

/// A successful live usage probe can supersede an older quota failure, but
/// cannot prove that authentication, billing, or transport failures recovered.
/// Compare the request start, not completion, so an in-flight probe cannot
/// erase a newer failure from an actual completion request.
pub(crate) fn clear_quota_unavailability_after_probe(
    provider: &str,
    label: &str,
    probe_started: Instant,
) {
    let key = provider_runtime_scope_key(provider, Some(label));
    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write()
        && unavailable.get(&key).is_some_and(|entry| {
            entry.recorded_at <= probe_started && is_quota_failure(&entry.reason)
        })
    {
        unavailable.remove(&key);
        crate::provider::bump_catalog_generation();
    }
}

fn is_quota_failure(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    // Unknown and mixed failure reasons remain unavailable conservatively.
    if [
        "auth",
        "401",
        "403",
        "forbidden",
        "access denied",
        "billing",
        "credit",
        "payment",
        "timeout",
        "timed out",
        "connection",
        "network",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return false;
    }
    ["quota", "usage_limit", "usage limit", "usage exhausted"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Clear the quota cooldown for the exact OpenAI account that was reset, even
/// if the active account changed while confirmation or redemption was pending.
/// `None` refers to the default scope, not the current active account.
pub fn clear_openai_provider_unavailability_for_account_label(account_label: Option<&str>) {
    let key = provider_runtime_scope_key("openai", account_label);
    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write()
        && unavailable.remove(&key).is_some()
    {
        crate::provider::bump_catalog_generation();
    }
}

/// Clear the quota cooldown for the exact Claude login whose limits were reset.
/// `None` refers to the active (or default) login.
pub fn clear_claude_provider_unavailability_for_account_label(account_label: Option<&str>) {
    let key = provider_runtime_scope_key("claude", account_label);
    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write()
        && unavailable.remove(&key).is_some()
    {
        crate::provider::bump_catalog_generation();
    }
}

/// Clear all runtime model unavailability markers.
pub fn clear_all_model_unavailability_for_account() {
    let scope = current_openai_account_scope();
    OPENAI_MODEL_CATALOG_SERVICE.clear_runtime_model_unavailable_scope(&scope);
    crate::provider::bump_catalog_generation();
}

/// Clear all runtime provider unavailability markers.
pub fn clear_all_provider_unavailability_for_account() {
    let scope = current_openai_account_scope();
    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write() {
        let before = unavailable.len();
        unavailable.retain(|key, _| !key.starts_with(&format!("openai::{}", scope)));
        if unavailable.len() != before {
            crate::provider::bump_catalog_generation();
        }
    }
}

pub fn provider_unavailability_detail_for_account(provider: &str) -> Option<String> {
    let entry = runtime_provider_unavailability(provider)?;
    Some(format_provider_unavailability_detail(entry))
}

/// Read another login's cooldown without changing the process-wide active login.
pub fn provider_unavailability_detail_for_account_label(
    provider: &str,
    account_label: Option<&str>,
) -> Option<String> {
    let key = provider_runtime_scope_key(provider, account_label);
    let entry = runtime_provider_unavailability_for_key(&key)?;
    Some(format_provider_unavailability_detail(entry))
}

pub(super) fn format_provider_unavailability_detail(
    entry: RuntimeProviderUnavailability,
) -> String {
    let mut detail = entry.reason;
    if let Ok(elapsed) = SystemTime::now().duration_since(entry.observed_at) {
        detail.push_str(&format!(
            " (runtime-error, {} ago)",
            format_elapsed_duration_short(elapsed)
        ));
    }

    detail
}

#[cfg(test)]
mod quota_recovery_tests {
    use super::*;

    #[test]
    fn pool_cooldown_snapshot_is_stable_account_scoped_and_expires() {
        let label = "routing-cooldown-snapshot-test";
        let key = format!("claude:{label}");
        let scope = provider_runtime_scope_key("claude", Some(label));
        let observed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1234);
        ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS
            .write()
            .unwrap()
            .insert(
                scope.clone(),
                RuntimeProviderUnavailability {
                    reason: "429 quota exhausted".into(),
                    recorded_at: Instant::now(),
                    observed_at,
                },
            );
        let expected = (1234 + PROVIDER_RUNTIME_UNAVAILABLE_TTL.as_secs()) * 1000;
        assert_eq!(
            provider_unavailable_until_unix_ms_for_pool_key(&key),
            Some(expected)
        );
        assert_eq!(
            provider_unavailable_until_unix_ms_for_pool_key(&key),
            Some(expected)
        );
        assert_eq!(
            provider_unavailable_until_unix_ms_for_pool_key("claude:routing-cooldown-other-test"),
            None
        );
        ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS
            .write()
            .unwrap()
            .get_mut(&scope)
            .unwrap()
            .observed_at =
            SystemTime::UNIX_EPOCH - PROVIDER_RUNTIME_UNAVAILABLE_TTL - Duration::from_secs(1);
        assert_eq!(provider_unavailable_until_unix_ms_for_pool_key(&key), None);
        ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS
            .write()
            .unwrap()
            .get_mut(&scope)
            .unwrap()
            .recorded_at =
            Instant::now() - PROVIDER_RUNTIME_UNAVAILABLE_TTL - Duration::from_secs(1);
        assert_eq!(provider_unavailable_until_unix_ms_for_pool_key(&key), None);
        assert!(
            !ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS
                .read()
                .unwrap()
                .contains_key(&scope)
        );
    }

    #[test]
    fn metered_pool_cooldown_uses_its_own_provider_scope() {
        let pool_key = "routing-api-snapshot-test";
        let scope = provider_runtime_scope_key(pool_key, None);
        record_provider_unavailable_for_key(scope.clone(), "quota exhausted");
        assert!(provider_unavailable_until_unix_ms_for_pool_key(pool_key).is_some());
        ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS
            .write()
            .unwrap()
            .remove(&scope);
    }

    #[test]
    fn cached_quota_guard_does_not_create_or_replace_a_runtime_denial() {
        let label = Some("cached-quota-guard-test");
        let guard = "Anthropic (m***@example.org) is unavailable: OAuth usage exhausted";
        record_provider_unavailable_for_account_label("claude", label, guard);
        assert!(provider_unavailability_detail_for_account_label("claude", label).is_none());
        record_provider_unavailable_for_account_label("claude", label, "401 unauthorized");
        record_provider_unavailable_for_account_label("claude", label, "OAuth usage exhausted");
        assert!(
            provider_unavailability_detail_for_account_label("claude", label)
                .unwrap()
                .contains("401 unauthorized")
        );
        clear_claude_provider_unavailability_for_account_label(label);
    }

    #[test]
    fn successful_request_preserves_a_concurrent_sessions_newer_denial() {
        let label = "request-recovery-race-test";
        let started = Instant::now();
        record_provider_unavailable_for_account_label("claude", Some(label), "429 rate limit");
        clear_provider_unavailability_after_request("claude", Some(label), started);
        assert!(provider_unavailability_detail_for_account_label("claude", Some(label)).is_some());
        clear_provider_unavailability_after_request("claude", Some(label), Instant::now());
        assert!(provider_unavailability_detail_for_account_label("claude", Some(label)).is_none());
    }

    #[test]
    fn live_quota_recovery_is_account_scoped_and_preserves_newer_failures() {
        let label = "usage-recovery-scope-test";
        let other = "usage-recovery-other-test";
        record_provider_unavailable_for_account_label("openai", Some(label), "usage_limit_reached");
        record_provider_unavailable_for_account_label("openai", Some(other), "quota exhausted");
        record_provider_unavailable_for_account_label("claude", Some(label), "quota exhausted");
        let started = Instant::now();
        clear_quota_unavailability_after_probe("openai", label, started);
        assert!(provider_unavailability_detail_for_account_label("openai", Some(label)).is_none());
        assert!(provider_unavailability_detail_for_account_label("openai", Some(other)).is_some());
        assert!(provider_unavailability_detail_for_account_label("claude", Some(label)).is_some());

        record_provider_unavailable_for_account_label("openai", Some(label), "usage_limit_reached");
        clear_quota_unavailability_after_probe("openai", label, started);
        assert!(provider_unavailability_detail_for_account_label("openai", Some(label)).is_some());
        clear_openai_provider_unavailability_for_account_label(Some(label));
        clear_openai_provider_unavailability_for_account_label(Some(other));
        clear_claude_provider_unavailability_for_account_label(Some(label));
    }

    #[test]
    fn live_quota_recovery_preserves_auth_transport_and_billing_failures() {
        let label = "usage-recovery-failure-test";
        for reason in [
            "401 unauthorized",
            "authentication failed",
            "403 forbidden",
            "connection failed",
            "network timeout",
            "billing quota exhausted",
            "insufficient credit",
            "unknown failure",
            "quota lookup unauthorized",
            "429 Too Many Requests",
            "rate limit",
            "rate-limited due to requests per minute",
        ] {
            record_provider_unavailable_for_account_label("claude", Some(label), reason);
            clear_quota_unavailability_after_probe("claude", label, Instant::now());
            assert!(
                provider_unavailability_detail_for_account_label("claude", Some(label)).is_some(),
                "{reason}"
            );
        }
        clear_claude_provider_unavailability_for_account_label(Some(label));
        for reason in [
            "usage_limit_reached",
            "usage limit reached",
            "quota exhausted",
        ] {
            assert!(is_quota_failure(reason), "{reason}");
        }
    }

    #[test]
    fn billing_auth_and_transport_cooldowns_do_not_skip_the_request() {
        for reason in [
            // DeepSeek's 402 body, as it reaches the failover note.
            "OpenAI-compatible chat request failed endpoint: https://api.deepseek.com/chat/completions \
             status: 402 Payment Required response: {\"error\":{\"message\":\"Insufficient Balance\",\
             \"type\":\"insufficient_balance_error\"}}",
            // Balance exhaustion is restorable by a top-up, so it must retry
            // even though the classifier treats it as definitive for the
            // interactive countdown.
            "Your credit balance is too low",
            "insufficient credit",
            "credits have run out",
            "402 Payment Required",
            "billing error",
            "billing_not_active",
            "billing hard limit reached",
            "401 unauthorized",
            "403 forbidden",
            "connection reset by peer",
        ] {
            assert!(!should_skip_provider_request(reason), "{reason}");
        }
        for reason in [
            "usage_limit_reached",
            "insufficient_quota",
            "quota exhausted",
            "You have reached your weekly limit",
            // Mentions "billing details" but is a plan/quota limit: must keep
            // skipping instead of retrying every turn.
            "You exceeded your current quota, please check your plan and billing details. \
             {\"code\":\"insufficient_quota\"}",
        ] {
            assert!(should_skip_provider_request(reason), "{reason}");
        }
    }
}

/// Whether a model-access error describes a temporary failure to verify
/// access (retry the same model) rather than a definitive denial. Such errors
/// must never be recorded as unavailability or trigger a model fallback.
/// Expects lowercase input.
pub fn is_transient_model_access_message(lower: &str) -> bool {
    const TRANSIENT_HINTS: &[&str] = &[
        "unable to verify",
        "could not verify",
        "couldn't verify",
        "failed to verify",
        "please retry",
        "try again",
        "temporarily",
        "right now",
    ];
    TRANSIENT_HINTS.iter().any(|hint| lower.contains(hint))
}
