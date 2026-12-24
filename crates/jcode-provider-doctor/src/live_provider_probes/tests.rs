use super::*;
use jcode_base::live_tests::LiveVerificationStage;
use jcode_base::provider_catalog::resolve_openai_compatible_profile;
use jcode_provider_metadata::{GEMINI_OPENAI_COMPAT_PROFILE, OPENAI_NATIVE_OPENAI_COMPAT_PROFILE};

#[test]
fn gemini_openai_compat_strips_models_prefix_from_catalog_ids() {
    let resolved = resolve_openai_compatible_profile(GEMINI_OPENAI_COMPAT_PROFILE);
    assert_eq!(
        normalize_openai_compatible_model_id(&resolved, "models/gemini-2.5-flash"),
        "gemini-2.5-flash"
    );
    // Already-bare ids pass through unchanged.
    assert_eq!(
        normalize_openai_compatible_model_id(&resolved, "gemini-2.5-pro"),
        "gemini-2.5-pro"
    );
}

#[test]
fn non_gemini_openai_compat_leaves_model_ids_untouched() {
    let resolved = resolve_openai_compatible_profile(OPENAI_NATIVE_OPENAI_COMPAT_PROFILE);
    // A leading `models/` segment on a non-Gemini host is not stripped.
    assert_eq!(
        normalize_openai_compatible_model_id(&resolved, "models/gpt-5.1"),
        "models/gpt-5.1"
    );
    assert_eq!(
        normalize_openai_compatible_model_id(&resolved, "gpt-5.1"),
        "gpt-5.1"
    );
}

#[test]
fn apply_provider_auth_honors_custom_header_and_skips_empty_key() {
    let resolved = ResolvedOpenAiCompatibleProfile {
        id: "custom".to_string(),
        display_name: "custom".to_string(),
        api_base: "https://provider.invalid/v1".to_string(),
        api_key_env: "CUSTOM_KEY".to_string(),
        env_file: String::new(),
        setup_url: String::new(),
        default_model: None,
        requires_api_key: true,
        auth_header: Some("x-api-key".to_string()),
    };
    let client = reqwest::Client::new();
    let request = apply_provider_auth(
        client.get("https://provider.invalid/v1/models"),
        &resolved,
        "secret",
    )
    .build()
    .expect("request");
    assert_eq!(
        request
            .headers()
            .get("x-api-key")
            .and_then(|v| v.to_str().ok()),
        Some("secret")
    );
    assert!(request.headers().get("authorization").is_none());

    let request = apply_provider_auth(
        client.get("https://provider.invalid/v1/models"),
        &resolved,
        "   ",
    )
    .build()
    .expect("request");
    assert!(request.headers().get("x-api-key").is_none());
    assert!(request.headers().get("authorization").is_none());
}

fn tool_call_with_signature(signature: Option<&str>) -> NativeClaudeToolCall {
    NativeClaudeToolCall {
        id: "call_1".to_string(),
        name: "read".to_string(),
        input_json: "{}".to_string(),
        thought_signature: signature.map(str::to_string),
    }
}

#[test]
fn reasoning_capability_classifies_streamed_when_reasoning_text_present() {
    let outcome = NativeClaudeStreamOutcome {
        reasoning_text_len: 42,
        saw_message_end: true,
        ..Default::default()
    };
    assert_eq!(outcome.reasoning_capability(), "streamed");
}

#[test]
fn reasoning_capability_classifies_opaque_from_thinking_signature() {
    // No reasoning text, but a ThinkingSignatureDelta-style signal: opaque.
    let outcome = NativeClaudeStreamOutcome {
        saw_reasoning_signal: true,
        saw_message_end: true,
        ..Default::default()
    };
    assert_eq!(outcome.reasoning_capability(), "opaque");
}

#[test]
fn reasoning_capability_classifies_opaque_from_tool_thought_signature() {
    // A Gemini-3 tool call carrying a thought_signature is an opaque signal
    // even when no reasoning text streamed.
    let outcome = NativeClaudeStreamOutcome {
        tool_calls: vec![tool_call_with_signature(Some("SIG_ABC"))],
        saw_message_end: true,
        ..Default::default()
    };
    assert_eq!(outcome.reasoning_capability(), "opaque");
}

#[test]
fn reasoning_capability_classifies_none_without_any_signal() {
    // A tool call with no signature is not a reasoning signal.
    let outcome = NativeClaudeStreamOutcome {
        tool_calls: vec![tool_call_with_signature(None)],
        saw_message_end: true,
        ..Default::default()
    };
    assert_eq!(outcome.reasoning_capability(), "none");
}

#[test]
fn reasoning_capability_prefers_streamed_over_opaque() {
    // Streamed reasoning text wins even when an opaque signal is also present.
    let outcome = NativeClaudeStreamOutcome {
        reasoning_text_len: 10,
        saw_reasoning_signal: true,
        tool_calls: vec![tool_call_with_signature(Some("SIG"))],
        saw_message_end: true,
        ..Default::default()
    };
    assert_eq!(outcome.reasoning_capability(), "streamed");
}

#[test]
fn parallel_tool_use_replays_every_signature_in_one_assistant_message() {
    let calls = vec![
        NativeClaudeToolCall {
            id: "a".to_string(),
            name: "read".to_string(),
            input_json: "{\"file_path\":\"/tmp/a\"}".to_string(),
            thought_signature: Some("SIG_A".to_string()),
        },
        NativeClaudeToolCall {
            id: "b".to_string(),
            name: "read".to_string(),
            input_json: "{\"file_path\":\"/tmp/b\"}".to_string(),
            thought_signature: Some("SIG_B".to_string()),
        },
    ];
    let assistant = assistant_parallel_tool_uses(&calls);
    assert!(matches!(assistant.role, Role::Assistant));
    // One assistant message must carry BOTH tool_use blocks, each with its
    // own signature preserved.
    assert_eq!(assistant.content.len(), 2);
    let sigs: Vec<Option<String>> = assistant
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::ToolUse {
                thought_signature, ..
            } => thought_signature.clone(),
            other => panic!("expected ToolUse, got {other:?}"),
        })
        .collect();
    assert_eq!(
        sigs,
        vec![Some("SIG_A".to_string()), Some("SIG_B".to_string())]
    );

    // The results message must answer every call with a matching id.
    let results = parallel_tool_results(&calls);
    assert!(matches!(results.role, Role::User));
    assert_eq!(results.content.len(), 2);
    let ids: Vec<String> = results
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => tool_use_id.clone(),
            other => panic!("expected ToolResult, got {other:?}"),
        })
        .collect();
    assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
}

async fn synthetic_stream(
    probe: &mut Probe<'_>,
    transport: &str,
    events: Vec<StreamEvent>,
) -> anyhow::Result<NativeClaudeStreamOutcome> {
    drain_native_events(
        probe,
        transport,
        Box::pin(futures::stream::iter(events.into_iter().map(Ok))),
        || None,
        std::time::Duration::from_secs(1),
    )
    .await
}

fn native_usage(
    input: Option<u64>,
    output: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
) -> StreamEvent {
    StreamEvent::TokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_read_input_tokens: read,
        cache_creation_input_tokens: write,
    }
}

#[tokio::test]
async fn synthetic_native_stale_snapshots_cannot_rewind_or_reclassify_usage() {
    use StreamEvent::*;
    let mut run = crate::DoctorSpend::default();
    let mut probe = run.probe();
    synthetic_stream(
        &mut probe,
        "bedrock:api-key",
        vec![
            native_usage(Some(20), Some(6), Some(7), Some(4)),
            // Output advanced. The input zero is a placeholder, the cache correction is real.
            native_usage(Some(0), Some(8), Some(3), Some(0)),
            MessageEnd { stop_reason: None },
            InputIncludesCache(true),
            native_usage(Some(19), Some(8), Some(19), Some(1)),
            native_usage(None, Some(5), Some(0), None),
            native_usage(Some(0), Some(0), None, None),
        ],
    )
    .await
    .unwrap();
    let stage = probe.attach(LiveVerificationStage::passed("fixture"));
    let usage = &stage.evidence["usage"];
    assert_eq!(usage["input_tokens"], 20);
    assert_eq!(usage["output_tokens"], 8);
    assert_eq!(usage["cache_read_input_tokens"], 3);
    assert_eq!(usage["cache_creation_input_tokens"], 0);
    assert_eq!(usage["prompt_tokens"], 23);
    assert_eq!(usage["total_tokens"], 31);
    assert_eq!(stage.evidence["spend"], run.to_json());
    assert_eq!(run.complete_token_calls, 1);
}

#[tokio::test]
async fn synthetic_native_explicit_cache_layout_is_scoped_to_each_attempt() {
    use StreamEvent::*;
    for (transport, inclusive, prompt) in [("anthropic", true, 17), ("openai", false, 19)] {
        let mut run = crate::DoctorSpend::default();
        synthetic_stream(
            &mut run.probe(),
            transport,
            vec![
                InputIncludesCache(inclusive),
                native_usage(Some(10), Some(2), Some(4), Some(1)),
                InputIncludesCache(!inclusive),
                native_usage(Some(10), Some(1), None, None),
                RetryRollback { attempt: 1, max: 2 },
                // Without a new declaration this attempt uses the transport's layout.
                native_usage(Some(4), Some(1), Some(2), Some(1)),
                MessageEnd { stop_reason: None },
            ],
        )
        .await
        .unwrap();
        assert_eq!(run.billable_calls, 2);
        assert_eq!(run.complete_token_calls, 2);
        assert_eq!(run.prompt_tokens, prompt, "{transport}");
        assert_eq!(run.total_tokens, prompt + 3);
    }
}

#[tokio::test]
async fn synthetic_native_ambiguous_receipts_preserve_other_attempts_partial_evidence() {
    use StreamEvent::*;
    let mut run = crate::DoctorSpend::default();
    let mut probe = run.probe();
    synthetic_stream(
        &mut probe,
        "openai",
        vec![
            native_usage(Some(4), None, None, Some(0)),
            MeteredCost(Some(7)),
            RetryRollback { attempt: 1, max: 3 },
            MeteredCost(None),
            MeteredCost(Some(9)),
            RetryRollback { attempt: 2, max: 3 },
            MeteredCost(Some(10)),
            MessageEnd { stop_reason: None },
            MeteredCost(Some(10)),
        ],
    )
    .await
    .unwrap();
    let stage = probe.attach(LiveVerificationStage::passed("fixture"));
    let usage = &stage.evidence["usage"];
    assert_eq!(usage["input_tokens"], 4);
    assert!(usage["output_tokens"].is_null());
    assert!(usage["completion_tokens"].is_null());
    assert!(usage["cache_read_input_tokens"].is_null());
    assert_eq!(usage["cache_creation_input_tokens"], 0);
    assert_eq!(stage.evidence["spend"], run.to_json());
    assert_eq!(run.billable_calls, 3);
    assert_eq!(run.complete_token_calls, 0);
    assert_eq!(run.metered_calls, 3);
    assert_eq!(run.unpriced_calls, 2);
    assert_eq!(run.metered_cost_nanos, Some(7));
    assert_eq!(run.reported_cost_calls, 0);
    assert_eq!(run.reported_cost_usd, None);
}

#[tokio::test]
async fn synthetic_native_retries_and_tool_turns_accumulate_without_rebilling() {
    use StreamEvent::*;
    let _sandbox = jcode_base::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut run = crate::DoctorSpend::default();
    let mut probe = run.probe();
    let counts = native_usage(Some(10), None, Some(3), Some(2));
    let final_counts = native_usage(None, Some(4), None, None);
    let outcome = synthetic_stream(
        &mut probe,
        "anthropic",
        vec![
            RetryRollback { attempt: 1, max: 3 }, // setup only, no paid response
            TextDelta("discard".into()),
            counts.clone(),
            MeteredCost(None),
            RetryRollback { attempt: 2, max: 3 },
            TextDelta("answer".into()),
            counts.clone(),
            counts.clone(),
            MessageEnd { stop_reason: None },
            final_counts.clone(),
            MeteredCost(Some(123)),
        ],
    )
    .await
    .unwrap();
    assert_eq!(outcome.text, "answer");
    synthetic_stream(
        &mut probe,
        "bedrock",
        vec![
            counts.clone(),
            final_counts.clone(),
            MeteredCost(Some(5)),
            MessageEnd { stop_reason: None },
        ],
    )
    .await
    .unwrap();
    let stage = probe.attach(LiveVerificationStage::passed("tool_call_parse"));
    assert_eq!(stage.evidence["spend"], run.to_json());
    let usage = &stage.evidence["usage"];
    assert_eq!(usage["input_tokens"], 30);
    assert_eq!(usage["prompt_tokens"], 45);
    assert_eq!(usage["total_tokens"], 53);
    assert_eq!(usage["cache_read_input_tokens"], 9);
    assert_eq!(usage["cache_creation_input_tokens"], 6);
    assert_eq!(run.billable_calls, 3);
    assert_eq!(run.complete_token_calls, 2);
    assert_eq!(run.reported_cost_usd, None);
    assert_eq!(run.metered_cost_nanos, Some(128));
    assert_eq!(run.unpriced_calls, 1);
    assert_eq!(run.metered_calls, 3);
    assert!(
        run.human_summary()
            .contains("local API-key estimate $0.000000128")
    );
    for source in ["claude:api-key", "bedrock"] {
        assert!(jcode_base::provider_activity::spend_snapshot(source).is_none());
    }
    // A subscription served through an inclusive-input transport reports no
    // API-key receipt, even if the model happens to be Claude.
    synthetic_stream(
        &mut run.probe(),
        "antigravity",
        vec![counts, final_counts, MessageEnd { stop_reason: None }],
    )
    .await
    .unwrap();
    assert_eq!(run.total_tokens, 67);
    assert_eq!(run.metered_calls, 3);
    assert_eq!(run.billable_calls, 4);
}

#[tokio::test]
async fn synthetic_native_errors_preserve_cache_only_and_zero_reports() {
    use StreamEvent::*;
    let mut run = crate::DoctorSpend::default();
    let error = Error {
        message: "fixture".to_owned(),
        retry_after_secs: None,
    };
    assert!(
        synthetic_stream(&mut run.probe(), "anthropic", vec![error.clone()])
            .await
            .is_err()
    );
    assert_eq!(run.billable_calls, 0);
    assert!(
        synthetic_stream(
            &mut run.probe(),
            "anthropic",
            vec![native_usage(None, None, Some(12), Some(3)), error]
        )
        .await
        .is_err()
    );
    assert_eq!(run.total_tokens, 15);
    assert_eq!(run.complete_token_calls, 0);
    assert!(run.has_token_data);
    synthetic_stream(
        &mut run.probe(),
        "openai",
        vec![
            native_usage(Some(0), Some(0), None, None),
            MeteredCost(Some(0)),
            MessageEnd { stop_reason: None },
        ],
    )
    .await
    .unwrap();
    assert_eq!(run.billable_calls, 2);
    assert_eq!(run.complete_token_calls, 1);
    assert_eq!(run.metered_cost_nanos, Some(0));
}
