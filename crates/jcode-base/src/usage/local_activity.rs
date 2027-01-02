//! Local usage must not inherit the quota endpoint's polling/backoff TTL.
use super::*;
use crate::provider_activity::{self, ProviderActivityStore, ProviderSpend};

const SPEND_LABEL: &str = "Local spend (this machine)";

/// Activity details stay useful when an unrelated quota probe failed.
pub fn is_local_usage_detail(key: &str) -> bool {
    matches!(
        key,
        "Today" | "Lifetime" | "Tracking" | "Last used" | SPEND_LABEL
    )
}

/// None means an unreadable ledger, not a new account with zero spend.
pub(super) struct Snapshot(Option<ProviderActivityStore>);

impl Snapshot {
    pub(super) fn read() -> Self {
        Self(provider_activity::activity_snapshot_or_warn())
    }

    pub(super) fn used_before(&self, key: &str) -> bool {
        self.0
            .as_ref()
            .and_then(|store| store.entries.get(key))
            .is_some_and(|entry| entry.last_used_unix_secs.is_some() || entry.spend.is_some())
    }

    pub(super) fn attach(&self, report: &mut ProviderUsage) {
        // Two different profiles or logins may have identical display names.
        let Some(source_key) = report.oauth_source_key.as_deref() else {
            return;
        };
        let entry = self
            .0
            .as_ref()
            .and_then(|store| store.entries.get(source_key));
        report
            .extra_info
            .retain(|(key, _)| key != SPEND_LABEL && key != "Last used");
        report.last_used_unix_secs = entry.and_then(|entry| entry.last_used_unix_secs);

        let oauth_details = source_key
            .strip_prefix("openai:oauth:")
            .map(provider_activity::openai_oauth_usage_summary)
            .or_else(|| {
                source_key
                    .strip_prefix("claude:oauth:")
                    .map(provider_activity::anthropic_oauth_usage_summary)
            });
        if let Some(details) = oauth_details {
            // A failed summary omits the tracking description. Do not keep an
            // old one when replacing this login's local activity rows.
            report.extra_info.retain(|(key, _)| {
                key != "Tracking" && !details.iter().any(|(local, _)| key == local)
            });
            report.extra_info.extend(details);
        } else if metered(source_key, &report.limits) {
            if let Some(spend) = entry.and_then(|entry| entry.spend.as_ref()) {
                report
                    .extra_info
                    .push((SPEND_LABEL.into(), format_spend(spend)));
            } else if self.0.is_none() {
                report
                    .extra_info
                    .push((SPEND_LABEL.into(), "Unavailable (unreadable ledger)".into()));
            }
        }
        if let Some(used) = report.last_used_unix_secs {
            report.extra_info.push((
                "Last used".into(),
                provider_activity::format_relative_age(used),
            ));
        }
    }

    pub(super) fn refresh(&self, reports: &mut Vec<ProviderUsage>) {
        for report in reports.iter_mut() {
            self.attach(report);
        }
        // A key may have been used for the first time after the last probe.
        // Such cards are projections, never persisted in the quota cache.
        if let Some(store) = &self.0 {
            for (source_key, entry) in &store.entries {
                if source_key.contains(":oauth:")
                    || reports
                        .iter()
                        .any(|report| report.oauth_source_key.as_ref() == Some(source_key))
                    || ((entry.spend.is_none() || !metered(source_key, &[]))
                        && activity_source_has_dedicated_report(source_key))
                {
                    continue;
                }
                let mut report = ProviderUsage {
                    provider_name: provider_activity::display_name_for_source_key(source_key),
                    oauth_source_key: Some(source_key.clone()),
                    ..Default::default()
                };
                if source_key == "jcode" {
                    report.extra_info.push((
                        "Inference balance".into(),
                        "Unavailable: no Jcode account credential configured. Use /login jcode to load your remaining allowance.".into(),
                    ));
                }
                self.attach(&mut report);
                reports.push(report);
            }
        }
        sort_reports_most_recent_first(reports);
    }
}

/// A plan's API-equivalent value is not its metered spend. Z.ai exposes
/// quota windows only for Coding Plan keys, not its pay-as-you-go keys.
fn metered(source_key: &str, limits: &[UsageLimit]) -> bool {
    if source_key
        .strip_prefix("openai-compatible:")
        .is_some_and(provider_activity::subscription_profile)
    {
        return false;
    }
    match source_key {
        "jcode" | "antigravity" | "copilot" => false,
        "openai-compatible:zai" | "cursor" => limits.is_empty(),
        _ => !source_key.contains(":oauth:"),
    }
}

fn window_cost(usd: f64, unpriced: u64) -> String {
    if usd == 0.0 && unpriced > 0 {
        return format!("cost unknown ({unpriced} unpriced)");
    }
    let amount = if usd > 0.0 && usd < 0.01 {
        "<$0.01".into()
    } else {
        format!("${usd:.2}")
    };
    if unpriced == 0 {
        amount
    } else {
        format!("{amount} + unknown cost ({unpriced} unpriced)")
    }
}

fn format_spend(spend: &ProviderSpend) -> String {
    format!(
        "{} today · {} this month · {} all-time (est.)",
        window_cost(spend.day_usd, spend.day_unpriced_requests),
        window_cost(spend.month_usd, spend.month_unpriced_requests),
        window_cost(spend.all_time_usd, spend.all_time_unpriced_requests),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RestoreCache(Option<ProviderUsageCache>);

    impl RestoreCache {
        fn take() -> Self {
            Self(PROVIDER_USAGE_CACHE.lock().unwrap().take())
        }
    }

    impl Drop for RestoreCache {
        fn drop(&mut self) {
            *PROVIDER_USAGE_CACHE.lock().unwrap() = self.0.take();
        }
    }

    #[test]
    fn cached_spend_refreshes_by_key_without_repolling_or_repeating_rows() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let _restore = RestoreCache::take();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let fetched_at = Instant::now() - Duration::from_secs(180);
        let reports = ["claude:api-key", "openai-compatible:other"]
            .into_iter()
            .map(|key| ProviderUsage {
                oauth_source_key: Some(key.into()),
                provider_name: "Shared display name".into(),
                last_used_unix_secs: Some(1),
                error: Some("Usage API error (429)".into()),
                extra_info: vec![
                    ("Key status".into(), "valid".into()),
                    (SPEND_LABEL.into(), "stale".into()),
                    (SPEND_LABEL.into(), "duplicate".into()),
                    ("Last used".into(), "long ago".into()),
                ],
                ..Default::default()
            })
            .collect();
        *PROVIDER_USAGE_CACHE.lock().unwrap() = Some(ProviderUsageCache {
            home: home.path().to_owned(),
            fetched_at,
            reports,
        });
        let other = tempfile::tempdir().unwrap();
        assert!(cached_provider_reports(Some(other.path())).0.is_empty());
        let fetch = || {
            let mut updates = Vec::new();
            let reports = runtime.block_on(fetch_all_provider_usage_progressive(|update| {
                updates.push(update)
            }));
            assert_eq!(updates.len(), 1);
            assert!(updates[0].done && updates[0].from_cache);
            reports
        };
        for report in fetch() {
            assert_eq!(report.extra_info, [("Key status".into(), "valid".into())]);
            assert!(report.last_used_unix_secs.is_none());
        }
        provider_activity::record_spend("claude:api-key", 0.0001);
        provider_activity::record_unpriced_spend("claude:api-key");
        provider_activity::record_unpriced_spend("openai-compatible:other");
        provider_activity::record_spend("openai:api-key", 1.25);
        provider_activity::record_use("openai:oauth:absent-login");
        for _ in 0..2 {
            let reports = fetch();
            assert_eq!(reports.len(), 3);
            for report in reports {
                let local: Vec<_> = report
                    .extra_info
                    .iter()
                    .filter(|(key, _)| is_local_usage_detail(key))
                    .collect();
                assert_eq!(local.len(), 2);
                assert_eq!(local[0].0, SPEND_LABEL);
                assert_eq!(local[1].0, "Last used");
                assert!(report.last_used_unix_secs.is_some());
                let expected = match report_key(&report) {
                    "claude:api-key" => "<$0.01 + unknown cost (1 unpriced)",
                    "openai-compatible:other" => "cost unknown (1 unpriced)",
                    "openai:api-key" => "$1.25",
                    other => panic!("unexpected activity card: {other}"),
                };
                assert_eq!(local[0].1.matches(expected).count(), 3);
                assert!(!local[0].1.contains("$0.00"));
                if report_key(&report) != "openai:api-key" {
                    assert_eq!(report.error.as_deref(), Some("Usage API error (429)"));
                    assert!(
                        report
                            .extra_info
                            .contains(&("Key status".into(), "valid".into()))
                    );
                }
            }
        }
        let path = home.path().join("provider_activity.json");
        std::fs::write(&path, r#"{"entries":{}}"#).unwrap();
        let cleared = fetch();
        assert_eq!(cleared.len(), 2);
        assert!(
            cleared
                .iter()
                .all(|report| report.last_used_unix_secs.is_none() && report.extra_info.len() == 1)
        );
        std::fs::write(&path, "corrupt").unwrap();
        std::fs::write(path.with_extension("bak"), "corrupt").unwrap();
        let unreadable = fetch();
        assert_eq!(unreadable.len(), 2);
        for report in unreadable {
            assert!(report.last_used_unix_secs.is_none());
            assert_eq!(report.error.as_deref(), Some("Usage API error (429)"));
            assert_eq!(
                report.extra_info,
                [
                    ("Key status".into(), "valid".into()),
                    (SPEND_LABEL.into(), "Unavailable (unreadable ledger)".into()),
                ]
            );
        }
        let cache = PROVIDER_USAGE_CACHE.lock().unwrap();
        let cache = cache.as_ref().unwrap();
        assert_eq!(cache.fetched_at, fetched_at);
        assert_eq!(cache.reports.len(), 2);
    }

    #[test]
    fn partial_coverage_formats_each_window_independently() {
        let spend = ProviderSpend {
            month_usd: 0.0001,
            all_time_usd: 12.5,
            all_time_unpriced_requests: 2,
            ..Default::default()
        };
        assert_eq!(
            format_spend(&spend),
            "$0.00 today · <$0.01 this month · $12.50 + unknown cost (2 unpriced) all-time (est.)"
        );
        assert_eq!(window_cost(0.01, 0), "$0.01");
        assert!(!is_local_usage_detail("Balance"));
    }

    #[test]
    fn local_spend_is_not_subscription_quota_or_oauth_usage() {
        for source_key in [
            "openai-compatible:kimi",
            "openai-compatible:muse-subscription",
            "openai-compatible:zai",
            "jcode",
            "copilot",
        ] {
            let mut store = ProviderActivityStore::default();
            let entry = store.entries.entry(source_key.into()).or_default();
            entry.spend = Some(ProviderSpend {
                all_time_usd: 99.0,
                ..Default::default()
            });
            entry.last_used_unix_secs = Some(1);
            let mut report = sourced(ProviderUsage::default(), source_key);
            if source_key == "openai-compatible:zai" {
                report.limits.push(UsageLimit {
                    name: "Weekly".into(),
                    usage_percent: 5.0,
                    resets_at: None,
                });
            }
            Snapshot(Some(store)).attach(&mut report);
            assert_eq!(report.extra_info.len(), 1);
            assert_eq!(report.extra_info[0].0, "Last used");
        }
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let mut api = sourced(ProviderUsage::default(), "claude:api-key");
        api.provider_name = "Anthropic API key".into();
        let mut openai = sourced(ProviderUsage::default(), "openai:api-key");
        openai.provider_name = "OpenAI (ChatGPT)".into();
        let reports = [api, openai];
        // Claude quota is published only from the credential-scoped cache; an
        // API-key card must still never count as a Claude OAuth report.
        assert!(!is_anthropic_oauth_report(&reports[0]));
        assert!(active_openai_usage_report(&reports).is_none());
    }

    #[test]
    fn cached_oauth_reports_refresh_local_totals_without_refetching_quota() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let _restore = RestoreCache::take();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for rate_limited in [false, true] {
            let label = if rate_limited {
                "backoff-account"
            } else {
                "fresh-account"
            };
            let error = rate_limited.then(|| "Usage API error (429)".to_string());
            let reports = vec![
                ProviderUsage {
                    oauth_source_key: Some(format!("claude:oauth:{label}")),
                    provider_name: "Anthropic - account".into(),
                    error: error.clone(),
                    ..Default::default()
                },
                ProviderUsage {
                    oauth_source_key: Some(format!("openai:oauth:{label}")),
                    provider_name: "OpenAI - account".into(),
                    error: error.clone(),
                    ..Default::default()
                },
                ProviderUsage {
                    provider_name: "Anthropic API key".into(),
                    extra_info: vec![("Local spend (this machine)".into(), "$12.00".into())],
                    error: error.clone(),
                    ..Default::default()
                },
            ];
            // A rate-limited report stays cached beyond the normal two-minute
            // TTL. Local totals must still refresh during that longer backoff.
            let fetched_at = Instant::now()
                - if rate_limited {
                    Duration::from_secs(180)
                } else {
                    Duration::ZERO
                };
            *PROVIDER_USAGE_CACHE.lock().unwrap() = Some(ProviderUsageCache {
                home: home.path().to_owned(),
                fetched_at,
                reports,
            });
            let initial = runtime.block_on(fetch_all_provider_usage());
            assert!(
                initial[0]
                    .extra_info
                    .iter()
                    .any(|(key, value)| key == "Today" && value == "No recorded usage")
            );

            crate::provider_activity::record_anthropic_oauth_usage(
                label,
                "claude-sonnet-4-6",
                Some(100),
                Some(20),
                Some(40),
                Some(30),
                None,
                Some(10),
                Some(20),
            );
            crate::provider_activity::record_openai_oauth_usage(
                label,
                "gpt-5.5",
                None,
                Some(100),
                Some(20),
                Some(40),
            );
            crate::provider_activity::record_use(&format!("claude:oauth:{label}"));
            for _ in 0..2 {
                let mut updates = Vec::new();
                let refreshed = runtime.block_on(fetch_all_provider_usage_progressive(|update| {
                    updates.push(update)
                }));
                assert_eq!(updates.len(), 1);
                assert!(updates[0].from_cache && updates[0].done);
                assert_eq!(refreshed.len(), 3);
                for report in &refreshed {
                    assert_eq!(report.error, error);
                    if report.provider_name == "Anthropic API key" {
                        assert_eq!(
                            report.extra_info,
                            vec![("Local spend (this machine)".into(), "$12.00".into())]
                        );
                        continue;
                    }
                    let expected = if report.provider_name.starts_with("Anthropic") {
                        crate::provider_activity::anthropic_oauth_usage_summary(label)
                    } else {
                        crate::provider_activity::openai_oauth_usage_summary(label)
                    };
                    for row in expected {
                        assert_ne!(row.1, "No recorded usage");
                        assert!(report.extra_info.contains(&row));
                        assert_eq!(
                            report
                                .extra_info
                                .iter()
                                .filter(|(key, _)| key == &row.0)
                                .count(),
                            1
                        );
                    }
                }
                assert_eq!(refreshed[0].provider_name, "Anthropic - account");
                assert_eq!(
                    refreshed[0]
                        .extra_info
                        .iter()
                        .filter(|(key, _)| key == "Last used")
                        .count(),
                    1
                );
            }
            // Refresh does not advance quota-cache timestamps or persist a
            // local snapshot into the cache: the next read reloads the ledger.
            assert_eq!(
                PROVIDER_USAGE_CACHE
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .fetched_at,
                fetched_at
            );
        }
    }
}
