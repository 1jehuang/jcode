use super::openai_helpers::{classify_openai_limits, usage_percent_to_ratio};
use super::{
    AccountUsageSnapshot, ModelScopedUsageWindow, OpenAIUsageData, ProviderUsage, UsageData,
    UsageLimit,
};
use std::collections::HashMap;
use std::time::Instant;

/// Shared Anthropic usage cache used by the info widget, `/usage`, and
/// multi-account fallback logic so they don't hammer the same endpoint through
/// separate code paths.
static ANTHROPIC_USAGE_CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, UsageData>>> =
    std::sync::OnceLock::new();

static OPENAI_USAGE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn openai_usage_generation() -> u64 {
    OPENAI_USAGE_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Shared OpenAI usage cache keyed by account label/token prefix.
static OPENAI_ACCOUNT_USAGE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, OpenAIUsageData>>,
> = std::sync::OnceLock::new();

pub(super) fn anthropic_usage_cache() -> &'static std::sync::Mutex<HashMap<String, UsageData>> {
    ANTHROPIC_USAGE_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub(super) fn openai_usage_cache() -> &'static std::sync::Mutex<HashMap<String, OpenAIUsageData>> {
    OPENAI_ACCOUNT_USAGE_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Prime cold-start account routing with known exhausted quotas from the
/// authoritative per-account usage cache, not the advisory UI startup snapshot. Call only during provider
/// initialization, never from a quota accessor or renderer. Live process state
/// wins over disk, including newer probes and explicit quota resets.
pub(crate) fn hydrate_persisted_account_usage() {
    let persisted = super::disk_cache::saved_account_last_good();
    if persisted.is_empty() {
        return;
    }
    if let Ok(mut cache) = anthropic_usage_cache().lock() {
        for (key, usage) in persisted {
            if anthropic_known_exhausted(&usage) {
                cache.entry(key).or_insert(usage);
            }
        }
    }
}

/// Read fresh usage attributed to a saved account without probing credentials,
/// reading files, waiting for a cache lock, or scheduling a network refresh.
/// Missing, stale, and failed reports are unknown, not zero usage.
pub fn cached_account_usage_snapshot(
    provider: super::MultiAccountProviderKind,
    label: &str,
) -> Option<AccountUsageSnapshot> {
    cached_account_usage_status_snapshot(provider, label).filter(|usage| usage.error.is_none())
}

/// Read fresh account-scoped usage, including failed probes for status indicators.
/// A failed probe must not be interpreted as zero usage or an exhausted quota.
/// Like the quota-only accessor, this never probes or blocks the render thread.
pub fn cached_account_usage_status_snapshot(
    provider: super::MultiAccountProviderKind,
    label: &str,
) -> Option<AccountUsageSnapshot> {
    if let Some(remote) = super::remote_accounts::cached(provider, label) {
        return remote;
    }
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let key = format!("label:{label}");
    match provider {
        super::MultiAccountProviderKind::Anthropic => {
            let map = ANTHROPIC_USAGE_CACHE.get()?.try_lock().ok()?;
            let data = map.get(&key)?;
            if data.is_stale() {
                return None;
            }
            Some(anthropic_snapshot_from_usage(label.into(), None, data))
        }
        super::MultiAccountProviderKind::OpenAI => {
            let map = OPENAI_ACCOUNT_USAGE_CACHE.get()?.try_lock().ok()?;
            let data = map.get(&key)?;
            if data.is_stale() {
                return None;
            }
            Some(openai_snapshot_from_usage(label.into(), None, data))
        }
    }
}

/// Whether a saved account is known to be out of quota right now. Unlike
/// `cached_account_usage_snapshot`, an old sample still counts while the
/// exhausted window's reset time is in the future: a weekly limit observed an
/// hour ago is still binding, and routing a new session or a failover onto it
/// only wastes a request. Unknown usage is never treated as exhausted.
/// Never probes, reads credentials, or blocks on a contended cache lock.
pub fn account_known_exhausted(provider: super::MultiAccountProviderKind, label: &str) -> bool {
    if let Some(remote) = super::remote_accounts::cached(provider, label) {
        return remote.is_some_and(|snapshot| {
            snapshot.exhausted
                || (!snapshot.extra_usage_enabled
                    && provider == super::MultiAccountProviderKind::Anthropic
                    && [snapshot.five_hour_ratio, snapshot.seven_day_ratio]
                        .into_iter()
                        .flatten()
                        .any(|ratio| ratio >= 0.99)
                    && reset_in_future(snapshot.resets_at.as_deref()))
        });
    }
    let label = label.trim();
    if label.is_empty() {
        return false;
    }
    let key = format!("label:{label}");
    match provider {
        super::MultiAccountProviderKind::Anthropic => ANTHROPIC_USAGE_CACHE
            .get()
            .and_then(|cache| cache.try_lock().ok())
            .and_then(|map| map.get(&key).map(anthropic_known_exhausted))
            .unwrap_or(false),
        super::MultiAccountProviderKind::OpenAI => OPENAI_ACCOUNT_USAGE_CACHE
            .get()
            .and_then(|cache| cache.try_lock().ok())
            .and_then(|map| map.get(&key).map(openai_known_exhausted))
            .unwrap_or(false),
    }
}

/// Only on the request path: before refusing a cached Claude account, check
/// whether another process (e.g. Desktop polling) already observed recovery.
/// Never probe the network or hold the cache lock across disk I/O.
pub(crate) fn request_account_exhausted(
    provider: super::MultiAccountProviderKind,
    label: &str,
) -> bool {
    if !account_known_exhausted(provider, label) {
        return false;
    }
    if provider != super::MultiAccountProviderKind::Anthropic
        || super::remote_accounts::cached(provider, label).is_some()
    {
        return true;
    }
    let key = format!("label:{}", label.trim());
    if let Some(shared) = super::disk_cache::fresh(&key)
        && shared.last_error.is_none()
        && let Ok(mut cache) = anthropic_usage_cache().lock()
        && let Some(current) = cache.get_mut(&key)
        && shared.last_success_at > current.last_success_at
    {
        *current = shared;
        return anthropic_known_exhausted(current);
    }
    true
}

fn reset_in_future(reset: Option<&str>) -> bool {
    reset
        .and_then(|reset| chrono::DateTime::parse_from_rfc3339(reset).ok())
        .is_some_and(|reset| reset > chrono::Utc::now())
}

fn anthropic_known_exhausted(data: &UsageData) -> bool {
    // Extra usage serves turns past a full subscription window, so a 99%
    // reading is not exhaustion: let the provider response decide. A real
    // usage-limit response still marks the account unavailable downstream.
    if data.extra_usage_enabled {
        return false;
    }
    // The snapshot already discards rolled-over windows and failed probes
    // without a real last-good sample.
    let snapshot = anthropic_snapshot_from_usage(String::new(), None, data);
    let dated = |ratio: Option<f32>, reset: Option<&str>| {
        ratio.is_some_and(|ratio| ratio >= 0.99) && reset_in_future(reset)
    };
    dated(
        snapshot.five_hour_ratio,
        data.five_hour_resets_at.as_deref(),
    ) || dated(
        snapshot.seven_day_ratio,
        data.seven_day_resets_at.as_deref(),
    ) || (!data.is_stale() && snapshot.exhausted)
}

fn openai_known_exhausted(data: &OpenAIUsageData) -> bool {
    if !data.is_stale() && data.last_error.is_none() && data.exhausted() {
        return true;
    }
    // OpenAI can round to 100% while still serving, so a stale sample only
    // counts when the provider also enforced the limit.
    data.hard_limit_reached
        && [data.five_hour.as_ref(), data.seven_day.as_ref()]
            .into_iter()
            .flatten()
            .any(|window| {
                window.usage_ratio >= 0.99 && reset_in_future(window.resets_at.as_deref())
            })
}

#[cfg(test)]
mod account_snapshot_tests {
    use super::*;
    use crate::usage::{MultiAccountProviderKind, OpenAIUsageWindow};

    #[test]
    fn persisted_routing_hydration_honors_resets_and_never_replaces_live_usage() {
        let _guard = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => crate::env::set_var("JCODE_HOME", value),
                    None => crate::env::remove_var("JCODE_HOME"),
                }
            }
        }
        let _restore = Restore(jcode_env::var_os("JCODE_HOME"));
        crate::env::set_var("JCODE_HOME", dir.path());
        for (label, reset) in [
            ("hydrate-future", "2999-01-01T00:00:00Z"),
            ("hydrate-reset", "2020-01-01T00:00:00Z"),
            ("hydrate-invalid", "invalid"),
            ("hydrate-live", "2999-01-01T00:00:00Z"),
        ] {
            super::super::disk_cache::store_success(
                &format!("label:{label}"),
                &UsageData {
                    seven_day: 1.0,
                    seven_day_resets_at: Some(reset.into()),
                    ..Default::default()
                },
            );
        }
        let live = UsageData {
            seven_day: 0.2,
            fetched_at: Some(Instant::now()),
            ..Default::default()
        };
        store_anthropic_usage("label:hydrate-live".into(), live.clone());
        hydrate_persisted_account_usage();
        let mut cache = anthropic_usage_cache().lock().unwrap();
        assert!(anthropic_known_exhausted(&cache["label:hydrate-future"]));
        assert!(!cache.contains_key("label:hydrate-reset"));
        assert!(!cache.contains_key("label:hydrate-invalid"));
        assert_eq!(cache["label:hydrate-live"].seven_day, live.seven_day);
        for label in [
            "hydrate-future",
            "hydrate-reset",
            "hydrate-invalid",
            "hydrate-live",
        ] {
            cache.remove(&format!("label:{label}"));
        }
    }

    #[test]
    fn stale_samples_stay_exhausted_until_their_window_resets() {
        let future = (chrono::Utc::now() + chrono::Duration::days(6)).to_rfc3339();
        let past = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        let old = Instant::now()
            .checked_sub(std::time::Duration::from_secs(70 * 60))
            .unwrap();
        let window = |ratio: f32, reset: &str| OpenAIUsageWindow {
            name: "7d".into(),
            usage_ratio: ratio,
            resets_at: Some(reset.to_string()),
        };
        let openai = OpenAIUsageData {
            seven_day: Some(window(1.0, &future)),
            hard_limit_reached: true,
            fetched_at: Some(old),
            ..Default::default()
        };
        assert!(openai.is_stale());
        assert!(openai_known_exhausted(&openai));
        // Rolled over, rounded-but-not-enforced, and headroom are not exhausted.
        let rolled = OpenAIUsageData {
            seven_day: Some(window(1.0, &past)),
            ..openai.clone()
        };
        assert!(!openai_known_exhausted(&rolled));
        let soft = OpenAIUsageData {
            hard_limit_reached: false,
            ..openai.clone()
        };
        assert!(!openai_known_exhausted(&soft));
        let headroom = OpenAIUsageData {
            seven_day: Some(window(0.4, &future)),
            ..openai
        };
        assert!(!openai_known_exhausted(&headroom));

        let anthropic = UsageData {
            five_hour: 1.0,
            five_hour_resets_at: Some(
                (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            ),
            seven_day: 0.2,
            fetched_at: Some(old),
            last_success_at: Some(old),
            ..Default::default()
        };
        assert!(anthropic_known_exhausted(&anthropic));
        // A later failed probe keeps the dated last-good exhaustion.
        let errored = UsageData {
            last_error: Some("HTTP 429".into()),
            ..anthropic.clone()
        };
        assert!(anthropic_known_exhausted(&errored));
        let reset = UsageData {
            five_hour_resets_at: Some(past),
            ..anthropic
        };
        assert!(!anthropic_known_exhausted(&reset));
        assert!(!anthropic_known_exhausted(&UsageData::default()));

        // Extra usage enabled: a full window is not local exhaustion, and
        // the snapshot carried to remote clients says so.
        let full = UsageData {
            five_hour: 1.0,
            five_hour_resets_at: Some(
                (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            ),
            seven_day: 1.0,
            seven_day_resets_at: Some(
                (chrono::Utc::now() + chrono::Duration::days(6)).to_rfc3339(),
            ),
            fetched_at: Some(Instant::now()),
            last_success_at: Some(Instant::now()),
            ..Default::default()
        };
        assert!(anthropic_known_exhausted(&full));
        let extra = UsageData {
            extra_usage_enabled: true,
            ..full.clone()
        };
        assert!(!anthropic_known_exhausted(&extra));
        let snapshot = anthropic_snapshot_from_usage("extra".into(), None, &extra);
        assert!(snapshot.extra_usage_enabled);
        assert!(!snapshot.exhausted);
        let plain = anthropic_snapshot_from_usage("plain".into(), None, &full);
        assert!(!plain.extra_usage_enabled);
        assert!(plain.exhausted);
    }

    #[test]
    fn remote_full_window_is_exhausted_only_without_extra_usage() {
        // The remote mirror is process-global; serialize with the other
        // tests that publish into it and always clear it afterwards.
        let _guard = crate::storage::lock_test_env();
        struct ClearRemote;
        impl Drop for ClearRemote {
            fn drop(&mut self) {
                super::super::remote_accounts::clear_remote_account_usage();
            }
        }
        let _clear = ClearRemote;
        let label = "remote-extra-usage-test";
        let resets_at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let snapshot = jcode_protocol::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: label.into(),
            email: None,
            exhausted: false,
            extra_usage_enabled: true,
            primary_label: Some("5h".into()),
            five_hour_ratio: Some(1.0),
            secondary_label: Some("7d".into()),
            five_hour_resets_at: Some(resets_at.clone()),
            seven_day_resets_at: Some(resets_at.clone()),
            seven_day_ratio: Some(1.0),
            resets_at: Some(resets_at),
            error: None,
            banked_resets: None,
            banked_expires_at: None,
            banked_next_at: None,
        };
        super::super::remote_accounts::set_remote_account_usage(vec![snapshot.clone()], Vec::new());
        assert!(!account_known_exhausted(
            MultiAccountProviderKind::Anthropic,
            label
        ));

        // Losing the flag between daemon and client must flip the same
        // full-window snapshot back to exhausted.
        let mut without_extra_usage = snapshot;
        without_extra_usage.extra_usage_enabled = false;
        super::super::remote_accounts::set_remote_account_usage(
            vec![without_extra_usage],
            Vec::new(),
        );
        assert!(account_known_exhausted(
            MultiAccountProviderKind::Anthropic,
            label
        ));
    }

    #[test]
    fn anthropic_keys_share_saved_identity_without_exposing_token_prefixes() {
        let token = "shared-prefix-20chars-account-a";
        let accounts = [("saved-a", token)];
        let key =
            |label| anthropic_usage_cache_key_with_accounts(token, label, accounts.into_iter());
        assert_eq!(key(Some("saved-a")), "label:saved-a");
        assert_eq!(key(None), key(Some("saved-a")));
        assert_eq!(key(Some("default")), key(None));
        let unknown = anthropic_usage_cache_key_with_accounts(token, None, std::iter::empty());
        let other = anthropic_usage_cache_key_with_accounts(
            "shared-prefix-20chars-account-b",
            None,
            std::iter::empty(),
        );
        assert_ne!(unknown, other);
        assert!(unknown.starts_with("token:sha256:"));
        assert!(!unknown.contains("shared-prefix"));
        assert_eq!(
            unknown,
            anthropic_usage_cache_key_with_accounts(token, Some("default"), std::iter::empty())
        );
    }

    #[test]
    fn anthropic_snapshot_either_shared_window_exhausted_and_errors_unknown() {
        for (five_hour, seven_day, expected) in [
            (1.0, 0.2, true),
            (0.2, 1.0, true),
            (1.0, 1.0, true),
            (0.2, 0.3, false),
        ] {
            let mut usage = UsageData {
                five_hour,
                seven_day,
                fetched_at: Some(Instant::now()),
                ..Default::default()
            };
            let snapshot = anthropic_snapshot_from_usage("scope".into(), None, &usage);
            assert_eq!(snapshot.exhausted, expected);
            assert_eq!(snapshot.five_hour_ratio, Some(five_hour));
            assert_eq!(snapshot.seven_day_ratio, Some(seven_day));
            usage.last_error = Some("transport failed".into());
            let unknown = anthropic_snapshot_from_usage("scope".into(), None, &usage);
            assert!(!unknown.exhausted);
            assert!(unknown.five_hour_ratio.is_none());
            assert!(unknown.seven_day_ratio.is_none());
            assert!(unknown.error.is_some());
        }
    }

    #[test]
    fn cached_account_snapshot_is_scoped_fresh_and_nonblocking() {
        let label = "router-cache-only-test";
        let key = format!("label:{label}");
        let provider = MultiAccountProviderKind::Anthropic;
        let data = UsageData {
            five_hour: 0.42,
            fetched_at: Some(Instant::now()),
            ..Default::default()
        };
        store_anthropic_usage(key.clone(), data.clone());
        let snapshot = cached_account_usage_snapshot(provider, label).unwrap();
        assert_eq!(snapshot.five_hour_ratio, Some(0.42));
        assert_eq!(snapshot.label, label);
        assert!(cached_account_usage_snapshot(provider, "router-other-account").is_none());
        assert!(cached_account_usage_status_snapshot(provider, "router-other-account").is_none());
        assert!(cached_account_usage_status_snapshot(provider, " ").is_none());
        assert!(cached_account_usage_snapshot(MultiAccountProviderKind::OpenAI, label).is_none());
        {
            let _guard = anthropic_usage_cache().lock().unwrap();
            assert!(cached_account_usage_snapshot(provider, label).is_none());
            assert!(cached_account_usage_status_snapshot(provider, label).is_none());
        }
        store_anthropic_usage(
            key.clone(),
            UsageData {
                fetched_at: Some(
                    Instant::now()
                        - super::super::ANTHROPIC_CACHE_DURATION
                        - std::time::Duration::from_secs(1),
                ),
                ..data.clone()
            },
        );
        assert!(cached_account_usage_snapshot(provider, label).is_none());
        assert!(cached_account_usage_status_snapshot(provider, label).is_none());
        store_anthropic_usage(
            key.clone(),
            UsageData {
                last_error: Some("unavailable".into()),
                last_success_at: Some(Instant::now()),
                five_hour_resets_at: Some(
                    (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                ),
                ..data
            },
        );
        assert!(cached_account_usage_snapshot(provider, label).is_none());
        let stale = cached_account_usage_status_snapshot(provider, label).unwrap();
        assert_eq!(stale.error.as_deref(), Some("unavailable"));
        assert_eq!(stale.five_hour_ratio, Some(0.42));
        assert!(!stale.exhausted);
        anthropic_usage_cache().lock().unwrap().remove(&key);
    }

    #[test]
    fn pool_prefers_fresh_quota_within_priority_tier() {
        use crate::auth::account_pool::AccountPool;
        let unknown = "claude:quota-order-unknown".to_string();
        let healthy = "claude:quota-order-healthy".to_string();
        let lower = "claude:quota-order-lower".to_string();
        let mut pool = AccountPool::default();
        pool.members = vec![unknown.clone(), healthy.clone(), lower.clone()];
        pool.set_priority(&unknown, 0);
        pool.set_priority(&healthy, 0);
        pool.set_priority(&lower, 1);
        let key = "label:quota-order-healthy".to_string();
        let data = UsageData {
            five_hour: 0.2,
            fetched_at: Some(Instant::now()),
            ..Default::default()
        };
        store_anthropic_usage(key.clone(), data.clone());
        assert_eq!(
            pool.ordered_members(),
            vec![healthy.clone(), unknown.clone(), lower.clone()]
        );
        let accounts = pool
            .members
            .iter()
            .map(|key| (key.clone(), true))
            .collect::<Vec<_>>();
        assert_eq!(pool.partition(&accounts).0[0], healthy);
        assert_eq!(
            pool.rotation(
                "claude",
                Some("quota-order-lower"),
                &[
                    "quota-order-unknown".into(),
                    "quota-order-healthy".into(),
                    "quota-order-lower".into()
                ]
            )[0],
            "quota-order-healthy"
        );
        pool.set_priority(&healthy, 1);
        assert_eq!(pool.ordered_members()[0], unknown);
        pool.set_priority(&healthy, 0);
        for data in [
            UsageData {
                last_error: Some("HTTP 429".into()),
                ..data.clone()
            },
            UsageData {
                fetched_at: Some(
                    Instant::now()
                        - super::super::ANTHROPIC_CACHE_DURATION
                        - std::time::Duration::from_secs(1),
                ),
                ..data.clone()
            },
            UsageData {
                five_hour: 1.0,
                seven_day: 1.0,
                ..data.clone()
            },
        ] {
            store_anthropic_usage(key.clone(), data);
            assert_eq!(pool.ordered_members()[0], unknown);
        }
        pool.excluded.push(healthy.clone());
        assert!(!pool.ordered_members().contains(&healthy));
        anthropic_usage_cache().lock().unwrap().remove(&key);
    }
}

pub(super) fn invalidate_openai_usage_after_reset(access_token: &str, account_label: Option<&str>) {
    if let Ok(mut map) = openai_usage_cache().lock() {
        OPENAI_USAGE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if account_label.is_none() && access_token.is_empty() {
            // A daemon cannot receive the TUI's bearer token over the protocol.
            // Legacy/external OAuth caches have token keys, not account labels.
            map.retain(|key, _| !key.starts_with("token:"));
        } else {
            map.remove(&openai_usage_cache_key(access_token, account_label));
            map.remove(&openai_usage_cache_key(access_token, None));
        }
    }
    if let Ok(mut cache) = super::PROVIDER_USAGE_CACHE.lock() {
        // Removing just OpenAI can leave an all-fresh map of other providers,
        // causing fetch_all_provider_usage to skip fetching OpenAI entirely.
        // Their per-account caches remain intact, so clearing this aggregate is cheap.
        *cache = None;
    }
}

/// Forget one Claude login's quota after a session-limit reset so the next
/// check fetches fresh limits. `None` clears token-keyed (unlabelled) entries.
pub(super) fn invalidate_anthropic_usage_after_reset(account_label: Option<&str>) {
    let label = account_label
        .map(str::trim)
        .filter(|label| !label.is_empty());
    if let Ok(mut map) = anthropic_usage_cache().lock() {
        match label {
            Some(label) => {
                map.remove(&format!("label:{label}"));
            }
            None => {
                map.retain(|key, _| !key.starts_with("token:") && key != "label:default");
            }
        }
    }
    // Never hold the memory mutex while waiting for the on-disk transaction.
    // Fetch completion writes disk first, then memory.
    match label {
        Some(label) => {
            let key = format!("label:{label}");
            super::disk_cache::invalidate(|candidate| candidate == key);
        }
        None => {
            super::disk_cache::invalidate(|key| key.starts_with("token:") || key == "label:default")
        }
    }
    if let Ok(mut cache) = super::PROVIDER_USAGE_CACHE.lock() {
        // As for OpenAI: a partially cleared aggregate would skip the refetch.
        *cache = None;
    }
}

pub(super) fn anthropic_usage_cache_key(access_token: &str, account_label: Option<&str>) -> String {
    let accounts = crate::auth::claude::list_accounts().unwrap_or_default();
    anthropic_usage_cache_key_with_accounts(
        access_token,
        account_label,
        accounts
            .iter()
            .map(|a| (a.label.as_str(), a.access.as_str())),
    )
}

fn anthropic_usage_cache_key_with_accounts<'a>(
    access_token: &str,
    account_label: Option<&str>,
    accounts: impl Iterator<Item = (&'a str, &'a str)>,
) -> String {
    // Routing passes a token while account polling passes a label. Resolve the
    // exact full token so both paths share freshness and, critically, backoff.
    if !access_token.is_empty()
        && let Some((label, _)) = accounts
            .into_iter()
            .find(|(_, token)| *token == access_token)
    {
        return format!("label:{label}");
    }
    if let Some(label) = account_label
        .map(str::trim)
        .filter(|label| !label.is_empty() && *label != "default")
    {
        return format!("label:{}", label);
    }

    // Unknown/external credentials have no stable saved label. Never persist
    // credential prefixes, and never merge tokens that share the same prefix.
    use sha2::{Digest, Sha256};
    format!(
        "token:sha256:{}",
        hex::encode(Sha256::digest(access_token.as_bytes()))
    )
}

pub(super) fn openai_usage_cache_key(access_token: &str, account_label: Option<&str>) -> String {
    if let Some(label) = account_label
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        return format!("label:{}", label);
    }

    let prefix = access_token
        .get(..20)
        .unwrap_or(access_token)
        .trim()
        .to_string();
    format!("token:{}", prefix)
}

pub(super) fn cached_anthropic_usage(cache_key: &str) -> Option<UsageData> {
    let cache = anthropic_usage_cache();
    let map = cache.lock().ok()?;
    let cached = map.get(cache_key)?.clone();
    (!cached.is_stale()).then_some(cached)
}

/// Credential refresh callers must respect the shared backoff too, before
/// attempting any network operation with an expired credential.
pub(super) fn cached_or_shared_anthropic_usage(cache_key: &str) -> Option<UsageData> {
    let cached = cached_anthropic_usage(cache_key);
    if let Some(error) = cached.as_ref().and_then(|data| data.last_error.as_deref()) {
        // Another process may have observed fresh model-response quotas or
        // repaired the login while this daemon still holds an old failure.
        if let Some(data) = super::disk_cache::fresh(cache_key) {
            store_anthropic_usage(cache_key.to_string(), data.clone());
            return Some(data);
        }
        // Only a removed auth failure signifies a relogin. A missing file
        // must not cancel the RAM copy of a provider's throttle deadline.
        if super::anthropic_response::is_auth_failure(error) {
            if let Ok(mut cache) = anthropic_usage_cache().lock() {
                cache.remove(cache_key);
            }
            return None;
        }
        return cached;
    }
    cached.or_else(|| {
        let data = super::disk_cache::fresh(cache_key)?;
        store_anthropic_usage(cache_key.to_string(), data.clone());
        Some(data)
    })
}

pub(super) fn store_anthropic_usage(cache_key: String, data: UsageData) {
    if let Ok(mut map) = anthropic_usage_cache().lock() {
        map.insert(cache_key, data);
    }
}

pub(super) fn cached_openai_usage(cache_key: &str) -> Option<OpenAIUsageData> {
    let cache = openai_usage_cache();
    let map = cache.lock().ok()?;
    let cached = map.get(cache_key)?.clone();
    (!cached.is_stale()).then_some(cached)
}

/// A recent successful snapshot that may stand in for a failed transport
/// probe. Rolled-over windows and old data are never reused.
pub(super) fn recent_good_openai_usage(cache_key: &str) -> Option<OpenAIUsageData> {
    let cache = openai_usage_cache();
    let map = cache.lock().ok()?;
    let cached = map.get(cache_key)?;
    let recent = cached
        .fetched_at
        .is_some_and(|at| at.elapsed() <= super::TRANSPORT_LAST_GOOD_MAX_AGE);
    let rolled_over = super::display::usage_reset_passed([
        cached
            .five_hour
            .as_ref()
            .and_then(|w| w.resets_at.as_deref()),
        cached
            .seven_day
            .as_ref()
            .and_then(|w| w.resets_at.as_deref()),
        cached.spark.as_ref().and_then(|w| w.resets_at.as_deref()),
    ]);
    (recent && !rolled_over && cached.last_error.is_none() && cached.has_limits())
        .then(|| cached.clone())
}

#[cfg(test)]
pub(super) fn store_openai_usage(cache_key: String, data: OpenAIUsageData) {
    store_openai_usage_for_generation(openai_usage_generation(), cache_key, data);
}

pub(super) fn store_openai_usage_for_generation(
    generation: u64,
    cache_key: String,
    data: OpenAIUsageData,
) {
    if let Ok(mut map) = openai_usage_cache().lock() {
        // A request begun before a reset must not reinstate the old exhausted quota.
        if generation != openai_usage_generation() {
            return;
        }
        let previous = map.get(&cache_key).cloned();
        let previous_exhausted = previous
            .as_ref()
            .map(OpenAIUsageData::exhausted)
            .unwrap_or(false);
        let current_exhausted = data.exhausted();
        let previous_hard_limit = previous
            .as_ref()
            .map(|usage| usage.hard_limit_reached)
            .unwrap_or(false);
        if previous.is_none()
            || previous_exhausted != current_exhausted
            || previous_hard_limit != data.hard_limit_reached
        {
            crate::logging::info(&format!(
                "OpenAI limit diag: usage cache update key={} prev_exhausted={} new_exhausted={} prev_hard_limit={} new_hard_limit={} snapshot=({})",
                cache_key,
                previous_exhausted,
                current_exhausted,
                previous_hard_limit,
                data.hard_limit_reached,
                data.diagnostic_fields()
            ));
        }
        map.insert(cache_key, data);
    }
}

pub(super) fn provider_report_from_usage_data(
    display_name: String,
    data: &UsageData,
) -> ProviderUsage {
    if let Some(error) = &data.last_error {
        return ProviderUsage {
            provider_name: display_name,
            error: Some(error.clone()),
            ..Default::default()
        };
    }

    let mut limits = Vec::new();
    limits.push(UsageLimit {
        name: "5-hour window".to_string(),
        usage_percent: data.five_hour * 100.0,
        resets_at: data.five_hour_resets_at.clone(),
    });
    limits.push(UsageLimit {
        name: "7-day window".to_string(),
        usage_percent: data.seven_day * 100.0,
        resets_at: data.seven_day_resets_at.clone(),
    });
    if let Some(opus) = data.seven_day_opus {
        limits.push(UsageLimit {
            name: "7-day Opus window".to_string(),
            usage_percent: opus * 100.0,
            resets_at: data.seven_day_resets_at.clone(),
        });
    }
    for window in &data.model_scoped {
        limits.push(UsageLimit {
            name: format!("7-day {} window", window.model_name),
            usage_percent: window.utilization * 100.0,
            resets_at: window.resets_at.clone(),
        });
    }

    let mut extra_info = Vec::new();
    extra_info.push((
        "Extra usage (long context)".to_string(),
        if data.extra_usage_enabled {
            "enabled".to_string()
        } else {
            "disabled".to_string()
        },
    ));

    ProviderUsage {
        provider_name: display_name,
        limits,
        extra_info,
        ..ProviderUsage::default()
    }
}

pub(super) fn usage_data_from_provider_report(report: &ProviderUsage) -> UsageData {
    if let Some(error) = &report.error {
        return UsageData {
            fetched_at: Some(Instant::now()),
            last_error: Some(error.clone()),
            ..Default::default()
        };
    }

    let five_hour = report
        .limits
        .iter()
        .find(|limit| limit.name == "5-hour window");
    let seven_day = report
        .limits
        .iter()
        .find(|limit| limit.name == "7-day window");
    let seven_day_opus = report
        .limits
        .iter()
        .find(|limit| limit.name == "7-day Opus window");
    let model_scoped = report
        .limits
        .iter()
        .filter_map(|limit| {
            let model_name = limit.name.strip_prefix("7-day ")?.strip_suffix(" window")?;
            if model_name == "Opus" {
                return None;
            }
            Some(ModelScopedUsageWindow {
                model_name: model_name.to_string(),
                utilization: usage_percent_to_ratio(limit.usage_percent),
                resets_at: limit.resets_at.clone(),
            })
        })
        .collect();
    let extra_usage_enabled = report.extra_info.iter().find_map(|(key, value)| {
        if key == "Extra usage (long context)" {
            Some(value == "enabled")
        } else {
            None
        }
    });

    UsageData {
        five_hour: five_hour
            .map(|limit| usage_percent_to_ratio(limit.usage_percent))
            .unwrap_or(0.0),
        five_hour_resets_at: five_hour.and_then(|limit| limit.resets_at.clone()),
        seven_day: seven_day
            .map(|limit| usage_percent_to_ratio(limit.usage_percent))
            .unwrap_or(0.0),
        seven_day_resets_at: seven_day.and_then(|limit| limit.resets_at.clone()),
        seven_day_opus: seven_day_opus.map(|limit| usage_percent_to_ratio(limit.usage_percent)),
        model_scoped,
        extra_usage_enabled: extra_usage_enabled.unwrap_or(false),
        fetched_at: Some(Instant::now()),
        // Reports do not carry the original probe timestamp or retry deadline.
        // Only a successful report with actual limits proves last-good quota.
        last_success_at: (report.error.is_none() && !report.limits.is_empty()).then(Instant::now),
        refresh_after: None,
        last_error: report.error.clone(),
    }
}

pub(super) fn openai_usage_data_from_provider_report(report: &ProviderUsage) -> OpenAIUsageData {
    let mut data = classify_openai_limits(&report.limits);
    data.hard_limit_reached = report.hard_limit_reached;
    if report.error.is_none() {
        data.openai_credits = report.openai_credits.clone();
        data.openai_reset_credits = report.openai_reset_credits.clone();
    }
    data.fetched_at = Some(Instant::now());
    data.last_error = report.error.clone();
    data
}

pub(super) fn provider_report_from_openai_usage_data(
    display_name: String,
    data: &OpenAIUsageData,
) -> ProviderUsage {
    if let Some(error) = &data.last_error {
        return ProviderUsage {
            provider_name: display_name,
            error: Some(error.clone()),
            ..Default::default()
        };
    }

    let mut limits = Vec::new();
    if let Some(window) = &data.five_hour {
        limits.push(UsageLimit {
            name: window.name.clone(),
            usage_percent: window.usage_ratio * 100.0,
            resets_at: window.resets_at.clone(),
        });
    }
    if let Some(window) = &data.seven_day {
        limits.push(UsageLimit {
            name: window.name.clone(),
            usage_percent: window.usage_ratio * 100.0,
            resets_at: window.resets_at.clone(),
        });
    }
    if let Some(window) = &data.spark {
        limits.push(UsageLimit {
            name: window.name.clone(),
            usage_percent: window.usage_ratio * 100.0,
            resets_at: window.resets_at.clone(),
        });
    }

    ProviderUsage {
        provider_name: display_name,
        limits,
        hard_limit_reached: data.hard_limit_reached,
        // Transport failures can reuse old window data. Never present an expired
        // balance as a fresh reading, or refresh the observation time on cache hits.
        openai_credits: if data.is_stale() {
            None
        } else {
            data.openai_credits.clone()
        },
        openai_reset_credits: data.openai_reset_credits.clone(),
        ..ProviderUsage::default()
    }
}

pub(super) fn openai_snapshot_from_usage(
    label: String,
    email: Option<String>,
    usage: &OpenAIUsageData,
) -> AccountUsageSnapshot {
    let five_hour_ratio = usage.five_hour.as_ref().map(|window| window.usage_ratio);
    let seven_day_ratio = usage.seven_day.as_ref().map(|window| window.usage_ratio);
    let exhausted = usage.exhausted();
    let five_hour_resets_at = usage.five_hour.as_ref().and_then(|w| w.resets_at.clone());
    let seven_day_resets_at = usage.seven_day.as_ref().and_then(|w| w.resets_at.clone());

    AccountUsageSnapshot {
        additional_windows: usage
            .spark
            .iter()
            .chain(usage.additional_windows.iter())
            .map(|window| jcode_protocol::AccountUsageWindow {
                label: window.name.trim_end_matches(" window").to_string(),
                usage_ratio: window.usage_ratio,
                resets_at: window.resets_at.clone(),
            })
            .collect(),
        label,
        email,
        exhausted,
        extra_usage_enabled: false,
        primary_label: usage
            .five_hour
            .as_ref()
            .map(|window| window.name.trim_end_matches(" window").to_string()),
        five_hour_ratio,
        secondary_label: usage
            .seven_day
            .as_ref()
            .map(|window| window.name.trim_end_matches(" window").to_string()),
        seven_day_ratio,
        resets_at: five_hour_resets_at
            .clone()
            .or_else(|| seven_day_resets_at.clone()),
        five_hour_resets_at,
        seven_day_resets_at,
        error: usage.last_error.clone(),
    }
}

pub(super) fn anthropic_snapshot_from_usage(
    label: String,
    email: Option<String>,
    usage: &UsageData,
) -> AccountUsageSnapshot {
    // Error timestamps alone are not evidence of known quota: failed first
    // probes contain default zeroes. Only a real last-good sample with a
    // still-open, explicitly dated window is safe to show as stale.
    let ratio = |value: f32, reset: Option<&str>| {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return None;
        }
        let future_reset = reset
            .and_then(|reset| chrono::DateTime::parse_from_rfc3339(reset).ok())
            .is_some_and(|reset| reset > chrono::Utc::now());
        if usage.last_error.is_none() {
            // A success can remain cached across a reset while polling backs
            // off. Never route or display the rolled-over window as current.
            return (reset.is_none() || future_reset).then_some(value);
        }
        (usage.last_success_at.is_some() && usage.fetched_at.is_some() && future_reset)
            .then_some(value)
    };
    let five_hour_ratio = ratio(usage.five_hour, usage.five_hour_resets_at.as_deref());
    let seven_day_ratio = ratio(usage.seven_day, usage.seven_day_resets_at.as_deref());
    AccountUsageSnapshot {
        additional_windows: usage
            .model_scoped
            .iter()
            .filter_map(|window| {
                Some(jcode_protocol::AccountUsageWindow {
                    label: format!("{} 7d", window.model_name),
                    usage_ratio: ratio(window.utilization, window.resets_at.as_deref())?,
                    resets_at: window.resets_at.clone(),
                })
            })
            .chain(
                usage
                    .seven_day_opus
                    .filter(|_| {
                        !usage
                            .model_scoped
                            .iter()
                            .any(|window| window.model_name.eq_ignore_ascii_case("opus"))
                    })
                    .and_then(|value| {
                        Some(jcode_protocol::AccountUsageWindow {
                            label: "Opus 7d".into(),
                            usage_ratio: ratio(value, usage.seven_day_resets_at.as_deref())?,
                            resets_at: usage.seven_day_resets_at.clone(),
                        })
                    }),
            )
            .collect(),
        label,
        email,
        exhausted: !usage.extra_usage_enabled
            && usage.last_error.is_none()
            && [five_hour_ratio, seven_day_ratio]
                .into_iter()
                .flatten()
                .any(|ratio| ratio >= 0.99),
        extra_usage_enabled: usage.extra_usage_enabled,
        primary_label: Some("5h".to_string()),
        five_hour_ratio,
        secondary_label: Some("7d".to_string()),
        seven_day_ratio,
        five_hour_resets_at: five_hour_ratio.and(usage.five_hour_resets_at.clone()),
        seven_day_resets_at: seven_day_ratio.and(usage.seven_day_resets_at.clone()),
        resets_at: five_hour_ratio
            .and(usage.five_hour_resets_at.clone())
            .or_else(|| seven_day_ratio.and(usage.seven_day_resets_at.clone())),
        error: super::usage_error_with_retry(usage.last_error.clone(), usage.refresh_after),
    }
}

#[cfg(test)]
mod stale_account_snapshot_tests {
    use super::*;

    #[test]
    fn account_snapshot_preserves_all_model_and_future_provider_windows() {
        let data = UsageData {
            model_scoped: vec![
                super::super::ModelScopedUsageWindow {
                    model_name: "Fable".into(),
                    utilization: 0.73,
                    resets_at: None,
                },
                super::super::ModelScopedUsageWindow {
                    model_name: "Future Zenith 界".into(),
                    utilization: 0.61,
                    resets_at: None,
                },
            ],
            seven_day_opus: Some(0.28),
            ..Default::default()
        };
        let snapshot = anthropic_snapshot_from_usage("models".into(), None, &data);
        assert_eq!(snapshot.additional_windows.len(), 3);
        assert_eq!(snapshot.additional_windows[0].label, "Fable 7d");
        assert_eq!(snapshot.additional_windows[0].usage_ratio, 0.73);
        assert_eq!(snapshot.additional_windows[1].label, "Future Zenith 界 7d");
        assert_eq!(snapshot.additional_windows[1].usage_ratio, 0.61);
        assert_eq!(snapshot.additional_windows[2].label, "Opus 7d");
        assert!(snapshot.summary().contains("Fable 7d 73%"));
        assert!(snapshot.summary().contains("Future Zenith 界 7d 61%"));

        let limits = [
            "5-hour",
            "7-day",
            "Codex Spark",
            "Future monthly",
            "Future daily",
        ]
        .into_iter()
        .map(|name| super::super::UsageLimit {
            name: name.into(),
            usage_percent: 32.0,
            resets_at: match name {
                "5-hour" => Some("2099-01-01T01:00:00Z".into()),
                "7-day" => Some("2099-01-04T02:00:00Z".into()),
                _ => None,
            },
        })
        .collect::<Vec<_>>();
        let usage = classify_openai_limits(&limits);
        assert_eq!(usage.additional_windows.len(), 2);
        let snapshot = openai_snapshot_from_usage("future".into(), None, &usage);
        assert_eq!(snapshot.additional_windows.len(), 3);
        assert_eq!(snapshot.five_hour_resets_at, limits[0].resets_at);
        assert_eq!(snapshot.seven_day_resets_at, limits[1].resets_at);
        assert_eq!(snapshot.additional_windows[0].label, "Codex Spark");
        assert_eq!(snapshot.additional_windows[1].label, "Future monthly");
        assert_eq!(snapshot.additional_windows[2].label, "Future daily");
        assert!(
            snapshot
                .additional_windows
                .iter()
                .all(|window| window.usage_ratio == 0.32)
        );
    }

    fn last_good() -> UsageData {
        UsageData {
            five_hour: 1.0,
            seven_day: 0.42,
            five_hour_resets_at: Some(
                (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            ),
            seven_day_resets_at: Some(
                (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339(),
            ),
            fetched_at: Some(Instant::now()),
            last_success_at: Some(Instant::now()),
            last_error: Some("HTTP 429".into()),
            ..Default::default()
        }
    }

    #[test]
    fn stale_limits_preserve_error_but_never_exhaust_or_route() {
        let data = last_good();
        let snapshot = anthropic_snapshot_from_usage("stale-test".into(), None, &data);
        assert_eq!(snapshot.five_hour_ratio, Some(1.0));
        assert_eq!(snapshot.seven_day_ratio, Some(0.42));
        assert_eq!(snapshot.error.as_deref(), Some("HTTP 429"));
        assert!(!snapshot.exhausted);
    }

    #[test]
    fn additional_model_windows_filter_expiry_invalid_values_and_unproven_stale_data() {
        let mut data = last_good();
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        data.model_scoped = vec![
            super::super::ModelScopedUsageWindow {
                model_name: "Fable".into(),
                utilization: 0.8,
                resets_at: Some(future),
            },
            super::super::ModelScopedUsageWindow {
                model_name: "Expired".into(),
                utilization: 1.0,
                resets_at: Some(past),
            },
            super::super::ModelScopedUsageWindow {
                model_name: "Invalid".into(),
                utilization: f32::NAN,
                resets_at: None,
            },
        ];
        let snapshot = anthropic_snapshot_from_usage("test".into(), None, &data);
        assert_eq!(snapshot.additional_windows.len(), 1);
        assert_eq!(snapshot.additional_windows[0].label, "Fable 7d");
        assert!(!snapshot.exhausted);
        data.last_success_at = None;
        assert!(
            anthropic_snapshot_from_usage("test".into(), None, &data)
                .additional_windows
                .is_empty()
        );
    }

    #[test]
    fn stale_limits_require_provenance_and_each_unexpired_valid_window() {
        let snapshot = |data: &UsageData| anthropic_snapshot_from_usage("test".into(), None, data);
        let mut data = last_good();
        data.last_success_at = None;
        assert!(snapshot(&data).five_hour_ratio.is_none());
        assert!(snapshot(&data).seven_day_ratio.is_none());
        data = last_good();
        data.fetched_at = None;
        assert!(snapshot(&data).five_hour_ratio.is_none());
        data = last_good();
        for reset in [
            None,
            Some("invalid".into()),
            Some((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339()),
        ] {
            data.five_hour_resets_at = reset;
            assert!(snapshot(&data).five_hour_ratio.is_none());
            assert_eq!(snapshot(&data).seven_day_ratio, Some(0.42));
            assert_eq!(snapshot(&data).resets_at, data.seven_day_resets_at);
        }
        data = last_good();
        for ratio in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            data.five_hour = ratio;
            assert!(snapshot(&data).five_hour_ratio.is_none());
        }
    }

    #[test]
    fn successful_but_rolled_over_window_does_not_exhaust() {
        let mut data = last_good();
        data.last_error = None;
        data.five_hour_resets_at =
            Some((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339());
        let snapshot = anthropic_snapshot_from_usage("test".into(), None, &data);
        assert!(snapshot.five_hour_ratio.is_none());
        assert_eq!(snapshot.seven_day_ratio, Some(0.42));
        assert_eq!(snapshot.resets_at, data.seven_day_resets_at);
        assert!(!snapshot.exhausted);
        assert!(snapshot.error.is_none());
    }
}
