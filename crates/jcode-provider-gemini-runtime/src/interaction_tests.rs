use super::*;
use crate::tests::EnvVarGuard;
use jcode_base::provider_activity::spend_snapshot;
use jcode_provider_core::ServingAuth;

// Exercise the real ledger against a private home and a fresh offline price.
// No provider setup, HTTP requests or credentials are involved.
fn with_ledger(test: impl Future<Output = ()>) {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", home.path());
    let cache = home.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    jcode_base::storage::write_json(
        &cache.join("models_dev_pricing.json"),
        &json!({
            "cached_at_unix_secs": Utc::now().timestamp(),
            "providers": {"google": {"served-version": {
                "input_usd_per_mtok": 2, "output_usd_per_mtok": 10, "cache_read_usd_per_mtok": 0.5
            }}}
        }),
    )
    .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(test);
}

fn response(status: &str) -> InteractionResponse {
    serde_json::from_value(json!({
        "model": " served-version ", "status": status,
        "steps": [{"type": "model_output", "content": [{"type": "text", "text": "answer"}]}],
        "usage": {"total_input_tokens": 12, "total_output_tokens": 4, "total_cached_tokens": 8}
    }))
    .unwrap()
}

async fn capture(response: InteractionResponse) -> Vec<Result<StreamEvent>> {
    let (tx, rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        emit_interaction_response(&tx, "requested-model", response).await;
    });
    let events = ReceiverStream::new(rx).collect().await;
    task.await.unwrap();
    events
}

fn assert_spend(priced: u64, unpriced: u64) {
    let spend = spend_snapshot("gemini").unwrap();
    // 4 fresh input, 8 cached input, and 4 output tokens = 52,000 USD nanos.
    assert!(
        (spend.all_time_usd - priced as f64 * 0.000052).abs() < 1e-12,
        "{spend:?}"
    );
    assert_eq!(spend.all_time_unpriced_requests, unpriced);
}

#[test]
fn accepted_route_precedes_exact_receipt_resolved_model_and_usage() {
    with_ledger(async {
        let events = capture(response("completed")).await;
        assert!(
            matches!(events.as_slice(), [
                Ok(StreamEvent::ConnectionPhase { phase: ConnectionPhase::Streaming }),
                Ok(StreamEvent::ServingRoute { model: requested, auth_method: ServingAuth::ApiKey }),
                Ok(StreamEvent::MeteredCost(Some(52_000))),
                Ok(StreamEvent::ResolvedModel { model }),
                Ok(StreamEvent::TokenUsage {
                    input_tokens: Some(12), output_tokens: Some(4),
                    cache_read_input_tokens: Some(8), cache_creation_input_tokens: None,
                }),
                Ok(StreamEvent::TextDelta(text)),
                Ok(StreamEvent::MessageEnd { stop_reason: Some(status) }),
            ] if requested == "requested-model" && model == "served-version"
                && text == "answer" && status == "completed"),
            "{events:?}"
        );
        assert_spend(1, 0);
    });
}

#[test]
fn tool_only_interaction_without_counts_keeps_one_unknown_receipt() {
    with_ledger(async {
        let mut tool = response("requires_action");
        tool.steps = vec![json!({"type": "function_call", "name": "read", "id": "call"})];
        tool.usage = None;
        let events = capture(tool).await;
        assert!(
            matches!(
                events.as_slice(),
                [
                    Ok(StreamEvent::ConnectionPhase { .. }),
                    Ok(StreamEvent::ServingRoute { .. }),
                    Ok(StreamEvent::MeteredCost(None)),
                    Ok(StreamEvent::ResolvedModel { .. }),
                    Ok(StreamEvent::ToolUseStart { .. }),
                    Ok(StreamEvent::ToolInputDelta(_)),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd { .. }),
                ]
            ),
            "{events:?}"
        );
        assert_spend(0, 1);
    });
}

#[test]
fn failed_cancelled_and_unusable_interactions_keep_evidence_without_acceptance() {
    with_ledger(async {
        let mut rejected = response("failed");
        rejected.usage = None;
        let events = capture(rejected).await;
        assert!(
            matches!(
                events.as_slice(),
                [
                    Ok(StreamEvent::ConnectionPhase { .. }),
                    Ok(StreamEvent::ResolvedModel { .. }),
                    Err(_),
                ]
            ),
            "{events:?}"
        );
        assert!(spend_snapshot("gemini").is_none());

        let mut unusable = response("completed");
        unusable.steps = vec![json!({"type": "thought"})];
        for (attempt, error, count) in [
            (response("failed"), "interaction failed", 1),
            (response("cancelled"), "interaction cancelled", 2),
            (unusable, "no usable output", 3),
        ] {
            let events = capture(attempt).await;
            assert!(
                matches!(events.as_slice(), [
                    Ok(StreamEvent::ConnectionPhase { .. }),
                    Ok(StreamEvent::MeteredCost(Some(52_000))),
                    Ok(StreamEvent::ResolvedModel { model }),
                    Ok(StreamEvent::TokenUsage {
                        input_tokens: Some(12), output_tokens: Some(4),
                        cache_read_input_tokens: Some(8), ..
                    }),
                    Err(err),
                ] if model == "served-version" && err.to_string().contains(error)),
                "{events:?}"
            );
            assert_spend(count, 0);
        }
    });
}

#[test]
fn closed_receiver_still_settles_the_buffered_response_once() {
    with_ledger(async {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        emit_interaction_response(&tx, "requested-model", response("completed")).await;
        assert_spend(1, 0);
    });
}
