//! Exercise the HTTP response boundary without network access or real ledgers.
use super::*;
use crate::auth::test_sandbox::AuthTestSandbox;
use crate::provider_activity::spend_snapshot;
use serde_json::{Value, json};

pub(super) fn isolated_home() -> AuthTestSandbox {
    let home = AuthTestSandbox::new().unwrap();
    std::fs::write(home.root().join("no_telemetry"), b"1").unwrap();
    home
}

fn response(status: StatusCode, body: impl ToString) -> reqwest::Response {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(body.to_string())
        .unwrap()
        .into()
}

fn lifetime(home: &AuthTestSandbox, provider: &str) -> Value {
    let path = home.root().join(format!("{provider}_oauth_usage.json"));
    let store: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    store["accounts"]["captured"]["lifetime"].clone()
}

async fn openai(body: impl ToString, streaming: bool) -> Result<String> {
    let destination = if streaming {
        UsageDestination::ChatGpt("captured".into())
    } else {
        UsageDestination::ApiKey("openai:api-key".into())
    };
    parse_openai_response(
        response(StatusCode::OK, body),
        "alias",
        Some(destination),
        streaming,
    )
    .await
    .map_err(OpenAiSidecarError::into_anyhow)
}

#[test]
fn missing_or_invalid_counters_do_not_create_a_token_report() {
    for usage in [
        Value::Null,
        json!("invalid"),
        json!({}),
        json!({"cache_creation": {}, "speed":"standard", "total_tokens":50}),
        json!({
            "input_tokens": -1, "output_tokens": "2", "cache_read_input_tokens": 2.5,
            "cache_creation_input_tokens": false, "cache_creation": {"ephemeral_1h_input_tokens": -4},
            "input_tokens_details": {"cached_tokens": -3, "cache_write_tokens": "0"}
        }),
    ] {
        let claude = parse_claude_usage(&usage);
        assert!(!claude.has_counts() && claude.ttls.is_none(), "{usage}");
        assert!(
            !parse_openai_usage(Some(&json!({"usage":usage}))).has_counts(),
            "{usage}"
        );
    }
    for counters in [
        parse_claude_usage(&json!({"input_tokens":0,"output_tokens":-1})),
        parse_openai_usage(Some(
            &json!({"usage":{"input_tokens":0,"output_tokens":-1}}),
        )),
    ] {
        assert!(counters.has_counts());
        assert_eq!((counters.input, counters.output), (Some(0), None));
    }
}

#[tokio::test]
async fn accepted_json_requests_without_counts_are_unpriced_not_free() {
    let _home = isolated_home();
    for (usage, expected_unpriced) in [
        (None, 1),
        (Some(Value::Null), 2),
        (Some(json!({})), 3),
        (
            Some(json!({"input_tokens":-1,"output_tokens":"invalid"})),
            4,
        ),
        (Some(json!({"input_tokens":0})), 5),
        (Some(json!({"input_tokens":0,"output_tokens":0})), 5),
    ] {
        let mut direct = json!({"model":"gpt-6.3-astra", "output":[{
            "type":"message", "content":[{"type":"output_text","text":"ok"}]
        }]});
        let mut claude = json!({"model":"claude-sonnet-4-6", "type":"message",
            "content":[{"type":"text", "text":"ok"}]
        });
        if let Some(usage) = usage {
            direct["usage"] = usage.clone();
            claude["usage"] = usage;
        }
        assert_eq!(openai(direct, false).await.unwrap(), "ok");
        let text = parse_claude_response(
            response(StatusCode::OK, claude),
            "alias",
            UsageDestination::anthropic(false, None),
        )
        .await
        .unwrap();
        assert_eq!(text, "ok");
        for key in ["openai:api-key", "claude:api-key"] {
            let spend = spend_snapshot(key).unwrap();
            assert_eq!(spend.all_time_unpriced_requests, expected_unpriced, "{key}");
            assert_eq!(spend.all_time_usd, 0.0);
        }
    }
}

#[tokio::test]
async fn only_the_first_explicit_sse_terminal_counts_even_without_a_usage_object() {
    let home = isolated_home();
    for terminal in [
        json!({"type":"response.completed"}),
        json!({"type":"response.incomplete","response":{"status":"incomplete","usage":{}}}),
        json!({"type":"response.completed","response":{"usage":{"input_tokens":0,"output_tokens":0}}}),
    ] {
        let body = format!(
            "data: {{\"type\":\"response.created\",\"response\":{{\"model\":\"gpt-6.3-astra\"}}}}\n\n\
             data: {{\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}}\n\n\
             data: {terminal}\n\ndata: {terminal}\n\ndata: [DONE]\n\n"
        );
        assert_eq!(openai(body, true).await.unwrap(), "ok");
    }
    let totals = lifetime(&home, "openai");
    assert_eq!(totals["requests"], 3);
    assert_eq!(totals["unpriced_requests"], 2);
    assert_eq!(totals["incomplete_requests"], 2);
    assert!(spend_snapshot("openai:api-key").is_none());
}

#[tokio::test]
async fn claude_oauth_retains_partial_counts_without_assuming_api_key_spend() {
    let home = isolated_home();
    for body in [
        json!({"content":[]}),
        json!({"content":[],"usage":{"input_tokens":-1,"output_tokens":4,
            "cache_read_input_tokens":7,"cache_creation":{"ephemeral_1h_input_tokens":5}}}),
        json!({"content":[],"usage":{"input_tokens":0,"output_tokens":0}}),
    ] {
        parse_claude_response(
            response(StatusCode::OK, body),
            "claude-sonnet-4-6",
            UsageDestination::anthropic(true, Some("captured")),
        )
        .await
        .unwrap();
    }
    let totals = lifetime(&home, "anthropic");
    assert_eq!(totals["requests"], 3);
    assert_eq!(totals["unpriced_requests"], 2);
    assert_eq!(totals["incomplete_requests"], 2);
    assert_eq!(totals["output"], 4);
    assert_eq!(totals["cached"], 7);
    assert_eq!(totals["cache_creation"], 5);
    assert!(spend_snapshot("claude:api-key").is_none());
}

#[tokio::test]
async fn errors_nonterminal_frames_and_malformed_envelopes_skip_accounting() {
    let home = isolated_home();
    for body in [
        "not JSON",
        "{}",
        r#"{"status":"queued","output":[]}"#,
        r#"{"status":"failed","output":[],"usage":{"input_tokens":4}}"#,
        r#"{"error":{"message":"denied"},"output":[]}"#,
    ] {
        assert!(openai(body, false).await.is_err(), "{body}");
    }
    for event in [
        json!({"type":"error"}),
        json!({"type":"response.failed","response":{"usage":{"output_tokens":5}}}),
        json!({"type":"response.completed","response":{"status":"failed"}}),
    ] {
        let body = format!("data: {event}\n\ndata: {{\"type\":\"response.completed\"}}\n\n");
        assert!(openai(body, true).await.is_err());
    }
    for body in [
        "data: [DONE]\n\n",
        "data: {\"type\":\"response.created\",\"response\":{\"usage\":{\"input_tokens\":6}}}\n\n",
    ] {
        openai(body, true).await.unwrap();
    }
    for body in [
        json!({"usage":{"input_tokens":7}}),
        json!({"content":[],"type":"error"}),
        json!({"content":[],"error":{},"usage":{"input_tokens":8}}),
    ] {
        assert!(
            parse_claude_response(
                response(StatusCode::OK, body),
                "alias",
                UsageDestination::anthropic(false, None),
            )
            .await
            .is_err()
        );
    }
    assert!(!home.root().join("openai_oauth_usage.json").exists());
    assert!(spend_snapshot("openai:api-key").is_none());
    assert!(spend_snapshot("claude:api-key").is_none());
}

#[tokio::test]
async fn forbidden_attempts_leave_only_the_serving_fallback_in_the_ledger() {
    let home = isolated_home();
    for model in [SIDECAR_OPENAI_MODEL, SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL] {
        let error = parse_openai_response(
            response(StatusCode::FORBIDDEN, "model not available"),
            model,
            Some(UsageDestination::ChatGpt("captured".into())),
            true,
        )
        .await
        .unwrap_err();
        let OpenAiSidecarError::Api { status, body } = error else {
            panic!("missing HTTP status")
        };
        assert!(is_openai_model_unavailable(status, &body));
    }
    let forbidden = parse_claude_response(
        response(
            StatusCode::FORBIDDEN,
            json!({"error":{"type":"permission_error"}}),
        ),
        "alias",
        UsageDestination::anthropic(true, Some("captured")),
    )
    .await
    .unwrap_err();
    assert!(is_anthropic_oauth_forbidden(&forbidden));

    let body = json!({"model":"claude-sonnet-4-6","type":"message",
        "content":[{"type":"text","text":"o"},{"type":"thinking"},{"type":"text","text":"k"}],
        "usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":40,
            "cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20}}
    });
    let text = parse_claude_response(
        response(StatusCode::OK, body),
        "alias",
        UsageDestination::anthropic(false, None),
    )
    .await
    .unwrap();
    assert_eq!(text, "ok");
    let spend = spend_snapshot("claude:api-key").unwrap();
    assert!((spend.all_time_usd - 0.0007695).abs() < 1e-12, "{spend:?}");
    assert_eq!(spend.all_time_unpriced_requests, 0);
    assert!(spend_snapshot("openai:api-key").is_none());
    assert!(!home.root().join("openai_oauth_usage.json").exists());
    assert!(!home.root().join("anthropic_oauth_usage.json").exists());
}
