//! Credential identity for quota lookups; renderers only read this in-memory index.
use super::*;
use std::sync::{LazyLock, RwLock as StdRwLock};

#[derive(Default)]
struct Credentials {
    keys: HashMap<String, String>,
    active: Option<String>,
    selected_key: Option<String>,
}
static CREDENTIALS: LazyLock<StdRwLock<Credentials>> = LazyLock::new(Default::default);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn anthropic_usage_generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

pub(crate) fn update_anthropic_usage_credentials<'a>(
    accounts: impl Iterator<Item = (&'a str, &'a str)>,
    active: Option<String>,
) {
    let next = Credentials {
        keys: accounts
            .filter(|(_, token)| !token.trim().is_empty())
            .map(|(label, token)| (label.to_owned(), anthropic_usage_cache_key(token, None)))
            .collect(),
        active,
        selected_key: None,
    };
    {
        let mut current = CREDENTIALS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.keys == next.keys && current.active == next.active {
            return;
        }
        *current = next;
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
    invalidate_active();
}

fn invalidate_active() {
    super::accessors::invalidate_active_anthropic_usage();
    if let Some(cache) = super::PROVIDER_USAGE_CACHE.get()
        && let Ok(mut reports) = cache.lock()
    {
        reports.clear();
    }
}

pub(crate) fn observe_selected_key(key: Option<&str>) {
    {
        let mut current = CREDENTIALS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.selected_key.as_deref() == key {
            return;
        }
        current.selected_key = key.map(str::to_owned);
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
    invalidate_active();
}

pub(super) fn current_key_for_label(label: &str) -> Option<String> {
    let Ok(current) = CREDENTIALS.try_read() else {
        return None;
    };
    current.keys.get(label).cloned()
}

/// The same credential shares one cache across labels, imports and renames.
/// A replacement login cannot inherit quota merely by reusing its label.
pub(super) fn anthropic_usage_cache_key(
    access_token: &str,
    _account_label: Option<&str>,
) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "token:sha256:{}",
        hex::encode(Sha256::digest(access_token.as_bytes()))
    )
}

pub(super) fn key_is_current(key: &str) -> bool {
    let Ok(current) = CREDENTIALS.try_read() else {
        return false;
    };
    current.selected_key.as_deref() == Some(key)
}

/// Only the verified refresh commit may retain quota/backoff for a rotated token.
pub(crate) fn carry_anthropic_usage_across_token_refresh(old_access: &str, new_access: &str) {
    if old_access.trim().is_empty() || old_access == new_access {
        return;
    }
    let from = anthropic_usage_cache_key(old_access, None);
    let to = anthropic_usage_cache_key(new_access, None);
    if let Ok(mut cache) = super::cache::anthropic_usage_cache().lock()
        && let Some(data) = cache.remove(&from)
    {
        if let Some(current) = cache.get_mut(&to) {
            let refresh_after = current
                .refresh_after
                .into_iter()
                .chain(data.refresh_after)
                .max();
            if data.last_success_at > current.last_success_at {
                *current = data;
            }
            current.refresh_after = refresh_after;
        } else {
            cache.insert(to.clone(), data);
        }
    }
    super::disk_cache::rename(&from, &to);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn shared_grant_report(cold: bool) {
        let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let path = sandbox.root().join("anthropic_usage_cache.json");
        for newest_first in [false, true] {
            let now = Instant::now();
            let wall = chrono::Utc::now().timestamp_millis();
            let reset = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
            let older = UsageData {
                five_hour: 0.125,
                seven_day: 0.25,
                fetched_at: Some(now - Duration::from_secs(30)),
                last_success_at: Some(now - Duration::from_secs(120)),
                refresh_after: Some(now + Duration::from_secs(3600)),
                last_error: Some("later failed poll of older report".into()),
                ..Default::default()
            };
            let mut newest = UsageData {
                five_hour: 0.75,
                five_hour_resets_at: Some(reset.clone()),
                seven_day: 0.875,
                seven_day_resets_at: Some(reset.clone()),
                seven_day_opus: Some(0.625),
                model_scoped: vec![ModelScopedUsageWindow {
                    model_name: "fixture-model".into(),
                    utilization: 0.5,
                    resets_at: Some(reset),
                }],
                extra_usage_enabled: true,
                fetched_at: Some(now - Duration::from_secs(60)),
                last_success_at: Some(now - Duration::from_secs(60)),
                refresh_after: Some(now + Duration::from_secs(1800)),
                last_error: None,
            };
            let sources = [("older", older.clone()), ("newest", newest.clone())];
            super::super::cache::anthropic_usage_cache()
                .lock()
                .unwrap()
                .clear();
            for (token, data) in &sources {
                let key = anthropic_usage_cache_key(token, None);
                super::super::disk_cache::store_success(&key, data);
                super::super::cache::store_anthropic_usage(key, data.clone());
            }
            let mut persisted: serde_json::Value = crate::storage::read_json(&path).unwrap();
            for (token, age, delay) in
                [("older", 120_000, 3_600_000), ("newest", 60_000, 1_800_000)]
            {
                let key = anthropic_usage_cache_key(token, None);
                persisted[&key]["last_good"]["fetched_unix_ms"] = (wall - age).into();
                persisted[&key]["retry_not_before_ms"] = (wall + delay).into();
                persisted[&key]["adaptive_interval_secs"] = (delay / 1000).into();
                persisted[&key]["reset_status"] = serde_json::json!({"report":token});
            }
            let expected =
                persisted[anthropic_usage_cache_key("newest", None)]["last_good"].clone();
            crate::storage::write_json_secret(&path, &persisted).unwrap();
            let order = if newest_first {
                ["newest", "older"]
            } else {
                ["older", "newest"]
            };
            for token in order {
                carry_anthropic_usage_across_token_refresh(token, "rotated");
            }
            let key = anthropic_usage_cache_key("rotated", None);
            if cold {
                super::super::cache::anthropic_usage_cache()
                    .lock()
                    .unwrap()
                    .clear();
            }
            let actual = if cold {
                super::super::cache::cached_or_shared_anthropic_usage(&key)
            } else {
                super::super::cache::cached_anthropic_usage(&key)
            }
            .unwrap();
            if cold {
                assert_eq!(actual.five_hour, newest.five_hour);
                assert_eq!(actual.five_hour_resets_at, newest.five_hour_resets_at);
                assert_eq!(actual.seven_day, newest.seven_day);
                assert_eq!(actual.seven_day_resets_at, newest.seven_day_resets_at);
                assert_eq!(actual.seven_day_opus, newest.seven_day_opus);
                assert_eq!(
                    format!("{:?}", actual.model_scoped),
                    format!("{:?}", newest.model_scoped)
                );
                assert_eq!(actual.extra_usage_enabled, newest.extra_usage_enabled);
                assert!(actual.last_error.is_none());
                assert!(actual.refresh_after.unwrap() > newest.refresh_after.unwrap());
            } else {
                newest.refresh_after = older.refresh_after;
                assert_eq!(format!("{actual:?}"), format!("{newest:?}"));
            }
            let persisted: serde_json::Value = crate::storage::read_json(&path).unwrap();
            assert_eq!(persisted.as_object().unwrap().len(), 1);
            assert_eq!(persisted[&key]["last_good"], expected);
            assert_eq!(
                persisted[&key]["reset_status"],
                serde_json::json!({"report":"newest"})
            );
            assert_eq!(persisted[&key]["retry_not_before_ms"], wall + 3_600_000);
            assert_eq!(persisted[&key]["adaptive_interval_secs"], 3600);
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn shared_grant_usage_keeps_freshest_report_in_warm_memory() {
        shared_grant_report(false);
    }

    #[test]
    fn shared_grant_usage_keeps_freshest_report_after_cold_reload() {
        shared_grant_report(true);
    }
}
