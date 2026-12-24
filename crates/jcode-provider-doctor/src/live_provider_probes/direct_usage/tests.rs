use super::*;
use crate::DoctorSpend;
use jcode_base::auth::test_sandbox::AuthTestSandbox;

fn profile(id: &str) -> ResolvedOpenAiCompatibleProfile {
    ResolvedOpenAiCompatibleProfile {
        id: id.to_owned(),
        display_name: "Fixture".into(),
        api_base: "https://provider.invalid/v1".into(),
        api_key_env: "FIXTURE_KEY".into(),
        env_file: String::new(),
        setup_url: String::new(),
        default_model: None,
        requires_api_key: true,
        auth_header: None,
    }
}

fn reply(frame: Value) -> Completion {
    let mut c = Completion::default();
    c.observe(&frame);
    c
}

#[test]
fn spend_accumulates_openai_style_usage_and_cost() {
    let mut spend = DoctorSpend::default();
    for frame in [
        json!({"usage":{"prompt_tokens":100,"completion_tokens":40,"total_tokens":140,"cost":0.0012},"cost":0.0012}),
        json!({"usage":{"prompt_tokens":10,"completion_tokens":5}}),
    ] {
        spend.probe().record(&reply(frame).call(), false);
    }
    assert_eq!(spend.billable_calls, 2);
    assert_eq!(spend.prompt_tokens, 110);
    assert_eq!(spend.completion_tokens, 45);
    assert_eq!(spend.total_tokens, 155);
    assert!(spend.has_token_data);
    assert_eq!(spend.reported_cost_usd, Some(0.0012));
    assert_eq!(spend.reported_cost_calls, 1);
    assert!(spend.human_summary().contains("155 tokens"));
    assert!(
        spend
            .human_summary()
            .contains("$0.001200 (partial: 1/2 calls)")
    );
    assert!(spend.to_json()["metered_cost_nanos"].is_null());
}

#[test]
fn spend_handles_missing_usage_and_anthropic_style_keys() {
    let mut spend = DoctorSpend::default();
    let accepted = reply(json!({"choices":[{"message":{"content":"wrong answer"}}]}));
    spend.probe().record(&accepted.call(), false);
    assert_eq!(spend.billable_calls, 1);
    assert!(!spend.has_token_data);
    assert!(
        spend
            .human_summary()
            .contains("token usage not reported by provider")
    );
    let counts = reply(json!({"usage":{"input_tokens":7,"output_tokens":3,"cost":-0.1}}));
    spend.probe().record(&counts.call(), false);
    assert_eq!(spend.prompt_tokens, 7);
    assert_eq!(spend.completion_tokens, 3);
    assert_eq!(spend.total_tokens, 10);
    assert!(spend.has_token_data);
    assert_eq!(spend.reported_cost_usd, None);
    assert_eq!(spend.complete_token_calls, 1);
    assert!(spend.human_summary().contains("partial: 10 tokens"));
    let split = reply(
        json!({"usage":{"input_tokens":7, "cache_read_input_tokens":4,
        "cache_creation_input_tokens":3,"output_tokens":2}}),
    );
    assert_eq!(split.call().counts.input, Some(14));
    let inclusive = reply(
        json!({"usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10,"cache_read_input_tokens":4}}),
    );
    assert_eq!(inclusive.call().counts.input, Some(7));
    let mut stream = Stream::default();
    stream.parse("data: {\"choices\":[{\"delta\":{\"content\":\"draft\"}}]}\ndata: {\"error\":{}}\ndata: [DONE]\n").unwrap();
    assert!(!stream.completion.call().observed());
}

#[test]
fn profile_destination_follows_request_not_global_active_slot() {
    for id in [
        "kimi",
        "muse-subscription",
        "opencode-go",
        "jcode",
        "alibaba-coding-plan",
        "grok-build",
    ] {
        assert_eq!(source_key(&profile(id), "fixture"), None);
    }
    let mut p = profile("zai");
    assert_eq!(
        source_key(&p, "fixture").as_deref(),
        Some("openai-compatible:zai")
    );
    assert_eq!(source_key(&p, "  "), None);
    p.api_base = "https://provider.invalid/coding/v4".into();
    assert_eq!(source_key(&p, "fixture"), None);
    p.api_base = "http://localhost:8080/v1".into();
    assert_eq!(source_key(&p, "fixture"), None);
    assert_eq!(
        source_key(&profile("anthropic-api"), "fixture").as_deref(),
        Some("claude:api-key")
    );
    assert_eq!(
        source_key(&profile("openrouter"), "fixture").as_deref(),
        Some("openrouter")
    );
}

#[tokio::test]
async fn direct_stream_merges_snapshots_and_prices_once_before_validation() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let mut run = DoctorSpend::default();
    let mut stream = Stream::default();
    stream.parse(concat!(
        "data: {\"model\":\"gpt-5.4\",\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":400}}}\n",
        "data: {\"usage\":{\"completion_tokens\":3,\"cache_creation_input_tokens\":50,\"prompt_tokens_details\":{\"cache_write_tokens\":50}}}\n",
        "data: {\"usage\":{\"completion_tokens\":10,\"cost\":0.25}}\n",
        "data: {\"usage\":null,\"cost\":0.25,\"choices\":[{\"finish_reason\":\"stop\"}]}\n",
        "data: [DONE]\n",
        "data: {\"usage\":{\"prompt_tokens\":9999}}\n"
    )).unwrap();
    let mut probe = run.probe();
    stream
        .completion
        .record(
            &mut probe,
            &profile("openai-api"),
            "fixture",
            "unknown-model",
        )
        .await;
    let stage = probe.attach(
        stream
            .completion
            .evidence(LiveVerificationStage::passed("fixture")),
    );
    assert_eq!(stage.evidence["cost"], json!(0.25));
    assert_eq!(
        stage.evidence["usage"]["prompt_tokens_details"]["cached_tokens"],
        json!(400)
    );
    assert_eq!(stage.evidence["spend"], run.to_json());
    assert_eq!(run.billable_calls, 1);
    assert_eq!(run.total_tokens, 1010);
    assert_eq!(run.cache_read_input_tokens, 400);
    assert_eq!(run.cache_creation_input_tokens, 50);
    assert_eq!(run.reported_cost_usd, Some(0.25));
    let cost = run.metered_cost_nanos.unwrap();
    assert!(cost > 0 && cost < 250_000_000);
    let ledger = provider_activity::spend_snapshot("openai:api-key").unwrap();
    assert_eq!(ledger.all_time_unpriced_requests, 0);
    assert_eq!((ledger.all_time_usd * 1e9).round() as u64, cost);
}

#[tokio::test]
async fn rejected_response_is_not_free_or_unpriced_but_missing_accepted_usage_is_unknown() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let mut run = DoctorSpend::default();
    let p = profile("unpriced");
    let key = "openai-compatible:unpriced";
    reply(json!({"error":{"code":"not_accepted"},"cost":8}))
        .record(&mut run.probe(), &p, "fixture", "unknown")
        .await;
    assert_eq!(run.billable_calls, 0);
    assert!(provider_activity::spend_snapshot(key).is_none());
    reply(json!({"choices":[{"message":{"tool_calls":[]}}], "cost":0.01}))
        .record(&mut run.probe(), &p, "fixture", "unknown")
        .await;
    let mut stream = Stream::default();
    assert!(
        stream
            .parse("data: {\"usage\":{\"prompt_tokens\":11}}\ndata: malformed\n")
            .is_err()
    );
    stream
        .completion
        .record(&mut run.probe(), &p, "fixture", "unknown")
        .await;
    assert_eq!(run.billable_calls, 2);
    assert_eq!(run.total_tokens, 11);
    assert_eq!(run.complete_token_calls, 0);
    assert_eq!(run.metered_calls, 2);
    assert_eq!(run.unpriced_calls, 2);
    assert_eq!(run.metered_cost_nanos, None);
    assert_eq!(run.reported_cost_usd, Some(0.01));
    let ledger = provider_activity::spend_snapshot(key).unwrap();
    assert_eq!(ledger.all_time_unpriced_requests, 2);
    assert_eq!(ledger.all_time_usd, 0.0);
}
