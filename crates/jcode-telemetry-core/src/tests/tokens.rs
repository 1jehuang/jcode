use super::*;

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
        let normalized = usage.normalized(provider);
        assert_eq!(normalized.input_tokens, 30, "{provider}");
        assert_eq!(normalized.output_tokens, 20);
        assert_eq!(normalized.cache_read_input_tokens, Some(60));
        assert_eq!(normalized.cache_creation_input_tokens, Some(10));
        assert_eq!(normalized.total_tokens(), 120, "{provider}");
    }
    for provider in ["anthropic", "claude", "bedrock", "unknown"] {
        assert_eq!(usage.normalized(provider), usage, "{provider}");
        assert_eq!(usage.normalized(provider).total_tokens(), 190, "{provider}");
    }
    let cache_only = ProviderUsage {
        cache_read_input_tokens: Some(100),
        cache_creation_input_tokens: Some(20),
        ..ProviderUsage::default()
    };
    assert_eq!(cache_only.normalized("openai").input_tokens, 0);
    assert!(!cache_only.normalized("openai").is_zero());
    assert_eq!(cache_only.normalized("openai").total_tokens(), 120);
    let missing_details = ProviderUsage {
        input_tokens: 100,
        ..ProviderUsage::default()
    };
    assert_eq!(missing_details.normalized("openai"), missing_details);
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
        assert_eq!(usage.normalized(provider).total_tokens(), u64::MAX);
    }
}
