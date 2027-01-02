use super::*;

#[test]
fn token_usage_totals_counts_cache_reported_inputs_only_when_cache_fields_exist() {
    let mut session = Session::create_with_id(
        "session_token_usage_totals_test".to_string(),
        None,
        Some("Token totals".to_string()),
    );
    session.add_message_ext(
        Role::Assistant,
        vec![ContentBlock::Text {
            text: "first".to_string(),
            cache_control: None,
        }],
        None,
        Some(StoredTokenUsage {
            prompt_tokens: None,
            input_tokens: 100,
            output_tokens: 10,
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            request_elapsed_ms: None,
            partial: false,
            response_only: false,
            unpriced: false,
            metered_cost_nanos: None,
        }),
    );
    session.add_message_ext(
        Role::Assistant,
        vec![ContentBlock::Text {
            text: "second".to_string(),
            cache_control: None,
        }],
        None,
        Some(StoredTokenUsage {
            prompt_tokens: None,
            input_tokens: 200,
            output_tokens: 20,
            cache_read_input_tokens: Some(150),
            cache_creation_input_tokens: Some(25),
            request_elapsed_ms: None,
            partial: false,
            response_only: false,
            unpriced: false,
            metered_cost_nanos: None,
        }),
    );

    let totals = session.token_usage_totals();
    assert_eq!(totals.messages_with_token_usage, 2);
    assert_eq!(totals.input_tokens, 300);
    assert_eq!(totals.output_tokens, 30);
    assert_eq!(totals.cache_reported_input_tokens, 200);
    assert_eq!(totals.cache_read_input_tokens, 150);
    assert_eq!(totals.cache_creation_input_tokens, 25);
}

#[test]
fn cache_prompt_totals_preserve_mixed_provider_accounting_and_legacy_unknown() {
    let mut session = Session::create_with_id("cache_prompt_totals".into(), None, None);
    for usage in [
        // Inclusive OpenAI input: read and write are subsets.
        StoredTokenUsage {
            prompt_tokens: Some(10_000),
            input_tokens: 10_000,
            output_tokens: 100,
            cache_read_input_tokens: Some(6_000),
            cache_creation_input_tokens: Some(2_000),
            request_elapsed_ms: Some(1_234),
            partial: false,
            response_only: false,
            unpriced: false,
            metered_cost_nanos: None,
        },
        // Anthropic uncached input: read and write are disjoint.
        StoredTokenUsage {
            prompt_tokens: Some(10_000),
            input_tokens: 1_000,
            output_tokens: 100,
            cache_read_input_tokens: Some(7_000),
            cache_creation_input_tokens: Some(2_000),
            request_elapsed_ms: Some(1_234),
            partial: false,
            response_only: false,
            unpriced: false,
            metered_cost_nanos: None,
        },
    ] {
        let json = serde_json::to_string(&usage).unwrap();
        let restored: StoredTokenUsage = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.prompt_tokens, Some(10_000));
        assert_eq!(restored.request_elapsed_ms, Some(1_234));
        session.add_message_ext(Role::Assistant, vec![], None, Some(restored));
    }
    let totals = session.token_usage_totals();
    assert_eq!(totals.cache_prompt_tokens, Some(20_000));
    assert_eq!(totals.cache_reported_input_tokens, 11_000);
    assert_eq!(totals.cache_read_input_tokens, 13_000);
    assert_eq!(totals.cache_creation_input_tokens, 4_000);
    let legacy: StoredTokenUsage = serde_json::from_str(r#"{"input_tokens":10000,"output_tokens":100,"cache_read_input_tokens":6000,"cache_creation_input_tokens":2000}"#).unwrap();
    assert_eq!(legacy.prompt_tokens, None);
    assert_eq!(legacy.request_elapsed_ms, None);
    assert!(!legacy.partial);
    assert!(!legacy.response_only);
    assert_eq!(legacy.metered_cost_nanos, None);
    session.add_message_ext(Role::Assistant, vec![], None, Some(legacy));
    assert_eq!(session.token_usage_totals().cache_prompt_tokens, None);
    assert_eq!(session.token_usage_totals().cache_read_input_tokens, 19_000);
}
