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
    if key.trim().is_empty() {
        return;
    }

    if let Ok(mut unavailable) = ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS.write() {
        unavailable.insert(
            key,
            RuntimeProviderUnavailability {
                reason: reason.trim().to_string(),
                recorded_at: Instant::now(),
                observed_at: SystemTime::now(),
            },
        );
        crate::provider::bump_catalog_generation();
    }
}

/// Runtime cooldown keys that a renewed login for `provider_id` must clear.
///
/// Cooldowns are recorded under the *runtime slot* that sent the request
/// (`provider_runtime_cooldown_key`), not under the auth provider id that
/// `/login` reports. Several auth ids share one slot (every OpenAI-compatible
/// profile, `jcode`, `grok-build`, and `azure-openai` all run through the
/// OpenRouter slot), so clearing by auth id alone leaves `openrouter::global`
/// in place and the next request is still skipped for up to five minutes.
///
/// Every returned key is a slot id: pass each one to
/// [`clear_provider_unavailable_for_account`]. Unknown ids have no runtime
/// slot, so nothing can be recorded for them and they yield no keys.
///
/// Auth ids that map to a fixed set of slot keys. Ids not listed here resolve
/// through the OpenAI-compatible profile catalog in [`auth_provider_cooldown_keys`].
const AUTH_PROVIDER_COOLDOWN_KEYS: &[(&str, &[&str])] = &[
    // `record_failed_account_route` can also record `grok-build::global`.
    // (Defensive: today the OpenRouter runtime always reports `openrouter`
    // as its slot name, so this key is usually a no-op.)
    ("openrouter", &["openrouter", "grok-build"]),
    ("jcode", &["openrouter", "grok-build"]),
    ("grok-build", &["openrouter", "grok-build"]),
    ("azure-openai", &["openrouter", "grok-build"]),
    // API-key Claude runs through the `anthropic-api` runtime slot.
    ("claude-api", &["anthropic-api", "claude-api"]),
    // These ids have their own slot but may also be routed through the
    // OpenRouter slot, so a renewed login clears both.
    ("openai-api", &["openai-api", "openrouter", "grok-build"]),
    (
        "anthropic-api",
        &["anthropic-api", "openrouter", "grok-build"],
    ),
    ("gemini-api", &["gemini-api", "openrouter", "grok-build"]),
    // Login providers whose slot key equals their auth id.
    ("bedrock", &["bedrock"]),
    ("cursor", &["cursor"]),
    ("copilot", &["copilot"]),
    ("gemini", &["gemini"]),
    ("antigravity", &["antigravity"]),
    ("openai", &["openai"]),
    ("claude", &["claude"]),
];

pub fn auth_provider_cooldown_keys(provider_id: &str) -> Vec<&'static str> {
    let normalized = normalize_provider_id(provider_id);
    if let Some((_, keys)) = AUTH_PROVIDER_COOLDOWN_KEYS
        .iter()
        .find(|(id, _)| *id == normalized)
    {
        return keys.to_vec();
    }
    // Every remaining OpenAI-compatible profile (groq, cerebras, deepseek, ...)
    // runs through the OpenRouter slot.
    if crate::provider_catalog::openai_compatible_profile_by_id(&normalized).is_some() {
        return vec!["openrouter", "grok-build"];
    }
    Vec::new()
}

/// Clear every runtime cooldown that a renewed login for `provider_id`
/// invalidates. See [`auth_provider_cooldown_keys`].
pub fn clear_provider_unavailable_for_auth_provider(provider_id: &str) {
    for key in auth_provider_cooldown_keys(provider_id) {
        clear_provider_unavailable_for_account(key);
    }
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
    fn clearing_openai_compatible_auth_clears_openrouter_slot_cooldown() {
        let _guard = crate::storage::lock_test_env();
        // A request for an `openai-compatible` model runs through the
        // OpenRouter slot, so a 401 is recorded under `openrouter::global`, not
        // under the auth provider id that `/login` later reports.
        record_provider_unavailable_for_account("openrouter", "401 Unauthorized");
        assert!(
            ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS
                .read()
                .unwrap()
                .contains_key("openrouter::global")
        );
        assert!(provider_unavailability_detail_for_account("openrouter").is_some());

        for key in auth_provider_cooldown_keys("openai-compatible") {
            clear_provider_unavailable_for_account(key);
        }
        assert!(
            provider_unavailability_detail_for_account("openrouter").is_none(),
            "renewed openai-compatible login must clear the OpenRouter slot cooldown"
        );
    }

    #[test]
    fn auth_provider_cooldown_keys_map_auth_ids_to_runtime_slots() {
        // Every OpenAI-compatible profile, plus the ids routed through the
        // OpenRouter slot, clears the slot (and grok-build) rather than the id.
        for id in [
            "openrouter",
            "jcode",
            "grok-build",
            "azure-openai",
            "openai-compatible",
            "groq",
            "cerebras",
            " OpenAI-Compatible ",
        ] {
            let keys = auth_provider_cooldown_keys(id);
            assert!(keys.contains(&"openrouter"), "{id} -> {keys:?}");
            assert!(keys.contains(&"grok-build"), "{id} -> {keys:?}");
        }
        // API-key Claude records under the `anthropic-api` slot.
        assert_eq!(
            auth_provider_cooldown_keys("claude-api"),
            vec!["anthropic-api", "claude-api"]
        );
        // Ids that may run through either slot clear both.
        assert_eq!(
            auth_provider_cooldown_keys("openai-api"),
            vec!["openai-api", "openrouter", "grok-build"]
        );
        assert_eq!(
            auth_provider_cooldown_keys("anthropic-api"),
            vec!["anthropic-api", "openrouter", "grok-build"]
        );
        // Ids whose slot equals their auth id map to themselves.
        assert_eq!(auth_provider_cooldown_keys("openai"), vec!["openai"]);
        assert_eq!(auth_provider_cooldown_keys("claude"), vec!["claude"]);
        assert_eq!(auth_provider_cooldown_keys("bedrock"), vec!["bedrock"]);
        // Unknown ids have no slot and must not be echoed back as a key.
        assert!(auth_provider_cooldown_keys("not-a-provider").is_empty());
    }

    #[test]
    fn clearing_claude_api_auth_clears_anthropic_api_slot_cooldown() {
        let _guard = crate::storage::lock_test_env();
        record_provider_unavailable_for_account("anthropic-api", "401 Unauthorized");
        assert!(provider_unavailability_detail_for_account("anthropic-api").is_some());

        clear_provider_unavailable_for_auth_provider("claude-api");
        assert!(
            provider_unavailability_detail_for_account("anthropic-api").is_none(),
            "renewed Claude API-key login must clear the anthropic-api slot cooldown"
        );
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
