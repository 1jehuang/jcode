use super::*;
use crate::usage::MultiAccountProviderKind::{Anthropic, OpenAI};
use crate::usage::{self, OpenAIUsageWindow, ProviderUsage, UsageData};
use std::time::Duration;

const SHORT: &str = "2099-01-02T03:04:05.123Z";
const WEEK: &str = "2099-01-08T03:04:05Z";

fn ms(at: &str) -> u64 {
    chrono::DateTime::parse_from_rfc3339(at)
        .unwrap()
        .timestamp_millis() as u64
}

fn sample(five: f32, seven: f32) -> OpenAIUsageData {
    let window = |ratio, at: &str| OpenAIUsageWindow {
        name: "untrusted-provider-text".into(),
        usage_ratio: ratio,
        resets_at: Some(at.into()),
    };
    OpenAIUsageData {
        five_hour: Some(window(five, SHORT)),
        seven_day: Some(window(seven, WEEK)),
        spark: Some(window(1.0, WEEK)),
        additional_windows: vec![window(1.0, WEEK)],
        hard_limit_reached: true,
        fetched_at: Some(Instant::now()),
        ..Default::default()
    }
}

#[test]
fn only_enforced_ordinary_windows_supply_a_deadline() {
    for (five, seven, reset) in [
        (1.0, 0.2, Some(ms(SHORT))),
        (0.2, 1.0, Some(ms(WEEK))),
        (1.0, 1.0, Some(ms(WEEK))),
        (0.2, 0.2, None),
        (f32::NAN, 1.1, None),
    ] {
        assert_eq!(cache::openai_exhaustion_reset(&sample(five, seven)), reset);
    }
    for reset in [None, Some("invalid"), Some("2020-01-01T00:00:00Z")] {
        let mut data = sample(1.0, 0.2);
        data.five_hour.as_mut().unwrap().resets_at = reset.map(str::to_owned);
        assert!(cache::openai_exhaustion_reset(&data).is_none());
    }
    // A second, non-Spark, scoped pool cannot become the missing ordinary
    // secondary window. A real epoch timestamp must not be rounded via f32.
    let mut json = serde_json::json!({
        "limit_reached": true,
        "rate_limit": {"allowed": false, "primary_window": {"used_percent": 100, "reset_at": 2_000_000_013}},
        "additional_rate_limits": [{"limit_name": "Special", "rate_limit": {
            "primary_window": {"used_percent": 100, "reset_at": 2_000_100_013}
        }}]
    });
    for allowed in [false, true] {
        json["rate_limit"]["allowed"] = allowed.into();
        let parsed = usage::openai_helpers::parse_openai_usage_payload(&json);
        let data = cache::openai_usage_data_from_provider_report(&ProviderUsage {
            hard_limit_reached: parsed.hard_limit_reached,
            limits: parsed.limits,
            ..Default::default()
        });
        assert_eq!(
            cache::openai_exhaustion_reset(&data),
            (!allowed).then_some(2_000_000_013_000)
        );
    }
}

#[test]
fn ordinary_windows_decide_both_recovery_and_snapshot_exhaustion() {
    let mut weekly = OpenAIUsageData {
        five_hour: None,
        hard_limit_reached: false,
        ..sample(1.0, 0.2)
    };
    // Full Spark and supplemental windows don't veto ordinary headroom.
    assert_eq!(probe_quota(&weekly), AccountQuota::Headroom);
    for ratio in [0.99, 1.0, f32::NAN, -0.1] {
        weekly.seven_day.as_mut().unwrap().usage_ratio = ratio;
        assert_eq!(probe_quota(&weekly), AccountQuota::Unknown);
        assert!(!cache::openai_snapshot_from_usage("test".into(), None, &weekly).exhausted);
    }
    weekly.seven_day.as_mut().unwrap().usage_ratio = 1.0;
    weekly.hard_limit_reached = true;
    assert!(cache::openai_snapshot_from_usage("test".into(), None, &weekly).exhausted);
    weekly.seven_day.as_mut().unwrap().resets_at = Some("2020-01-01T00:00:00Z".into());
    assert_eq!(probe_quota(&weekly), AccountQuota::Unknown);
    weekly.seven_day.as_mut().unwrap().resets_at = Some(WEEK.into());
    weekly.last_error = Some("failed".into());
    assert_eq!(probe_quota(&weekly), AccountQuota::Unknown);
    assert!(!cache::openai_snapshot_from_usage("test".into(), None, &weekly).exhausted);
    let scoped = OpenAIUsageData {
        five_hour: None,
        seven_day: None,
        hard_limit_reached: false,
        ..sample(0.1, 0.1)
    };
    assert_eq!(probe_quota(&scoped), AccountQuota::Unknown);
}

fn isolated(test: &str) -> bool {
    // The TUI-only remote mirror, generations and quota caches are global.
    const CHILD: &str = "JCODE_TEST_OPENAI_QUOTA_EVIDENCE";
    if jcode_env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("usage::openai_quota::tests::{test}"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("JCODE_HOME", home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return false;
    }
    true
}

#[test]
fn refreshing_after_a_429_does_not_look_like_redeeming_a_reset() {
    if !isolated("refreshing_after_a_429_does_not_look_like_redeeming_a_reset") {
        return;
    }
    let label = "openai-1";
    let key = format!("label:{label}");
    usage::store_openai_usage(key.clone(), sample(1.0, 0.1));
    assert!(usage::cached_account_usage_snapshot(OpenAI, label).is_some());
    futures::executor::block_on(usage::invalidate_openai_usage_cache(Some(label)));
    assert!(usage::cached_account_usage_snapshot(OpenAI, label).is_none());
    assert!(usage::request_account_exhausted(OpenAI, label));
    assert_eq!(load()[&key].deadline(), Some(ms(SHORT)));
    futures::executor::block_on(usage::invalidate_openai_usage_reset_state(Some(label)));
    assert!(!usage::request_account_exhausted(OpenAI, label));
    assert_eq!(load()[&key].deadline(), None);
    assert_eq!(
        usage::openai_routing_quota(label),
        (AccountQuota::Unknown, None)
    );
    let redeemed = Observation::redeemed();
    cache::invalidate_openai_report("", Some(label), Some(redeemed));
    let expected = (AccountQuota::Headroom, redeemed.recovery_unix_ms());
    assert_eq!(usage::openai_routing_quota(label), expected);
    // The daemon notification must not advance the actual redemption timestamp.
    futures::executor::block_on(usage::apply_openai_usage_reset_notification(Some(label)));
    assert_eq!(load()[&key].observed_unix_us, redeemed.observed_unix_us);
    assert_eq!(usage::openai_routing_quota(label), expected);
    // Explicit invalidation, unlike a notification, must forget the proof.
    futures::executor::block_on(usage::invalidate_openai_usage_reset_state(Some(label)));
    assert_eq!(load()[&key].routing_observation(), None);
    assert_eq!(usage::openai_quota_observation(label), None);
}

#[test]
fn hydration_only_recovers_fresh_positive_evidence() {
    if !isolated("hydration_only_recovers_fresh_positive_evidence") {
        return;
    }
    let label = "weekly";
    let key = "label:weekly";
    let started = Instant::now() - Duration::from_secs(30);
    let mut weekly = OpenAIUsageData {
        five_hour: None,
        hard_limit_reached: false,
        ..sample(1.0, 0.2)
    };
    let rollover = chrono::Utc::now() + chrono::Duration::minutes(1);
    weekly.seven_day.as_mut().unwrap().resets_at = Some(rollover.to_rfc3339());
    let generation = cache::openai_usage_generation();
    assert!(cache::store_openai_probe(
        generation,
        key.into(),
        weekly.clone(),
        started
    ));
    let observation = load()[key];
    assert_eq!(
        observation.headroom_until_unix_ms,
        Some(rollover.timestamp_millis() as u64)
    );
    let observed_ms = observation.observed_unix_us as u64 / 1_000;
    let expected = (AccountQuota::Headroom, Some(observed_ms));
    assert_eq!(usage::openai_routing_quota(label), expected);
    assert!(observed_ms + 29_000 <= chrono::Utc::now().timestamp_millis() as u64);
    *cache::openai_usage_cache().lock().unwrap() = Default::default();

    let now = chrono::Utc::now().timestamp_micros();
    let sample = serde_json::json!({
        "label:weekly": observation,
        "label:legacy": {"observed_unix_us": now, "reset_unix_ms": null},
        "label:stale": {
            "observed_unix_us": now - 2 * CACHE_DURATION.as_micros() as i64,
            "headroom_until_unix_ms": ms(WEEK)
        },
        "label:rolled": {"observed_unix_us": now - 1_000_000, "headroom_until_unix_ms": now / 1_000},
    });
    crate::storage::write_json_secret(&path().unwrap(), &sample).unwrap();
    usage::hydrate_persisted_account_usage();
    assert_eq!(usage::openai_routing_quota(label), expected);
    assert!(usage::cached_account_usage_snapshot(OpenAI, label).is_none());
    for name in ["legacy", "stale", "rolled"] {
        assert_eq!(
            usage::openai_routing_quota(name),
            (AccountQuota::Unknown, None)
        );
    }
    weekly.last_error = Some("failed".into());
    assert!(!cache::store_openai_probe(
        generation,
        key.into(),
        weekly,
        Instant::now()
    ));
    assert_eq!(
        usage::openai_routing_quota(label),
        (AccountQuota::Unknown, None)
    );
    let redeemed = persist(key.into(), Observation::redeemed(), None);
    usage::hydrate_persisted_account_usage();
    assert_eq!(
        usage::openai_routing_quota(label),
        (AccountQuota::Headroom, redeemed.recovery_unix_ms())
    );
    assert!(
        usage::cached_account_usage_status_snapshot(OpenAI, label)
            .unwrap()
            .error
            .is_some()
    );
}

#[test]
fn legacy_poller_cannot_fabricate_renew_or_erase_typed_headroom() {
    if !isolated("legacy_poller_cannot_fabricate_renew_or_erase_typed_headroom") {
        return;
    }
    let key = "label:rolling";
    let path = path().unwrap();
    let now = chrono::Utc::now().timestamp_micros();
    let original = Observation {
        observed_unix_us: now - 45_000_000,
        headroom_until_unix_ms: Some(now as u64 / 1000 + 15_000),
        ..Default::default()
    };
    persist(key.into(), original, None);
    // A pre-observation process reserializes the entire map even if it
    // polled a different login. A later null is also not a new probe.
    let rewrite = |at: i64, denied: Option<u64>| {
        let old = serde_json::json!({
            "label:rolling": {"observed_unix_us":at,"reset_unix_ms":denied},
            "label:other": {"observed_unix_us":now,"reset_unix_ms":null}
        });
        crate::storage::write_json_secret(&path, &old).unwrap();
    };
    for at in [original.observed_unix_us, now] {
        rewrite(at, None);
        *cache::openai_usage_cache().lock().unwrap() = Default::default();
        usage::hydrate_openai_quota();
        assert_eq!(
            usage::openai_quota_observation("rolling"),
            original.routing_observation()
        );
        assert_eq!(usage::openai_quota_observation("other"), None);
    }
    // A request started after the real probe, but before the old poller
    // rewrote its null. The actual denial must win even in a cold reader.
    let denied = Observation {
        observed_unix_us: now - 10_000_000,
        reset_unix_ms: Some(ms(SHORT)),
        last_read_unix_us: Some(0),
        ..Default::default()
    };
    persist(key.into(), denied, None);
    assert_eq!(load()[key].deadline(), Some(ms(SHORT)));
    rewrite(now, None);
    assert!(load()[key].recovery_unix_ms().is_none());
}

#[test]
fn mixed_receipts_require_a_current_unambiguous_row() {
    if !isolated("mixed_receipts_require_a_current_unambiguous_row") {
        return;
    }
    let path = path().unwrap();
    let receipts = path.with_file_name(RECEIPTS_FILE);
    let key = "label:test";
    let now = chrono::Utc::now().timestamp_micros();
    let proof = Observation {
        observed_unix_us: now - 10_000_000,
        headroom_until_unix_ms: Some(now as u64 / 1000 + 60_000),
        ..Default::default()
    };
    let legacy = Observation {
        observed_unix_us: now,
        ..Default::default()
    };
    let write = |file: &Path, entry: Observation| {
        crate::storage::write_json_secret(file, &HashMap::from([(key, entry)])).unwrap();
    };
    let positive = || load().get(key).and_then(|o| o.recovery_unix_ms());
    for bad in [
        Observation {
            observed_unix_us: now + 60_000_000,
            ..proof
        },
        Observation {
            observed_unix_us: now - 301_000_000,
            ..proof
        },
        Observation {
            headroom_until_unix_ms: Some(now as u64 / 1000),
            ..proof
        },
        Observation {
            last_read_unix_us: Some(0),
            ..proof
        },
        Observation {
            reset_unix_ms: Some(ms(WEEK)),
            ..proof
        },
    ] {
        write(&path, legacy);
        write(&receipts, bad);
        assert_eq!(positive(), None);
        write(&receipts, proof);
        write(&path, bad);
        assert_eq!(positive(), None);
    }
    write(&path, legacy);
    std::fs::write(&receipts, b"{").unwrap();
    assert_eq!(positive(), None);
    write(&receipts, proof);
    std::fs::write(&path, b"{").unwrap();
    assert_eq!(positive(), None);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(positive(), None);
    write(&receipts, proof);
    write(
        &path,
        Observation {
            reset_unix_ms: Some(ms(WEEK)),
            ..legacy
        },
    );
    assert_eq!(load()[key].deadline(), Some(ms(WEEK)));
    // A legacy denial we have already seen must retire the receipt, even
    // when an older process subsequently rewrites the wall to null.
    write(&path, legacy);
    assert_eq!(positive(), None);
    assert_eq!(load()[key].deadline(), Some(ms(WEEK)));
    write(&path, Observation::cleared());
    assert_eq!(load()[key].routing_observation(), None);
    write(&path, legacy);
    assert_eq!(load()[key].routing_observation(), None);
}

#[test]
fn concurrent_old_and_new_writers_preserve_distinct_account_receipts() {
    if !isolated("concurrent_old_and_new_writers_preserve_distinct_account_receipts") {
        return;
    }
    let path = path().unwrap();
    let proof = Observation::redeemed();
    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        for key in ["label:a", "label:b"] {
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                persist(key.into(), proof, None);
            });
        }
        barrier.wait();
        for _ in 0..4 {
            let _guard = disk_cache::map_lock(&path).unwrap();
            let mut legacy = read(&path);
            for entry in legacy.values_mut() {
                entry.headroom_until_unix_ms = None;
            }
            legacy.insert(
                "label:legacy".into(),
                Observation {
                    observed_unix_us: chrono::Utc::now().timestamp_micros(),
                    ..Default::default()
                },
            );
            crate::storage::write_json_secret(&path, &legacy).unwrap();
        }
    });
    let entries = load();
    for key in ["label:a", "label:b"] {
        assert_eq!(
            entries[key].routing_observation(),
            proof.routing_observation()
        );
    }
    assert_eq!(entries["label:legacy"].routing_observation(), None);
    let receipts = path.with_file_name(RECEIPTS_FILE);
    assert_eq!(read(&receipts).len(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(receipts).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn equal_time_denials_win_in_either_order() {
    let proof = Observation::redeemed();
    for last_read_unix_us in [Some(0), None] {
        let denial = Observation {
            observed_unix_us: proof.observed_unix_us,
            reset_unix_ms: Some(ms(WEEK)),
            last_read_unix_us,
            ..Default::default()
        };
        assert_eq!(denial.merge(Some(&proof)).deadline(), Some(ms(WEEK)));
        assert_eq!(proof.merge(Some(&denial)).deadline(), Some(ms(WEEK)));
    }
}

#[test]
fn replaced_logins_cannot_inherit_a_warm_or_shared_recovery() {
    if !isolated("replaced_logins_cannot_inherit_a_warm_or_shared_recovery") {
        return;
    }
    use crate::auth::codex;
    let add = |name, token| {
        codex::upsert_account_from_tokens(name, token, "fixture", None, None).unwrap()
    };
    let second = add("second", "fixture-b");
    // The highest numbered label is reused after deletion.
    let first = add("first", "fixture-a");
    let record = |label: &str| {
        usage::store_openai_usage(
            format!("label:{label}"),
            OpenAIUsageData {
                hard_limit_reached: false,
                five_hour: None,
                ..sample(0.0, 0.15)
            },
        );
        usage::openai_quota_observation(label).unwrap()
    };
    let absent = |label: &str| {
        assert_eq!(usage::openai_quota_observation(label), None);
        assert!(
            load()
                .get(&format!("label:{label}"))
                .and_then(|o| o.routing_observation())
                .is_none()
        );
    };
    record(&first);
    let other = record(&second);
    let generation = cache::openai_usage_generation();
    codex::remove_account(&first).unwrap();
    absent(&first);
    assert_eq!(add(&first, "fixture-c"), first);
    assert!(!cache::store_openai_probe(
        generation,
        format!("label:{first}"),
        OpenAIUsageData {
            hard_limit_reached: false,
            ..sample(0.1, 0.2)
        },
        Instant::now()
    ));
    absent(&first);
    record(&first);
    assert_eq!(add(&first, "fixture-d"), first);
    absent(&first);
    assert_eq!(usage::openai_quota_observation(&second), Some(other));
    codex::clear_accounts().unwrap();
    absent(&second);
}

#[test]
fn undated_hard_denial_never_renews_its_polling_deadline() {
    if !isolated("undated_hard_denial_never_renews_its_polling_deadline") {
        return;
    }
    let label = "undated";
    let key = "label:undated";
    let mut hard = OpenAIUsageData {
        hard_limit_reached: true,
        fetched_at: Some(Instant::now() - CACHE_DURATION + Duration::from_secs(30)),
        ..Default::default()
    };
    usage::store_openai_usage(key.into(), hard.clone());
    let deadline = load()[key].deadline().unwrap();
    assert!(deadline <= chrono::Utc::now().timestamp_millis() as u64 + 30_000);
    let expected = (
        AccountQuota::Exhausted {
            reset_unix_ms: Some(deadline),
        },
        None,
    );
    assert_eq!(usage::openai_routing_quota(label), expected);
    *cache::openai_usage_cache().lock().unwrap() = Default::default();
    usage::hydrate_persisted_account_usage();
    assert_eq!(usage::openai_routing_quota(label), expected);
    let dated = sample(1.0, 0.2);
    usage::store_openai_usage(key.into(), dated);
    hard.fetched_at = Some(Instant::now());
    usage::store_openai_usage(key.into(), hard.clone());
    assert_eq!(load()[key].deadline(), Some(ms(SHORT)));
    hard.fetched_at = Some(Instant::now() - CACHE_DURATION - Duration::from_secs(1));
    usage::store_openai_usage("label:expired".into(), hard);
    assert_eq!(
        usage::openai_routing_quota("expired"),
        (AccountQuota::Unknown, None)
    );
}

#[test]
fn confirmed_denials_merge_until_a_newer_probe_or_explicit_reset() {
    if !isolated("confirmed_denials_merge_until_a_newer_probe_or_explicit_reset") {
        return;
    }
    let earlier = Instant::now() - Duration::from_secs(60);
    let later = earlier + Duration::from_secs(30);
    record_openai_quota_denial(" ", ms(WEEK), earlier);
    record_openai_quota_denial("token:secret", ms(WEEK), earlier);
    record_openai_quota_denial("openai-1", 1, earlier);
    record_openai_quota_denial("openai-1", u64::MAX, earlier);
    assert!(!path().unwrap().exists());
    for (label, starts) in [
        ("openai-1", [earlier, later]),
        ("openai-2", [later, earlier]),
    ] {
        let key = format!("label:{label}");
        let before = usage::routing_usage_generation();
        for start in starts {
            let deadline = if start == earlier { WEEK } else { SHORT };
            record_openai_quota_denial(label, ms(deadline), start);
        }
        assert_ne!(before, usage::routing_usage_generation());
        assert_eq!(
            usage::account_exhaustion_reset_unix_ms(OpenAI, label),
            Some(ms(WEEK))
        );
        assert_eq!(load()[&key].deadline(), Some(ms(WEEK)));
        assert!(usage::cached_account_usage_status_snapshot(OpenAI, label).is_none());
        if label == "openai-1" {
            usage::store_openai_usage(
                key.clone(),
                OpenAIUsageData {
                    hard_limit_reached: false,
                    ..sample(0.1, 0.2)
                },
            );
        } else {
            cache::invalidate_openai_usage_after_reset("", Some(label));
        }
        record_openai_quota_denial(label, ms(WEEK), earlier);
        usage::hydrate_persisted_account_usage();
        assert!(!usage::account_known_exhausted(OpenAI, label));
        assert_eq!(load()[&key].deadline(), None);
    }
}

#[test]
fn saved_evidence_survives_errors_but_not_recovery_expiry_or_reset() {
    if !isolated("saved_evidence_survives_errors_but_not_recovery_expiry_or_reset") {
        return;
    }

    let key = "label:openai-1";
    let reset = || usage::account_exhaustion_reset_unix_ms(OpenAI, "openai-1");
    let exhausted = || usage::account_known_exhausted(OpenAI, "openai-1");
    for key in ["token:private-prefix", "label:", "label:default"] {
        usage::store_openai_usage(key.into(), sample(1.0, 1.0));
    }
    let failed = OpenAIUsageData {
        last_error: Some("secret-error-body".into()),
        ..sample(1.0, 1.0)
    };
    usage::store_openai_usage(key.into(), failed.clone());
    assert!(!exhausted());
    assert!(!path().unwrap().exists());

    usage::store_openai_usage(key.into(), sample(1.0, 0.1));
    assert_eq!(reset(), Some(ms(SHORT)));
    usage::store_openai_usage(key.into(), failed);
    assert!(exhausted());
    assert_eq!(reset(), Some(ms(SHORT)));
    let status = usage::cached_account_usage_status_snapshot(OpenAI, "openai-1").unwrap();
    assert_eq!(status.error.as_deref(), Some("secret-error-body"));
    assert!(usage::cached_account_usage_snapshot(OpenAI, "openai-1").is_none());
    let json = std::fs::read_to_string(path().unwrap()).unwrap();
    for secret in [
        "private-prefix",
        "secret-error-body",
        "untrusted-provider-text",
        "credits",
    ] {
        assert!(!json.contains(secret));
    }
    assert_eq!(load().len(), 1);
    assert_eq!(load()[key].deadline(), Some(ms(SHORT)));

    // Neither a delayed healthy probe nor an older disk record may override
    // the more recent denial. An allowed but rounded 100% isn't recovery either.
    let allowed = || OpenAIUsageData {
        hard_limit_reached: false,
        ..sample(0.1, 0.2)
    };
    let generation = cache::openai_usage_generation();
    let old = Instant::now() - Duration::from_secs(60);
    cache::store_openai_probe(generation, key.into(), allowed(), old);
    assert!(exhausted());
    usage::store_openai_usage(
        key.into(),
        OpenAIUsageData {
            hard_limit_reached: false,
            ..sample(0.1, 1.0)
        },
    );
    assert!(exhausted());
    usage::store_openai_usage(key.into(), allowed());
    cache::store_openai_probe(generation, key.into(), sample(1.0, 1.0), old);
    usage::hydrate_persisted_account_usage();
    assert!(!exhausted());
    assert_eq!(reset(), None);
    assert_eq!(load()[key].deadline(), None);

    let expired = Observation {
        reset_unix_ms: Some(1),
        ..Observation::cleared()
    };
    persist(key.into(), expired, Some(generation));
    usage::hydrate_persisted_account_usage();
    assert!(!exhausted());
    let active = Observation {
        reset_unix_ms: Some(ms(WEEK)),
        ..Observation::cleared()
    };
    persist(key.into(), active, Some(generation));
    assert!(!exhausted()); // Accessors do not read the file themselves.
    usage::hydrate_persisted_account_usage();
    assert_eq!(reset(), Some(ms(WEEK)));
    usage::store_openai_usage("label:openai-2".into(), sample(1.0, 0.1));
    let before = usage::routing_usage_generation();
    cache::invalidate_openai_usage_after_reset("secret-access", Some("openai-1"));
    assert_ne!(before, usage::routing_usage_generation());
    cache::store_openai_usage_for_generation(generation, key.into(), sample(1.0, 1.0));
    usage::hydrate_persisted_account_usage();
    assert!(!exhausted());
    assert_eq!(load()[key].deadline(), None);
    assert_eq!(
        usage::account_exhaustion_reset_unix_ms(OpenAI, "openai-2"),
        Some(ms(SHORT))
    );

    // Warm Claude RAM can be older than a more recent disk observation.
    crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
        record_id: None,
        label: "claude-1".into(),
        access: "claude-access".into(),
        refresh: "claude-refresh".into(),
        expires: i64::MAX,
        email: None,
        subscription_type: None,
        scopes: Vec::new(),
    })
    .unwrap();
    let claude = &usage::credential_keys::anthropic_usage_cache_key("claude-access", None);
    cache::store_anthropic_usage(
        claude.clone(),
        UsageData {
            last_success_at: Some(old),
            ..Default::default()
        },
    );
    disk_cache::store_success(
        claude,
        &UsageData {
            five_hour: 1.0,
            five_hour_resets_at: Some(SHORT.into()),
            seven_day: 0.1,
            seven_day_resets_at: Some(WEEK.into()),
            seven_day_opus: Some(1.0),
            ..Default::default()
        },
    );
    let before = usage::routing_usage_generation();
    usage::hydrate_persisted_account_usage();
    assert_eq!(
        usage::account_exhaustion_reset_unix_ms(Anthropic, "claude-1"),
        Some(ms(SHORT))
    );
    let hydrated = usage::routing_usage_generation();
    assert_ne!(hydrated, before);
    usage::hydrate_persisted_account_usage();
    assert_eq!(hydrated, usage::routing_usage_generation());
}
