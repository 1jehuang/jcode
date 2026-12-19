use super::*;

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
    assert_eq!(session.total_tokens, 107 + 192);
    assert_eq!(session.current_turn.unwrap().total_tokens, 107 + 192);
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
    let state = SESSION_STATE.lock().unwrap().take().unwrap();
    assert_eq!(state.total_tokens, 107 + 1 + 27);
    assert_eq!(state.current_turn.unwrap().total_tokens, state.total_tokens);
    let payloads = TEST_EMITTED_PAYLOADS.lock().unwrap();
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
        assert_eq!(state.total_tokens, 390); // 335 split + 55 inclusive
        let turn = state.current_turn.as_ref().expect("current turn");
        assert_eq!(turn.input_tokens, 150);
        assert_eq!(turn.output_tokens, 30);
        assert_eq!(turn.cache_read_input_tokens, 220);
        assert_eq!(turn.cache_creation_input_tokens, 12);
        assert_eq!(turn.total_tokens, 390);
    }
    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
}

#[test]
fn provider_usage_normalizes_cache_subsets_by_transport_not_model() {
    let usage = ProviderUsage {
        input_tokens: 100,
        output_tokens: 20,
        cache_read_input_tokens: Some(60),
        cache_creation_input_tokens: Some(10),
    };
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
        let normalized = usage.normalized(provider, None);
        assert_eq!(normalized.input_tokens, 30, "{provider}");
        assert_eq!(normalized.output_tokens, 20);
        assert_eq!(normalized.cache_read_input_tokens, Some(60));
        assert_eq!(normalized.cache_creation_input_tokens, Some(10));
        assert_eq!(normalized.total_tokens(), 120, "{provider}");
    }
    for provider in ["anthropic", "claude", "bedrock", "unknown"] {
        assert_eq!(usage.normalized(provider, None), usage, "{provider}");
        assert_eq!(
            usage.normalized(provider, None).total_tokens(),
            190,
            "{provider}"
        );
    }
    let cache_only = ProviderUsage {
        cache_read_input_tokens: Some(100),
        cache_creation_input_tokens: Some(20),
        ..ProviderUsage::default()
    };
    assert_eq!(cache_only.normalized("openai", None).input_tokens, 0);
    assert!(!cache_only.normalized("openai", None).is_zero());
    assert_eq!(cache_only.normalized("openai", None).total_tokens(), 120);
    let missing_details = ProviderUsage {
        input_tokens: 100,
        ..ProviderUsage::default()
    };
    assert_eq!(missing_details.normalized("openai", None), missing_details);
}

#[test]
fn token_totals_saturate_after_normalization() {
    let usage = ProviderUsage {
        input_tokens: u64::MAX,
        output_tokens: 1,
        cache_read_input_tokens: Some(1),
        cache_creation_input_tokens: Some(1),
    };
    for provider in ["openai", "anthropic"] {
        assert_eq!(usage.normalized(provider, None).total_tokens(), u64::MAX);
    }
}
