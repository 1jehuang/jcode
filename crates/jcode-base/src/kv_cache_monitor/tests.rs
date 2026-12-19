use super::*;

fn route() -> RequestRoute {
    RequestRoute {
        provider: "claude".into(),
        model: "claude-opus".into(),
        upstream_provider: None,
        account: None,
        cache_ttl_secs: Some(300),
        ttl_is_estimate: false,
    }
}

fn sig(messages: &[u64]) -> RequestSignature {
    RequestSignature {
        system_static_hash: 1,
        tools_hash: 2,
        tool_count: 3,
        messages_hash: messages.iter().sum(),
        message_hashes: messages.to_vec(),
        message_count: messages.len(),
    }
}

fn warm(monitor: &mut KvCacheMonitor) {
    monitor.begin_request(route(), sig(&[10, 11]));
    assert_eq!(
        monitor.finish_request(50_000, Some(0)),
        None,
        "no baseline yet"
    );
}

#[test]
fn canonical_input_change_overrides_matching_agent_history_and_does_not_leak() {
    use jcode_message_types::cache::{CacheObservation, WebSocketReset, WireInput, WirePrefix};
    let mut monitor = KvCacheMonitor::new();
    let input = |items: &[u64]| {
        CacheObservation::Input(WireInput {
            system: Some(11),
            tools: Some(22),
            items: items.to_vec(),
        })
    };
    monitor.begin_request(route(), sig(&[1]));
    monitor.observe_wire(input(&[10, 20]));
    assert_eq!(monitor.note_connection("websocket/persistent-fresh"), None);
    assert!(monitor.finish_request(50_000, Some(0)).is_none());

    // A cancelled request must not advance the completed-call baseline.
    monitor.begin_request(route(), sig(&[1, 2]));
    monitor.observe_wire(input(&[10, 30, 40]));
    monitor.begin_request(route(), sig(&[1, 2]));
    monitor.observe_wire(input(&[10, 30, 40]));
    monitor.observe_wire(CacheObservation::WebSocketReset(
        WebSocketReset::PrefixChanged,
    ));
    let evidence = monitor
        .note_connection("websocket/persistent-fresh")
        .unwrap();
    assert_eq!(evidence.prefix, Some(WirePrefix::InputChanged { index: 1 }));
    let miss = monitor.finish_request(51_000, Some(8_100)).unwrap();
    assert_eq!(miss.reason, MissReason::PrefixChanged);
    assert!(!miss.prefix_unchanged);
    assert!(
        miss.message()
            .contains("[wire prefix changed #2] [WS reset → new]")
    );
    assert!(miss.message().contains("8.1K cached / 50K expected tokens"));
    assert!(miss.detail.contains("normalized input"));

    monitor.begin_request(route(), sig(&[1, 2, 3]));
    monitor.observe_wire(input(&[10, 30, 40, 50]));
    monitor.note_connection("websocket/persistent-reuse");
    let miss = monitor.finish_request(52_000, Some(1)).unwrap();
    assert_eq!(miss.reason, MissReason::LowRead);
    assert!(miss.message().contains("[wire prefix matched] [WS reused]"));
    monitor.begin_request(route(), sig(&[1, 2, 3, 4]));
    let miss = monitor.finish_request(53_000, Some(0)).unwrap();
    assert!(miss.message().contains("[agent prefix matched]"));
    assert!(!miss.message().contains("WS"));
}

#[test]
fn cache_evidence_handles_truncation_missing_metadata_and_https_fallback() {
    use jcode_message_types::cache::{CacheObservation, WebSocketReset, WireInput};
    let before = WireInput {
        system: Some(1),
        tools: Some(2),
        items: vec![11, 12],
    };
    let mut previous = RequestWire::default();
    previous.observe(CacheObservation::Input(before.clone()), None);
    for (input, expected) in [
        (
            WireInput {
                system: Some(3),
                ..before.clone()
            },
            Some(MissReason::SystemChanged),
        ),
        (
            WireInput {
                tools: Some(3),
                ..before.clone()
            },
            Some(MissReason::ToolsChanged),
        ),
        (
            WireInput {
                items: vec![11],
                ..before.clone()
            },
            Some(MissReason::PrefixChanged),
        ),
        (
            WireInput {
                tools: None,
                ..before.clone()
            },
            None,
        ),
    ] {
        let mut wire = RequestWire::default();
        wire.observe(CacheObservation::Input(input), Some(&previous));
        assert_eq!(wire.diagnostics.changed(), expected);
        assert!(!wire.diagnostics.tags(true).contains("wire prefix matched"));
        wire.diagnostics.connection("websocket/persistent-reuse");
        wire.observe(
            CacheObservation::WebSocketReset(WebSocketReset::ReuseFailed),
            Some(&previous),
        );
        wire.diagnostics.connection("https/sse");
        assert!(
            wire.diagnostics
                .tags(true)
                .contains("[WS reset (retry) → HTTPS/SSE]")
        );
        wire.diagnostics.connection("unexpected [WS reused]");
        assert!(!wire.diagnostics.tags(true).contains("WS"));
    }
}

#[test]
fn account_failover_is_an_account_switch_with_from_to_detail() {
    let mut monitor = KvCacheMonitor::new();
    let mut fox = route();
    fox.account = Some("fox".into());
    monitor.begin_request(fox, sig(&[10, 11]));
    monitor.finish_request(33_096, Some(33_000));
    let mut otter = route();
    otter.account = Some("otter".into());
    monitor.begin_request(otter, sig(&[10, 11, 12]));
    let miss = monitor.finish_request(40_204, Some(0)).expect("miss");
    assert_eq!(miss.reason, MissReason::AccountSwitch);
    assert!(!miss.reason.harness_caused());
    let message = miss.message();
    assert!(message.contains("[account_switch]"), "{message}");
    assert!(message.contains("fox -> otter"), "{message}");
    assert!(message.contains("~33.1K tokens"), "{message}");
}

#[test]
fn token_counts_are_human_readable() {
    assert_eq!(format_token_count(987), "987");
    assert_eq!(format_token_count(1_000), "1K");
    assert_eq!(format_token_count(4_123), "4.12K");
    assert_eq!(format_token_count(33_096), "33.1K");
    assert_eq!(format_token_count(40_000), "40K");
    assert_eq!(format_token_count(336_400), "336K");
    assert_eq!(format_token_count(1_250_000), "1.25M");
    assert_eq!(format_token_count(2_000_000), "2M");
}

#[test]
fn zero_read_detail_reports_observations_without_claiming_eviction() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    let miss = monitor.finish_request(52_000, Some(0)).expect("miss");
    assert_eq!(miss.reason, MissReason::ZeroRead);
    assert!(
        miss.detail.contains("read 0 of the 50K-token prefix"),
        "{}",
        miss.detail
    );
    assert!(miss.detail.contains("TTL 5m"), "{}", miss.detail);
    assert!(miss.detail.contains("cause unconfirmed"), "{}", miss.detail);
    assert!(
        miss.detail.contains("no detected change"),
        "{}",
        miss.detail
    );
    assert!(!miss.detail.contains("so the provider"), "{}", miss.detail);
}

#[test]
fn healthy_append_is_not_a_miss() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    assert_eq!(monitor.finish_request(52_000, Some(49_800)), None);
}

#[test]
fn prefix_unchanged_tag_requires_complete_matching_fingerprints() {
    for change in [
        "none",
        "system",
        "tools",
        "tool_count",
        "message",
        "missing",
        "partial",
        "missing_system",
        "missing_tools",
    ] {
        let mut monitor = KvCacheMonitor::new();
        let mut previous = sig(&[10, 11]);
        let mut current = sig(&[10, 11, 12]);
        match change {
            "system" => current.system_static_hash += 1,
            "tools" => current.tools_hash += 1,
            "tool_count" => current.tool_count += 1,
            "message" => current.message_hashes[0] += 1,
            "missing" => {
                previous.message_hashes.clear();
                current = previous.clone();
            }
            "partial" => {
                previous.message_hashes.pop();
                current.message_hashes.pop();
            }
            "missing_system" => {
                previous.system_static_hash = 0;
                current.system_static_hash = 0;
            }
            "missing_tools" => {
                previous.tools_hash = 0;
                current.tools_hash = 0;
            }
            _ => {}
        }
        monitor.begin_request(route(), previous);
        assert!(monitor.finish_request(50_000, Some(0)).is_none());
        monitor.begin_request(route(), current);
        let miss = monitor.finish_request(52_000, Some(0)).expect("miss");
        assert_eq!(miss.prefix_unchanged, change == "none", "{change}");
        assert_eq!(
            miss.message().contains("[agent prefix matched]"),
            change == "none",
            "{change}"
        );
    }
    assert!(!RequestSignature::default().checked_prefix_unchanged(&RequestSignature::default()));
}

#[test]
fn small_real_loss_on_large_warm_prefix_is_not_hidden_by_percent() {
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request(route(), sig(&[10]));
    assert_eq!(monitor.finish_request(617_004, Some(615_629)), None);
    monitor.begin_request(route(), sig(&[10, 11]));
    let miss = monitor
        .finish_request(620_252, Some(615_222))
        .expect("real 1782-token loss");
    assert_eq!(miss.reason, MissReason::LowRead);
    assert_eq!(miss.missed_tokens, 1_782);
}

fn openai_route() -> RequestRoute {
    RequestRoute {
        provider: "openai-api".into(),
        model: "gpt-5.4".into(),
        upstream_provider: None,
        account: None,
        cache_ttl_secs: Some(1800),
        ttl_is_estimate: true,
    }
}

#[test]
fn observed_openai_partial_reads_do_not_prove_eviction_and_recover() {
    for (baseline, input, read, next_input, next_read) in [
        (19_970, 20_372, 4_352, 27_278, 20_352),
        (30_379, 30_743, 20_096, 32_143, 30_336),
    ] {
        let mut monitor = KvCacheMonitor::new();
        monitor.begin_request(openai_route(), sig(&[10]));
        assert!(monitor.finish_request(baseline, Some(0)).is_none());
        monitor.begin_request(openai_route(), sig(&[10, 11]));
        let miss = monitor
            .finish_request(input, Some(read))
            .expect("partial read");
        assert_eq!(miss.reason, MissReason::LowRead);
        assert_eq!(miss.missed_tokens, baseline - read);
        assert!(miss.detail.contains("cause unconfirmed"), "{}", miss.detail);
        assert!(!miss.detail.contains("so the provider"), "{}", miss.detail);
        monitor.begin_request(openai_route(), sig(&[10, 11, 12]));
        assert!(
            monitor
                .finish_request(next_input, Some(next_read))
                .is_none()
        );
    }
}

#[test]
fn openai_tail_block_rounding_is_not_a_miss() {
    // Observed: byte-identical append, 1024-token-block cache read shortfall.
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request(openai_route(), sig(&[10]));
    assert_eq!(monitor.finish_request(74_368, Some(73_344)), None);
    monitor.begin_request(openai_route(), sig(&[10, 11]));
    assert_eq!(monitor.finish_request(75_267, Some(73_344)), None);
    monitor.begin_request(openai_route(), sig(&[10, 11, 12]));
    assert_eq!(monitor.finish_request(76_900, Some(73_344)), None);
}

#[test]
fn openai_real_loss_is_still_reported() {
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request(openai_route(), sig(&[10]));
    monitor.finish_request(127_199, Some(127_000));
    monitor.begin_request(openai_route(), sig(&[10, 11]));
    let miss = monitor
        .finish_request(128_870, Some(110_208))
        .expect("16991-token loss");
    assert_eq!(miss.reason, MissReason::LowRead);
}

fn gemini_route() -> RequestRoute {
    RequestRoute {
        provider: "Antigravity".into(),
        model: "gemini-4-neon-low".into(),
        upstream_provider: None,
        account: None,
        cache_ttl_secs: None,
        ttl_is_estimate: true,
    }
}

/// Replay (reusable, read) pairs; returns the indices that were flagged.
fn replay(monitor: &mut KvCacheMonitor, calls: &[(u64, u64)]) -> Vec<usize> {
    let mut flagged = Vec::new();
    let mut hashes = vec![10u64];
    for (i, &(reusable, read)) in calls.iter().enumerate() {
        hashes.push(100 + i as u64);
        monitor.begin_request(gemini_route(), sig(&hashes));
        if monitor.finish_request(reusable, Some(read)).is_some() {
            flagged.push(i);
        }
    }
    flagged
}

/// Real Antigravity session (2026-11-21): unchanged prefix, reads grow
/// every call, tail gap 826-2057 tokens. None of these is a loss.
const ANTIGRAVITY_SESSION: &[(u64, u64)] = &[
    (21_135, 0),
    (21_193, 19_078),
    (32_053, 21_194),
    (32_945, 30_004),
    (34_593, 32_119),
    (35_921, 33_114),
    (36_353, 33_872),
    (37_941, 34_304),
    (39_438, 36_827),
    (41_113, 38_405),
    (41_439, 39_064),
];

#[test]
fn implicit_cache_tail_gap_is_not_a_miss() {
    let mut monitor = KvCacheMonitor::new();
    assert_eq!(
        replay(&mut monitor, ANTIGRAVITY_SESSION),
        Vec::<usize>::new()
    );
}

#[test]
fn implicit_cache_regression_is_a_miss() {
    let mut monitor = KvCacheMonitor::new();
    let mut calls = ANTIGRAVITY_SESSION.to_vec();
    // Read falls back to ~the system/tools prefix: a real loss.
    calls.push((41_800, 12_000));
    assert_eq!(replay(&mut monitor, &calls), vec![calls.len() - 1]);
}

#[test]
fn implicit_cache_stall_is_caught_as_outlier_gap() {
    let mut monitor = KvCacheMonitor::new();
    let mut calls = ANTIGRAVITY_SESSION.to_vec();
    // Reads stop growing while the conversation grows. The first stalled
    // call is within the learned tail gap; once the gap balloons past
    // anything this session normally shows, it is flagged.
    calls.push((48_000, 39_064));
    calls.push((55_000, 39_064));
    assert_eq!(replay(&mut monitor, &calls), vec![calls.len() - 1]);
}

#[test]
fn explicit_cache_keeps_strict_boundary_check() {
    let model = TailGapModel::default();
    assert!(model.is_miss("claude", 40_000, 38_900));
    assert!(!model.is_miss("claude", 40_000, 39_100));
}

#[test]
fn noise_floor_is_provider_specific() {
    assert_eq!(
        min_missed_tokens_for_provider("openai"),
        OPENAI_MIN_MISSED_TOKENS
    );
    assert_eq!(
        min_missed_tokens_for_provider("OpenAI"),
        OPENAI_MIN_MISSED_TOKENS
    );
    assert_eq!(
        min_missed_tokens_for_provider("openai-oauth"),
        OPENAI_MIN_MISSED_TOKENS
    );
    assert_eq!(min_missed_tokens_for_provider("claude"), MIN_MISSED_TOKENS);
    assert_eq!(
        min_missed_tokens_for_provider("Antigravity"),
        GEMINI_MIN_MISSED_TOKENS
    );
    assert_eq!(
        min_missed_tokens_for_provider("gemini"),
        GEMINI_MIN_MISSED_TOKENS
    );
}

#[test]
fn previous_cache_creation_is_reusable_but_uncached_tail_is_not() {
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request(route(), sig(&[10]));
    assert_eq!(monitor.finish_request(615_629 + 1_375, Some(615_629)), None);
    monitor.begin_request(route(), sig(&[10, 11]));
    assert_eq!(monitor.finish_request(617_004 + 3_248, Some(617_004)), None);
}

#[test]
fn modified_prefix_is_a_harness_miss() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[10, 99, 12]));
    let miss = monitor.finish_request(52_000, Some(4_000)).expect("miss");
    assert_eq!(miss.reason, MissReason::PrefixChanged);
    assert!(miss.reason.harness_caused());
    assert_eq!(miss.missed_tokens, 46_000);
    assert!(miss.message().contains("~46K tokens resent"));
}

#[test]
fn tools_change_is_classified_even_when_read_looks_ok() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    let mut changed = sig(&[10, 11, 12]);
    changed.tools_hash = 7;
    monitor.begin_request(route(), changed);
    let miss = monitor.finish_request(52_000, Some(47_000)).expect("miss");
    assert_eq!(miss.reason, MissReason::ToolsChanged);
}

#[test]
fn model_switch_is_not_harness_caused() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    let mut switched = route();
    switched.model = "claude-sonnet".into();
    monitor.begin_request(switched, sig(&[10, 11, 12]));
    let miss = monitor.finish_request(52_000, Some(0)).expect("miss");
    assert_eq!(miss.reason, MissReason::ModelSwitch);
    assert!(!miss.reason.harness_caused());
}

#[test]
fn missing_cache_telemetry_never_reports() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[99]));
    assert_eq!(monitor.finish_request(52_000, None), None);
}

#[test]
fn completed_request_without_reusable_tokens_retires_the_previous_prefix() {
    for read in [None, Some(0)] {
        let mut monitor = KvCacheMonitor::new();
        warm(&mut monitor);
        monitor.begin_request(route(), sig(&[10, 11, 12]));
        assert_eq!(monitor.finish_request(0, read).is_some(), read.is_some());
        monitor.begin_request(route(), sig(&[10, 11, 12, 13]));
        assert_eq!(monitor.finish_request(52_000, Some(0)), None);
    }
}

#[test]
fn native_compaction_zero_read_is_an_expected_refresh() {
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request(route(), sig(&[10, 11]));
    monitor.finish_request(216_517, Some(216_064));
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    monitor.note_provider_compaction();
    let miss = monitor.finish_request(204_393, Some(0)).expect("refresh");
    assert_eq!(miss.reason, MissReason::Compaction);
    assert_eq!(miss.expected_tokens, 216_517);
    assert_eq!(miss.read_tokens, 0);
    assert_eq!(
        miss.documented_cause.as_deref(),
        Some("provider_auto_compaction")
    );
    assert!(!miss.reason.harness_caused());
    assert!(
        miss.message()
            .starts_with("KV cache refresh [provider_auto_compaction]")
    );
    assert!(!miss.message().contains("likely a harness bug"));
    assert!(miss.message().contains("rebuilding cache is expected"));
    assert!(
        miss.message()
            .contains("previous reusable prefix ~217K tokens")
    );
    assert!(!miss.message().contains("tokens resent"));

    // Evidence belongs to this response only. A subsequent unexplained
    // zero read must still be reported, even after a compacted response.
    monitor.begin_request(route(), sig(&[10, 11, 12, 13]));
    let miss = monitor.finish_request(205_000, Some(0)).expect("real miss");
    assert_eq!(miss.reason, MissReason::ZeroRead);
    assert_eq!(miss.documented_cause, None);
}

#[test]
fn compaction_does_not_hide_independent_changes() {
    for expected in [
        MissReason::ModelSwitch,
        MissReason::SystemChanged,
        MissReason::ToolsChanged,
    ] {
        let mut monitor = KvCacheMonitor::new();
        warm(&mut monitor);
        let mut next_route = route();
        let mut next_sig = sig(&[99]);
        match expected {
            MissReason::ModelSwitch => next_route.model = "other".into(),
            MissReason::SystemChanged => next_sig.system_static_hash += 1,
            MissReason::ToolsChanged => next_sig.tools_hash += 1,
            _ => unreachable!(),
        }
        monitor.begin_request(next_route, next_sig);
        monitor.note_provider_compaction();
        let miss = monitor.finish_request(20_000, Some(0)).expect("miss");
        assert_eq!(miss.reason, expected);
    }
}

#[test]
fn compaction_evidence_does_not_survive_retry_or_reset() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    monitor.note_provider_compaction();
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    assert_eq!(
        monitor.finish_request(52_000, Some(0)).unwrap().reason,
        MissReason::ZeroRead
    );
    monitor.note_provider_compaction(); // No pending request: no effect.
    monitor.reset();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    assert_eq!(
        monitor.finish_request(52_000, Some(0)).unwrap().reason,
        MissReason::ZeroRead
    );
}

#[test]
fn compaction_without_reported_loss_is_not_a_miss() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.begin_request(route(), sig(&[10, 11, 12]));
    monitor.note_provider_compaction();
    assert_eq!(monitor.finish_request(52_000, Some(50_000)), None);
    monitor.begin_request(route(), sig(&[99]));
    monitor.note_provider_compaction();
    assert_eq!(monitor.finish_request(20_000, None), None);
}

#[test]
fn reset_drops_baseline() {
    let mut monitor = KvCacheMonitor::new();
    warm(&mut monitor);
    monitor.reset();
    monitor.begin_request(route(), sig(&[99]));
    assert_eq!(monitor.finish_request(52_000, Some(0)), None);
}

#[test]
fn utc_midnight_straddle_is_a_provider_daily_rollover() {
    // Real incident: 621K-token prefix, 31K read after crossing 00:00 UTC.
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request_on_day(route(), sig(&[10, 11]), 20_744);
    monitor.finish_request(621_788, Some(620_865));
    monitor.begin_request_on_day(route(), sig(&[10, 11, 12]), 20_745);
    let miss = monitor.finish_request(622_773, Some(31_075)).expect("miss");
    assert_eq!(miss.reason, MissReason::DailyRollover);
    assert!(!miss.reason.harness_caused());
    assert_eq!(
        miss.documented_cause.as_deref(),
        Some("provider_daily_rollover")
    );
    assert!(
        miss.message()
            .starts_with("KV cache refresh [provider_daily_rollover]")
    );
}

#[test]
fn harness_changes_still_win_over_daily_rollover() {
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request_on_day(route(), sig(&[10, 11]), 1);
    monitor.finish_request(50_000, Some(50_000));
    monitor.begin_request_on_day(route(), sig(&[10, 99, 12]), 2);
    let miss = monitor.finish_request(52_000, Some(2_000)).expect("miss");
    assert_eq!(miss.reason, MissReason::PrefixChanged);
}

#[test]
fn same_utc_day_low_read_is_not_attributed_to_rollover() {
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request_on_day(route(), sig(&[10, 11]), 5);
    monitor.finish_request(50_000, Some(50_000));
    monitor.begin_request_on_day(route(), sig(&[10, 11, 12]), 5);
    let miss = monitor.finish_request(52_000, Some(2_000)).expect("miss");
    assert_eq!(miss.reason, MissReason::LowRead);
}

#[test]
fn non_anthropic_day_change_is_not_attributed_to_rollover() {
    let mut openai = route();
    openai.provider = "openrouter".into();
    let mut monitor = KvCacheMonitor::new();
    monitor.begin_request_on_day(openai.clone(), sig(&[10, 11]), 5);
    monitor.finish_request(50_000, Some(50_000));
    monitor.begin_request_on_day(openai, sig(&[10, 11, 12]), 6);
    let miss = monitor.finish_request(52_000, Some(2_000)).expect("miss");
    assert_eq!(miss.reason, MissReason::LowRead);
}

#[test]
fn utc_day_boundaries() {
    use std::time::{Duration, UNIX_EPOCH};
    assert_eq!(utc_day_of(UNIX_EPOCH + Duration::from_secs(86_399)), 0);
    assert_eq!(utc_day_of(UNIX_EPOCH + Duration::from_secs(86_400)), 1);
    assert_eq!(utc_day_of(UNIX_EPOCH - Duration::from_secs(1)), -1);
}
