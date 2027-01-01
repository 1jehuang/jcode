use super::openai_helpers::{classify_openai_limits, usage_percent_to_ratio};
use super::openai_quota::{self, Observation};
use super::{
    AccountUsageSnapshot, ModelScopedUsageWindow, OpenAIUsageData, ProviderUsage, UsageData,
    UsageLimit,
};
use jcode_provider_core::{AccountQuota, QuotaObservation};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

/// Shared Anthropic usage cache used by the info widget, `/usage`, and
/// multi-account fallback logic so they don't hammer the same endpoint through
/// separate code paths.
static ANTHROPIC_USAGE_CACHE: OnceLock<Mutex<HashMap<String, UsageData>>> = OnceLock::new();

static OPENAI_USAGE_GENERATION: AtomicU64 = AtomicU64::new(0);
static ROUTING_USAGE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Invalidate local account-selection memos after a cache update. This is a
/// change counter only. Time-based expiry still uses the window's deadline.
pub fn routing_usage_generation() -> u64 {
    ROUTING_USAGE_GENERATION.load(Ordering::Relaxed)
}

pub(super) fn routing_usage_changed() {
    ROUTING_USAGE_GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn openai_usage_generation() -> u64 {
    OPENAI_USAGE_GENERATION.load(Ordering::SeqCst)
}

/// A failed probe must reach the header and backoff logic without erasing an
/// enforced quota. Disk observations never substitute for fresh reports.
#[derive(Default)]
pub(super) struct OpenAiUsageCache {
    reports: HashMap<String, OpenAIUsageData>,
    pub(super) observations: HashMap<String, Observation>,
}

impl OpenAiUsageCache {
    pub(super) fn get(&self, key: &str) -> Option<&OpenAIUsageData> {
        self.reports.get(key)
    }

    fn known_exhausted(&self, key: &str) -> bool {
        self.observations
            .get(key)
            .is_some_and(|entry| entry.deadline().is_some())
            || self.get(key).is_some_and(openai_known_exhausted)
    }

    pub(super) fn apply_shared(&mut self, key: String, observation: Observation) {
        let previous = self.observations.get(&key);
        let merged = observation.merge(previous);
        if previous == Some(&merged)
            || (previous.is_none()
                && merged.deadline().is_none()
                && merged.recovery_unix_ms().is_none()
                && !self.known_exhausted(&key))
        {
            return;
        }
        // Supersede stale ratios, not a local failure and its polling backoff.
        if self.get(&key).is_some_and(|report| {
            report.last_error.is_none()
                && (merged.recovery_unix_ms().is_none() || merged.newer_than(report))
        }) {
            self.reports.remove(&key);
        }
        self.observations.insert(key, merged);
        routing_usage_changed();
    }
}

static OPENAI_ACCOUNT_USAGE_CACHE: OnceLock<Mutex<OpenAiUsageCache>> = OnceLock::new();

pub(super) fn anthropic_usage_cache() -> &'static Mutex<HashMap<String, UsageData>> {
    ANTHROPIC_USAGE_CACHE.get_or_init(Default::default)
}

pub(super) fn openai_usage_cache() -> &'static Mutex<OpenAiUsageCache> {
    OPENAI_ACCOUNT_USAGE_CACHE.get_or_init(Default::default)
}

fn try_usage_cache<T>(cache: &OnceLock<Mutex<T>>) -> Option<MutexGuard<'_, T>> {
    // Renderers must not wait for a writer or rely on data left by a panicked one.
    let Ok(guard) = cache.get()?.try_lock() else {
        return None;
    };
    Some(guard)
}

/// Prime account routing from authoritative local probes, not the advisory UI
/// startup snapshot. Call at initialization, never from a renderer or accessor.
pub fn hydrate_persisted_account_usage() {
    let persisted = super::disk_cache::saved_account_last_good();
    if !persisted.is_empty()
        && let Ok(mut cache) = anthropic_usage_cache().lock()
    {
        for (key, usage) in persisted {
            match cache.get_mut(&key) {
                Some(current) if newer_anthropic_usage(&usage, current) => {
                    *current = usage;
                    routing_usage_changed();
                }
                None if anthropic_known_exhausted(&usage) => {
                    cache.insert(key, usage);
                    routing_usage_changed();
                }
                _ => {}
            }
        }
    }
    hydrate_openai_quota();
}

fn newer_anthropic_usage(shared: &UsageData, current: &UsageData) -> bool {
    // Disk records have millisecond precision. Converting the same timestamp
    // back to Instant on each read can move it forward by a fraction of a ms.
    shared.last_success_at.is_some_and(|new| {
        current
            .last_success_at
            .or(current.fetched_at)
            .is_none_or(|old| new.saturating_duration_since(old).as_millis() > 0)
    })
}

pub fn hydrate_openai_quota() {
    let generation = openai_usage_generation();
    let persisted = openai_quota::load();
    let mut recoveries = Vec::new();
    if !persisted.is_empty()
        && let Ok(mut cache) = openai_usage_cache().lock()
        && generation == openai_usage_generation()
    {
        for (key, observation) in persisted {
            if observation.recovery_unix_ms().is_some()
                && let Some(label) = key.strip_prefix("label:")
            {
                recoveries.push(label.to_owned());
            }
            cache.apply_shared(key, observation);
        }
    }
    // Never take the runtime health lock while holding the usage cache.
    // A cached receipt, a failed read or a newer wall is not a recovery.
    for label in recoveries {
        if let Some(started) = openai_recovery_started(&label) {
            crate::provider::models::clear_quota_unavailability_after_probe(
                "openai", &label, started,
            );
        }
    }
}

/// Map the accepted original observation to the monotonic request clock.
/// Truncating to milliseconds conservatively favors equal-time denials.
pub(super) fn openai_recovery_started(label: &str) -> Option<Instant> {
    let at = openai_routing_quota(label).1?;
    let now = Instant::now();
    let wall = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(at))?;
    now.checked_sub(wall.elapsed().ok()?)
}

/// Authoritative local evidence only, never the advisory UI mirror. The second
/// value dates a fresh positive probe or confirmed redemption, not a cache hit.
/// Like other routing reads, this does not wait, read files or trigger probes.
pub fn openai_routing_quota(label: &str) -> (AccountQuota, Option<u64>) {
    match openai_quota_observation(label) {
        Some(sample) => (
            sample.quota(),
            (sample.quota() == AccountQuota::Headroom).then_some(sample.observed()),
        ),
        None => (AccountQuota::Unknown, None),
    }
}

/// Read the verdict and its original ordering timestamp under one cache lock.
pub fn openai_quota_observation(label: &str) -> Option<QuotaObservation> {
    let key = format!("label:{}", label.trim());
    let cache = try_usage_cache(&OPENAI_ACCOUNT_USAGE_CACHE)?;
    let observation = cache.observations.get(&key)?;
    let sample = observation.routing_observation()?;
    if sample.quota() == AccountQuota::Headroom
        && cache.get(&key).is_some_and(|report| {
            !observation.newer_than(report)
                && openai_quota::probe_quota(report) != AccountQuota::Headroom
        })
    {
        return None;
    }
    Some(sample)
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
            let map = try_usage_cache(&ANTHROPIC_USAGE_CACHE)?;
            let data = map.get(&key)?;
            if data.is_stale() {
                return None;
            }
            Some(anthropic_snapshot_from_usage(label.into(), None, data))
        }
        super::MultiAccountProviderKind::OpenAI => {
            let map = try_usage_cache(&OPENAI_ACCOUNT_USAGE_CACHE)?;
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
        super::MultiAccountProviderKind::Anthropic => try_usage_cache(&ANTHROPIC_USAGE_CACHE)
            .is_some_and(|map| map.get(&key).is_some_and(anthropic_known_exhausted)),
        super::MultiAccountProviderKind::OpenAI => try_usage_cache(&OPENAI_ACCOUNT_USAGE_CACHE)
            .is_some_and(|cache| cache.known_exhausted(&key)),
    }
}

/// Deadline from authoritative local usage only. Never infer a deadline from
/// the advisory UI mirror, a different window, or a model-specific limit.
/// This is an in-memory, nonblocking read even if the quota is past polling TTL.
pub fn account_exhaustion_reset_unix_ms(
    kind: super::MultiAccountProviderKind,
    label: &str,
) -> Option<u64> {
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let key = format!("label:{label}");
    match kind {
        super::MultiAccountProviderKind::Anthropic => {
            let cache = try_usage_cache(&ANTHROPIC_USAGE_CACHE)?;
            let data = cache.get(&key)?;
            let snapshot = anthropic_snapshot_from_usage(String::new(), None, data);
            anthropic_exhaustion_reset(&snapshot)
        }
        super::MultiAccountProviderKind::OpenAI => {
            let cache = try_usage_cache(&OPENAI_ACCOUNT_USAGE_CACHE)?;
            cache.observations.get(&key)?.deadline()
        }
    }
}

/// Only on the request path: before refusing a cached account, check
/// whether another process (e.g. Desktop polling) already observed recovery.
/// Never probe the network or hold the cache lock across disk I/O.
pub(crate) fn request_account_exhausted(
    provider: super::MultiAccountProviderKind,
    label: &str,
) -> bool {
    if !account_known_exhausted(provider, label) {
        return false;
    }
    if super::remote_accounts::cached(provider, label).is_some() {
        return true;
    }
    if provider == super::MultiAccountProviderKind::OpenAI {
        hydrate_openai_quota();
        return account_known_exhausted(provider, label);
    }
    let key = format!("label:{}", label.trim());
    if let Some(shared) = super::disk_cache::fresh(&key)
        && shared.last_error.is_none()
        && let Ok(mut cache) = anthropic_usage_cache().lock()
        && let Some(current) = cache.get_mut(&key)
        && newer_anthropic_usage(&shared, current)
    {
        *current = shared;
        routing_usage_changed();
        return anthropic_known_exhausted(current);
    }
    true
}

fn reset_in_future(reset: Option<&str>) -> bool {
    reset.is_some_and(|reset| {
        chrono::DateTime::parse_from_rfc3339(reset).is_ok_and(|at| at > chrono::Utc::now())
    })
}

pub(super) fn exhausted_window_reset(ratio: f32, reset: Option<&str>) -> Option<u64> {
    if !(0.99..=1.0).contains(&ratio) {
        return None;
    }
    // A malformed timestamp cannot establish a routing deadline.
    let Ok(reset) = chrono::DateTime::parse_from_rfc3339(reset?) else {
        return None;
    };
    let at = reset.timestamp_millis();
    (at > chrono::Utc::now().timestamp_millis()).then_some(at as u64)
}

fn anthropic_exhaustion_reset(snapshot: &AccountUsageSnapshot) -> Option<u64> {
    [
        (
            snapshot.five_hour_ratio,
            snapshot.five_hour_resets_at.as_deref(),
        ),
        (
            snapshot.seven_day_ratio,
            snapshot.seven_day_resets_at.as_deref(),
        ),
    ]
    .into_iter()
    .filter_map(|(ratio, reset)| exhausted_window_reset(ratio?, reset))
    .max()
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
    anthropic_exhaustion_reset(&snapshot).is_some() || (!data.is_stale() && snapshot.exhausted)
}

pub(super) fn openai_limit_enforced(data: &OpenAIUsageData) -> bool {
    data.last_error.is_none()
        && data
            .openai_reset_credits
            .as_ref()
            .and_then(|credits| credits.ordinary_usage_allowed)
            .map_or(data.hard_limit_reached, |allowed| !allowed)
}

pub(super) fn openai_exhaustion_reset(data: &OpenAIUsageData) -> Option<u64> {
    if !openai_limit_enforced(data) {
        return None;
    }
    [data.five_hour.as_ref(), data.seven_day.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|window| {
            exhausted_window_reset(window.usage_ratio, window.resets_at.as_deref())
        })
        .max()
}

fn openai_known_exhausted(data: &OpenAIUsageData) -> bool {
    matches!(
        openai_quota::probe_quota(data),
        AccountQuota::Exhausted { .. }
    )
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
    invalidate_openai_report(access_token, account_label, Some(Observation::cleared()));
}

/// A removed or replaced login can leave its label to a different person.
/// Invalidate in-flight probes as well as cached reports and leave a neutral
/// watermark for other processes. This is not a redemption or a cooldown reset.
pub(crate) fn forget_openai_login(label: &str) {
    invalidate_openai_report("", Some(label), Some(Observation::cleared()));
}

/// Forcing a probe is not evidence that a subscription has recovered.
pub(super) fn invalidate_openai_report(
    access_token: &str,
    account_label: Option<&str>,
    reset: Option<Observation>,
) {
    let key = openai_usage_cache_key(access_token, account_label);
    let reset = reset.map(|event| openai_quota::persist(key.clone(), event, None));
    if let Ok(mut cache) = openai_usage_cache().lock() {
        OPENAI_USAGE_GENERATION.fetch_add(1, Ordering::SeqCst);
        if account_label.is_none() && access_token.is_empty() {
            // A daemon cannot receive the TUI's bearer token over the protocol.
            // Legacy/external OAuth caches have token keys, not account labels.
            cache.reports.retain(|key, _| !key.starts_with("token:"));
        } else {
            cache.reports.remove(&key);
            cache
                .reports
                .remove(&openai_usage_cache_key(access_token, None));
            if let Some(event) = reset
                && openai_quota::saved_key(&key)
            {
                let merged = event.merge(cache.observations.get(&key));
                cache.observations.insert(key, merged);
            }
        }
        routing_usage_changed();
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
        let previous_len = map.len();
        match label {
            Some(label) => {
                map.remove(&format!("label:{label}"));
            }
            None => {
                map.retain(|key, _| !key.starts_with("token:") && key != "label:default");
            }
        }
        if previous_len != map.len() {
            routing_usage_changed();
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
            if let Ok(mut cache) = anthropic_usage_cache().lock()
                && cache.remove(cache_key).is_some()
            {
                routing_usage_changed();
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
        routing_usage_changed();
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
pub(crate) fn store_openai_usage(cache_key: String, data: OpenAIUsageData) {
    store_openai_usage_for_generation(openai_usage_generation(), cache_key, data);
}

pub(super) fn store_openai_usage_for_generation(
    generation: u64,
    cache_key: String,
    data: OpenAIUsageData,
) {
    let started = data.fetched_at.unwrap_or_else(Instant::now);
    store_openai_probe(generation, cache_key, data, started);
}

/// True only if this probe supplied the accepted positive recovery.
pub(super) fn store_openai_probe(
    generation: u64,
    cache_key: String,
    data: OpenAIUsageData,
    started: Instant,
) -> bool {
    let mut observation = openai_quota::saved_key(&cache_key)
        .then(|| Observation::from_probe(&data, started))
        .flatten();
    {
        let Ok(mut cache) = openai_usage_cache().lock() else {
            return false;
        };
        // A request begun before a reset must not reinstate the old exhausted quota.
        if generation != openai_usage_generation() {
            return false;
        }
        if let Some(event) = observation {
            let previous = cache.observations.get(&cache_key);
            let merged = event.merge(previous);
            if previous == Some(&merged) && merged != event {
                return false;
            }
            observation = Some(merged);
            cache.observations.insert(cache_key.clone(), merged);
        }
        cache.reports.insert(cache_key.clone(), data);
        routing_usage_changed();
    }
    if let Some(observation) = observation {
        let shared = openai_quota::persist(cache_key.clone(), observation, Some(generation));
        if shared != observation
            && let Ok(mut cache) = openai_usage_cache().lock()
            && generation == openai_usage_generation()
        {
            cache.apply_shared(cache_key, shared);
        }
        return shared == observation && observation.recovery_unix_ms().is_some();
    }
    false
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
    let exhausted = openai_known_exhausted(usage);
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
        let future_reset = reset_in_future(reset);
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
mod stale_account_snapshot_tests;
