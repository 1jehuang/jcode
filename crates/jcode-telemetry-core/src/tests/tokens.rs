use super::*;

fn assert_no_token_aggregate(event: &Value) {
    for key in [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "total_tokens",
    ] {
        assert!(event.get(key).is_none(), "{key} leaked in {event}");
    }
}

#[test]
fn reverse_worker_usage_preserves_identity_without_counting_cache_twice() {
    let _guard = lock_telemetry_test_state();
    *SESSION_STATE.lock().unwrap() = None;
    begin_session_with_mode("worker", "alias", None, false);
    record_turn();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    let counts = ProviderUsage {
        input_tokens: 100,
        output_tokens: 7,
        cache_read_input_tokens: Some(80),
        cache_creation_input_tokens: Some(5),
    };
    for inclusive in [true, false] {
        counts.record_session("worker", Some(inclusive));
        record_response_usage(
            Some("test"),
            "worker",
            "alias",
            Some("opaque"),
            UsageSource::Agent,
            counts,
            Some(inclusive),
        );
    }
    let mut side = jcode_provider_core::SimpleCompletionUsage {
        input_includes_cache: Some(true),
        ..Default::default()
    };
    side.observe(Some(100), Some(7), Some(80), Some(5));
    side.rollback_attempt();
    record_simple_completion_usage(Some("test"), "worker", "alias", UsageSource::Sidecar, side);
    let session = SESSION_STATE.lock().unwrap().take().unwrap();
    assert_eq!(session.input_tokens, 200);
    assert_eq!(session.total_tokens, Some(107 + 192));
    assert_eq!(session.current_turn.unwrap().total_tokens, Some(107 + 192));
    let emitted = TEST_EMITTED_PAYLOADS.lock().unwrap();
    let reports = emitted
        .iter()
        .filter(|p| p["event"] == "usage_report")
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 3);
    for (report, (uncached, total)) in reports.iter().zip([(15, 107), (100, 192), (15, 107)]) {
        assert_eq!(report["provider"], "worker");
        assert_eq!(report["input_tokens"], uncached);
        assert_eq!(report["total_tokens"], total);
        assert_eq!(report["cache_read_input_tokens"], 80);
        assert_eq!(report["cache_creation_input_tokens"], 5);
    }
}

#[test]
fn inline_agent_attempts_update_the_session_without_reemitting_hosted_usage() {
    let _guard = lock_telemetry_test_state();
    *SESSION_STATE.lock().unwrap() = None;
    begin_session_with_mode("claude", "alias", None, false);
    record_turn();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    let mut usage = jcode_provider_core::SimpleCompletionUsage {
        request_provider: Some("openai".into()),
        ..Default::default()
    };
    usage.observe(Some(100), Some(7), Some(80), Some(5));
    usage.rollback_attempt();
    usage.observe(Some(0), Some(1), Some(0), Some(0));
    record_simple_completion_usage(Some("test"), "claude", "alias", UsageSource::Agent, usage);
    let mut mirror = jcode_provider_core::SimpleCompletionUsage::default();
    mirror.observe(Some(20), Some(2), Some(5), None);
    mirror.input_includes_cache = Some(false);
    record_simple_completion_usage(
        Some("test"),
        "serverless",
        "alias",
        UsageSource::Agent,
        mirror,
    );
    let state = SESSION_STATE.lock().unwrap().clone().unwrap();
    assert_eq!(state.input_tokens, 120);
    assert_eq!(state.output_tokens, 10);
    assert_eq!(state.cache_read_input_tokens, 85);
    assert_eq!(state.cache_creation_input_tokens, 5);
    assert_eq!(state.total_tokens, None);
    let turn = state.current_turn.unwrap();
    assert_eq!(turn.input_tokens, 120);
    assert_eq!(turn.total_tokens, None);
    end_session("claude", "alias");
    let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
    for name in ["turn_end", "session_end"] {
        assert_no_token_aggregate(payloads.iter().find(|p| p["event"] == name).unwrap());
    }
    let reports: Vec<_> = payloads
        .iter()
        .filter(|p| p["event"] == "usage_report")
        .collect();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["provider"], "openai");
    assert_eq!(reports[0]["total_tokens"], 107);
    assert_eq!(reports[1]["total_tokens"], 1);
}

#[test]
fn silent_mirror_invalidates_the_session_but_not_the_next_native_turn() {
    let _guard = lock_telemetry_test_state();
    *SESSION_STATE.lock().unwrap() = None;
    begin_session_with_mode("openai", "alias", None, false);
    record_turn();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    let mut usage = jcode_provider_core::SimpleCompletionUsage {
        request_provider: Some("openai".into()),
        ..Default::default()
    };
    usage.observe(Some(15), Some(2), Some(8), None);
    usage.rollback_attempt();
    usage.request_provider = Some("serverless".into());
    record_simple_completion_usage(None, "openai", "alias", UsageSource::Agent, usage);
    record_token_usage(10, 1, None, None);
    record_turn();
    record_token_usage(40, 3, Some(12), Some(1));
    record_crash("openai", "alias", SessionEndReason::Panic);

    let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
    let mut turns = payloads.iter().filter(|p| p["event"] == "turn_end");
    assert_no_token_aggregate(turns.next().unwrap());
    let native = turns.next().unwrap();
    assert_eq!(native["input_tokens"], 40);
    assert_eq!(native["output_tokens"], 3);
    assert_eq!(native["cache_read_input_tokens"], 12);
    assert_eq!(native["cache_creation_input_tokens"], 1);
    assert_eq!(native["total_tokens"], 43);
    let crash = payloads
        .iter()
        .find(|p| p["event"] == "session_crash")
        .unwrap();
    assert_no_token_aggregate(crash);
    let mut reports = payloads.iter().filter(|p| p["event"] == "usage_report");
    assert_eq!(reports.next().unwrap()["total_tokens"], 17);
    assert!(reports.next().is_none());
}

#[test]
fn explicit_mirror_scope_resets_at_session_end_and_does_not_affect_side_calls() {
    let _guard = lock_telemetry_test_state();
    *SESSION_STATE.lock().unwrap() = None;
    for counts in [
        ProviderUsage::default(),
        ProviderUsage::from([Some(20), Some(2), Some(5), None]),
    ] {
        begin_session_with_mode("relay", "alias", None, false);
        record_turn();
        TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
        counts.record_mirrored_session();
        end_session("relay", "alias");
        let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
        for name in ["turn_end", "session_end"] {
            assert_no_token_aggregate(payloads.iter().find(|p| p["event"] == name).unwrap());
        }
        assert!(payloads.iter().all(|p| p["event"] != "usage_report"));
    }

    begin_session_with_mode("openai", "alias", None, false);
    record_turn();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    let partial = jcode_provider_core::SimpleCompletionUsage {
        output_tokens: Some(7),
        ..Default::default()
    };
    for source in [UsageSource::Sidecar, UsageSource::Compaction] {
        record_simple_completion_usage(None, "serverless", "alias", source, partial.clone());
    }
    record_simple_completion_usage(None, "openai", "alias", UsageSource::Agent, partial);
    end_session("openai", "alias");
    let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
    for name in ["turn_end", "session_end"] {
        assert_no_token_aggregate(payloads.iter().find(|p| p["event"] == name).unwrap());
    }
    // V2 is a report of observed buckets. The seven output tokens remain
    // attributable without pretending to cover the input or entire session.
    let report = payloads
        .iter()
        .find(|p| p["event"] == "usage_report")
        .unwrap();
    assert_eq!(report["output_tokens"], 7);
    assert_eq!(report["total_tokens"], 7);
}

#[test]
fn lifecycle_rejects_incomplete_and_invalid_native_counts_without_poisoning_the_next_turn() {
    let _guard = lock_telemetry_test_state();
    *SESSION_STATE.lock().unwrap() = None;
    for (provider, counters, reports) in [
        ("openai", [None; 4], 0),
        ("openai", [Some(10), None, Some(5), None], 1),
        ("openai", [None, None, Some(8), Some(2)], 1),
        ("openai", [Some(0), Some(0), Some(8), Some(2)], 0),
        ("claude", [None, None, None, Some(9)], 1),
        ("openai", [Some(10), Some(1), Some(11), None], 0),
        ("worker", [Some(100), Some(7), Some(80), None], 0),
        ("claude", [Some(u64::MAX), Some(0), Some(1), None], 0),
        ("openai", [Some(u64::MAX), Some(1), None, None], 0),
    ] {
        begin_session_with_mode(provider, "m", None, false);
        record_turn();
        TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
        let mut attempt = jcode_provider_core::SimpleCompletionUsage::default();
        let [input, output, read, write] = counters;
        attempt.observe(input, output, read, write);
        record_simple_completion_usage(None, provider, "m", UsageSource::Agent, attempt);
        record_token_usage_for_provider("openai", 20, 1, None, None);
        record_turn();
        let mut measured_zero = jcode_provider_core::SimpleCompletionUsage::default();
        measured_zero.observe(Some(0), Some(0), Some(0), None);
        record_simple_completion_usage(None, "openai", "m", UsageSource::Agent, measured_zero);
        end_session(provider, "m");
        let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
        let mut turns = payloads.iter().filter(|p| p["event"] == "turn_end");
        assert_no_token_aggregate(turns.next().unwrap());
        assert_eq!(turns.next().unwrap()["total_tokens"], 0);
        assert_no_token_aggregate(
            payloads
                .iter()
                .find(|p| p["event"] == "session_end")
                .unwrap(),
        );
        assert_eq!(
            payloads
                .iter()
                .filter(|p| p["event"] == "usage_report")
                .count(),
            reports
        );
    }
}

#[test]
fn cache_only_reports_distinguish_omitted_input_from_measured_zero() {
    let _guard = lock_telemetry_test_state();
    for (provider, layout, input, output, valid) in [
        ("openai", None, None, None, true),
        ("openai", None, Some(0), None, false),
        ("openai", None, Some(10), None, true),
        ("claude", None, Some(0), Some(0), true),
        ("worker", Some(true), None, Some(1), true),
        ("worker", Some(true), Some(0), Some(1), false),
        ("worker", Some(false), Some(0), Some(1), true),
        ("worker", None, Some(0), Some(1), false),
    ] {
        TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
        let mut usage = jcode_provider_core::SimpleCompletionUsage {
            input_includes_cache: layout,
            ..Default::default()
        };
        usage.observe(input, output, Some(8), Some(2));
        if provider == "worker" {
            record_simple_completion_usage(
                Some("test"),
                provider,
                "alias",
                UsageSource::Sidecar,
                usage,
            );
        } else {
            record_provider_usage_with_model_attribution(
                Some("test"),
                provider,
                "alias",
                None,
                UsageSource::Sidecar,
                usage.counters(),
            );
        }
        let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
        let mut reports = payloads.iter().filter(|p| p["event"] == "usage_report");
        let report = reports.next();
        assert_eq!(report.is_some(), valid, "{provider} {layout:?} {input:?}");
        assert!(reports.next().is_none());
        let Some(report) = report else { continue };
        let output = output.unwrap_or(0);
        assert_eq!(report["input_tokens"], 0);
        assert_eq!(report["output_tokens"], output);
        assert_eq!(report["cache_read_input_tokens"], 8);
        assert_eq!(report["cache_creation_input_tokens"], 2);
        assert_eq!(report["total_tokens"], 10 + output);
    }
}

#[test]
fn aggregate_overflow_does_not_turn_into_a_saturated_measurement() {
    let _guard = lock_telemetry_test_state();
    *SESSION_STATE.lock().unwrap() = None;
    begin_session_with_mode("openai", "m", None, false);
    record_turn();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    record_token_usage(u64::MAX, 0, None, None);
    record_token_usage(1, 0, None, None);
    end_session("openai", "m");
    let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap();
    for name in ["turn_end", "session_end"] {
        assert_no_token_aggregate(payloads.iter().find(|p| p["event"] == name).unwrap());
    }
}

#[test]
fn test_record_token_usage_aggregates_session_and_turn() {
    let _guard = lock_telemetry_test_state();
    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
    begin_session_with_mode("openai", "gpt-5.4", None, false);
    record_turn();
    record_token_usage_for_provider("anthropic", 100, 25, Some(200), Some(10));
    record_token_usage(50, 5, Some(20), Some(2));

    {
        let guard = SESSION_STATE.lock().unwrap();
        let state = guard.as_ref().expect("session telemetry state");
        assert_eq!(state.input_tokens, 150);
        assert_eq!(state.output_tokens, 30);
        assert_eq!(state.cache_read_input_tokens, 220);
        assert_eq!(state.cache_creation_input_tokens, 12);
        assert_eq!(state.total_tokens, Some(390)); // 335 split + 55 inclusive
        let turn = state.current_turn.as_ref().expect("current turn");
        assert_eq!(turn.input_tokens, 150);
        assert_eq!(turn.output_tokens, 30);
        assert_eq!(turn.cache_read_input_tokens, 220);
        assert_eq!(turn.cache_creation_input_tokens, 12);
        assert_eq!(turn.total_tokens, Some(390));
    }
    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
}

#[test]
fn provider_usage_normalizes_cache_subsets_by_transport_not_model() {
    let counters = [Some(100), Some(20), Some(60), Some(10)];
    for provider in [
        "openai",
        "OpenAI",
        "azure-openai",
        "openai-compatible:claude",
        "Codex",
        "openrouter",
        "gemini",
        "antigravity",
        "copilot",
    ] {
        let normalized = ProviderUsage::normalized(counters, provider, None).unwrap();
        assert_eq!(normalized.input_tokens, 30, "{provider}");
        assert_eq!(normalized.output_tokens, 20);
        assert_eq!(normalized.cache_read_input_tokens, Some(60));
        assert_eq!(normalized.cache_creation_input_tokens, Some(10));
        assert_eq!(normalized.total_tokens(), Some(120), "{provider}");
    }
    for provider in ["anthropic", "claude", "bedrock"] {
        let normalized = ProviderUsage::normalized(counters, provider, None).unwrap();
        assert_eq!(normalized, ProviderUsage::from(counters), "{provider}");
        assert_eq!(normalized.total_tokens(), Some(190));
    }
    assert_eq!(ProviderUsage::normalized(counters, "unknown", None), None);
    let zero_input = ProviderUsage {
        cache_read_input_tokens: Some(1),
        ..Default::default()
    };
    assert_eq!(
        ProviderUsage::normalized(zero_input.into(), "openai", None),
        None
    );
    let missing_details = [Some(100), None, None, None];
    assert_eq!(
        ProviderUsage::normalized(missing_details, "openai", None),
        Some(ProviderUsage::from(missing_details))
    );
}

#[test]
fn token_totals_reject_overflow_after_normalization() {
    let counters = [Some(u64::MAX), Some(1), Some(1), Some(1)];
    for provider in ["openai", "anthropic"] {
        assert_eq!(
            ProviderUsage::normalized(counters, provider, None)
                .and_then(ProviderUsage::total_tokens),
            None
        );
    }
}
