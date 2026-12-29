//! Loopback regressions for the boundary between quota, auth and output limits.
use super::*;
use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const COMPAT: &str = "https://compat.example.test/v1";
const QUOTE: &str = r#"{"error":{"code":402,"message":"This request requires more credits, or fewer max_tokens. You requested up to 65536 tokens, but can only afford 34424. To increase your credits, visit the dashboard."}}"#;
const COST: &str = "This request's maximum cost exceeds your available credits. Add credits, or lower max_tokens or prompt size.";
const IN_FLIGHT: &str = r#"{"error":{"code":402,"message":"In-flight requests are using your available credits.","metadata":{"reason":"in_flight_budget_exhausted","limit_source":"openrouter_in_flight_budget","headers":{"Retry-After":"120"},"provider_name":null}}}"#;
const PROMPT_LIMIT: &str = r#"{"error":{"code":402,"message":"Prompt tokens limit exceeded: 10213 > 9671. To increase, visit the dashboard and upgrade to a paid account."}}"#;
const SCREENED: &str = r#"{"error":{"message":"input rejected by content safety screening"}}"#;
const DEGRADED: &str = r#"{"detail":"Function id 'test-id': DEGRADED function cannot be invoked"}"#;
const COMPLETE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

fn cost_rejection(previous: usize) -> Value {
    let mut body = json!({"user_id":"user_test", "error":{
        "code":402, "message":COST, "metadata":{
            "reason":"weight_exceeds_budget", "limit_source":"openrouter_credits",
            "provider_name":null, "remedy_hint":"Lower max_tokens or reduce the prompt size for this request."
        }
    }});
    if previous > 0 {
        body["error"]["metadata"]["previous_errors"] =
            Value::Array(vec![json!({"code":402, "message":COST}); previous]);
    }
    body
}

fn chat() -> Value {
    json!({
        "model": "test/model", "stream": true,
        "messages": [{"role":"user", "content":"hi"}],
        "provider": {"max_price":{"completion":2}, "allow_fallbacks":false},
        "tools": [{"type":"function", "function":{"name":"read"}}]
    })
}

// Evaluate eligibility against the logical endpoint, but send all requests to
// the local listener. No live credentials, DNS resolution, or external traffic.
async fn mock_chat(
    endpoint: &str,
    request: Value,
    replies: &[(u16, &str)],
) -> (Vec<Value>, Vec<Result<StreamEvent>>) {
    mock_chat_with_headers(endpoint, request, replies, "").await
}

async fn mock_chat_with_headers(
    endpoint: &str,
    mut request: Value,
    replies: &[(u16, &str)],
    extra_headers: &str,
) -> (Vec<Value>, Vec<Result<StreamEvent>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let serve = async move {
        let mut requests = Vec::new();
        for &(status, body) in replies {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
            }
            let headers = headers.to_ascii_lowercase();
            assert!(headers.starts_with("post /api/v1/chat/completions "));
            assert!(headers.contains("\r\nauthorization: bearer test-key\r\n"));
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).await.unwrap();
            requests.push(serde_json::from_slice(&bytes).unwrap());
            let kind = if status == 200 {
                "text/event-stream"
            } else {
                "application/json"
            };
            let response = format!(
                "HTTP/1.1 {status} Test\r\n{extra_headers}Content-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
        requests
    };
    let run = async {
        let (tx, mut rx) = mpsc::channel(32);
        let auth = ProviderAuth::AuthorizationBearer {
            token: "test-key".into(),
            label: "test".into(),
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let pin = Arc::new(Mutex::new(None));
        let can_adjust = can_adjust_default_limit(endpoint, &request);
        let (header_candidates, header_rotation) = (
            std::sync::Arc::new(std::collections::BTreeMap::new()),
            std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(0),
            )),
        );
        if endpoint == DEFAULT_API_BASE {
            if let Err(error) = stream_response(
                client,
                base,
                auth,
                true,
                HeaderMap::new(),
                std::sync::Arc::clone(&header_candidates),
                std::sync::Arc::clone(&header_rotation),
                "test",
                &mut request,
                can_adjust,
                false,
                tx.clone(),
                pin,
                "test/model".into(),
                false,
                &mut AttemptUsage::default(),
            )
            .await
            {
                tx.send(Err(error)).await.unwrap();
            }
            drop(tx);
        } else {
            run_stream_with_retries(
                client,
                base,
                auth,
                false,
                HeaderMap::new(),
                header_candidates,
                header_rotation,
                "test".into(),
                request,
                false,
                tx,
                pin,
                "test/model".into(),
                false,
                None,
            )
            .await;
        }
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        events
    };
    tokio::time::timeout(Duration::from_secs(5), futures::future::join(serve, run))
        .await
        .unwrap()
}

#[tokio::test]
async fn quota_beats_auth_and_rate_limit_without_retrying() {
    for (status, body) in [
        (
            403,
            r#"{"error":{"code":"insufficient_quota","message":"Free quota exhausted"}}"#,
        ),
        (403, r#"{"error":{"message":"Free quota exhausted"}}"#),
        (401, r#"{"error":{"code":"insufficient_quota"}}"#),
        (429, r#"{"error":{"type":"FreeUsageLimitError"}}"#),
    ] {
        let (requests, events) = mock_chat(COMPAT, chat(), &[(status, body)]).await;
        assert_eq!(requests, [chat()]);
        let error = events.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(
            error.contains("quota is exhausted") && error.contains("/model"),
            "{error}"
        );
        assert!(
            !error.contains("API key") && !error.contains("rate limited"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn authentication_permissions_and_billing_are_distinct() {
    for (status, message, expected) in [
        (401, "Invalid API key", "authentication failed"),
        (403, "Model not allowed", "permission"),
        (402, "Insufficient balance", "billing limit"),
    ] {
        let body = json!({"error":{"message":message}}).to_string();
        let (_, events) = mock_chat(COMPAT, chat(), &[(status, &body)]).await;
        let error = events.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(
            error.contains(expected) && !error.contains("quota is exhausted"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn openrouter_corrects_only_default_max_tokens_then_streams_once() {
    let (requests, events) =
        mock_chat(DEFAULT_API_BASE, chat(), &[(402, QUOTE), (200, COMPLETE)]).await;
    let mut reduced = chat();
    reduced["max_tokens"] = json!(4096);
    assert_eq!(requests, [chat(), reduced]);
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let text: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::TextDelta(text)) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, ["ok"]);
}

#[tokio::test]
async fn numeric_quotes_with_router_credit_metadata_keep_the_exact_allowance() {
    let mut rejection: Value = serde_json::from_str(&QUOTE.replace("34424", "1234")).unwrap();
    let previous = rejection["error"].clone();
    rejection["error"]["metadata"] = json!({
        "limit_source": "openrouter_credits",
        "remedy_hint": "Lower max_tokens.",
        "provider_name": null,
        "previous_errors": vec![previous; 4],
    });
    let body = rejection.to_string();
    let (requests, events) =
        mock_chat(DEFAULT_API_BASE, chat(), &[(402, &body), (200, COMPLETE)]).await;
    let mut reduced = chat();
    reduced["max_tokens"] = json!(1234);
    assert_eq!(requests, [chat(), reduced]);
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    for source in ["openrouter_in_flight_budget", "unrecognized"] {
        assert_eq!(
            affordable_output_limit(&body.replace("openrouter_credits", source)),
            None
        );
    }
}

#[tokio::test]
async fn structured_credit_rejection_only_adds_a_small_cap_to_the_same_request() {
    let mut original = chat();
    original["messages"] = json!([
        {"role":"system", "content":"Keep all safety constraints."},
        {"role":"user", "content":"Summarize the file."},
        {"role":"assistant", "tool_calls":[{"id":"call_1", "type":"function", "function":{"name":"read", "arguments":"{}"}}]},
        {"role":"tool", "tool_call_id":"call_1", "content":"the entire result"}
    ]);
    original["reasoning"] = json!({"effort":"medium"});
    original["provider"]["order"] = json!(["pinned-provider"]);
    let mut capped = original.clone();
    capped["max_tokens"] = json!(512);
    for previous in [0, 1, 4] {
        let body = cost_rejection(previous).to_string();
        let (requests, events) = mock_chat(
            DEFAULT_API_BASE,
            original.clone(),
            &[(402, &body), (200, COMPLETE)],
        )
        .await;
        assert_eq!(requests, [original.clone(), capped.clone()]);
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Ok(StreamEvent::ServingRoute { .. })))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Ok(StreamEvent::TextDelta(text)) if text == "ok"))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn second_cost_rejection_is_final_and_explains_both_cost_inputs() {
    let body = cost_rejection(4).to_string();
    let (requests, events) =
        mock_chat(DEFAULT_API_BASE, chat(), &[(402, &body), (402, &body)]).await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["max_tokens"], 512);
    let error = events.last().unwrap().as_ref().unwrap_err();
    assert!(!retryable_stream_failure(error));
    let message = error.to_string();
    assert!(
        message.contains("Shorten the prompt") && message.contains("JCODE_OPENROUTER_MAX_TOKENS"),
        "{message}"
    );
}

#[tokio::test]
async fn structured_cost_rejection_never_overrides_explicit_budgets_or_retry_after() {
    let body = cost_rejection(0).to_string();
    for (key, value) in [
        ("max_tokens", json!(65_536)),
        ("max_tokens", Value::Null),
        ("max_completion_tokens", json!(8192)),
        ("max_output_tokens", json!(4096)),
        ("reasoning", json!({"max_tokens":2048})),
        ("thinking", json!({"budget_tokens":1024})),
        ("stream", json!(false)),
    ] {
        let mut request = chat();
        request[key] = value;
        let (requests, events) =
            mock_chat(DEFAULT_API_BASE, request.clone(), &[(402, &body)]).await;
        assert_eq!(requests, [request]);
        assert!(
            events
                .last()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("status: 402")
        );
    }
    for header in ["Retry-After: 120\r\n", "Retry-After: malformed\r\n"] {
        let (requests, events) =
            mock_chat_with_headers(DEFAULT_API_BASE, chat(), &[(402, &body)], header).await;
        assert_eq!(requests, [chat()]);
        let error = events.last().unwrap().as_ref().unwrap_err();
        assert!(error.to_string().contains("status: 402"));
        assert_eq!(
            jcode_provider_core::retry_after::retry_after_from_error(error).is_some(),
            header.contains("120")
        );
    }
}

#[tokio::test]
async fn streamed_credit_error_does_not_replay_partial_output() {
    let cost = cost_rejection(4).to_string();
    for rejection in [QUOTE, &cost, IN_FLIGHT, PROMPT_LIMIT, SCREENED] {
        let stream = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"partial\"}}}}]}}\n\ndata: {rejection}\n\n"
        );
        let (requests, events) = mock_chat(COMPAT, chat(), &[(200, &stream)]).await;
        assert_eq!(requests, [chat()]);
        assert!(
            events.iter().any(
                |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "partial")
            )
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(StreamEvent::RetryRollback { .. })))
        );
        assert!(!retryable_stream_failure(&anyhow::anyhow!(
            "OpenAI-compatible stream error: {rejection}"
        )));
    }
}

#[tokio::test]
async fn second_quote_surfaces_instead_of_reposting() {
    let smaller = QUOTE.replace("34424", "1200");
    let (requests, events) =
        mock_chat(DEFAULT_API_BASE, chat(), &[(402, &smaller), (402, QUOTE)]).await;
    assert_eq!(requests[1]["max_tokens"], 1200);
    let error = events.last().unwrap().as_ref().unwrap_err();
    assert!(!retryable_stream_failure(error));
    assert!(error.to_string().contains("JCODE_OPENROUTER_MAX_TOKENS"));
}

#[tokio::test]
async fn other_endpoints_explicit_caps_and_generic_402s_never_repost() {
    let mut explicit = chat();
    explicit["max_tokens"] = json!(65536);
    let cost = cost_rejection(0).to_string();
    for (endpoint, request, status, body) in [
        (COMPAT, chat(), 402, QUOTE),
        (COMPAT, chat(), 402, &cost),
        (DEFAULT_API_BASE, chat(), 403, &cost),
        (DEFAULT_API_BASE, explicit, 402, QUOTE),
        (DEFAULT_API_BASE, chat(), 403, QUOTE),
        (
            DEFAULT_API_BASE,
            chat(),
            402,
            r#"{"error":{"message":"Insufficient balance"}}"#,
        ),
    ] {
        let (requests, events) = mock_chat(endpoint, request.clone(), &[(status, body)]).await;
        assert_eq!(requests, [request]);
        let error = events.last().unwrap().as_ref().unwrap_err();
        assert!(
            error.to_string().contains(&format!("status: {status}")),
            "{error}"
        );
    }
}

#[test]
fn eligibility_is_strict_and_quotes_must_be_unambiguous() {
    assert!(!can_adjust_default_limit(
        "https://openrouter.ai.example/api/v1",
        &chat()
    ));
    for key in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
        let mut request = chat();
        request[key] = json!(2048);
        assert!(!can_adjust_default_limit(DEFAULT_API_BASE, &request));
    }
    for invalid in [
        "0",
        "1",
        "-1000",
        "1024.5",
        "1013x",
        "65536",
        "65537",
        "4294967296",
    ] {
        assert_eq!(
            affordable_output_limit(&QUOTE.replace("34424", invalid)),
            None,
            "{invalid}"
        );
    }
    assert_eq!(affordable_output_limit(&QUOTE.replace("402", "403")), None);
    assert_eq!(affordable_output_limit(&QUOTE.replace("402", "null")), None);
    assert_eq!(
        affordable_output_limit(&QUOTE.replace("402", "\"402\"")),
        Some(4096)
    );
    assert_eq!(
        affordable_output_limit(&QUOTE.replace("\"code\":402,", "")),
        Some(4096)
    );
    assert_eq!(
        affordable_output_limit(&QUOTE.replace("message", "metadata")),
        None
    );
    assert_eq!(affordable_output_limit(&format!("data: {QUOTE}")), None);
}

#[test]
fn structured_credit_requires_unambiguous_pre_inference_rejection() {
    let minimal = json!({"error":{"code":402, "message":COST, "metadata":{
        "reason":"weight_exceeds_budget", "limit_source":"openrouter_credits"
    }}});
    assert_eq!(affordable_output_limit(&minimal.to_string()), Some(512));
    for (path, replacement) in [
        ("/error/code", json!(403)),
        ("/error/code", json!("402")),
        ("/error/message", json!("Insufficient balance")),
        (
            "/error/metadata/reason",
            json!("in_flight_budget_exhausted"),
        ),
        (
            "/error/metadata/limit_source",
            json!("openrouter_in_flight_budget"),
        ),
        ("/error/metadata/limit_source", Value::Null),
        ("/error/metadata/provider_name", json!("served")),
        (
            "/error/metadata/remedy_hint",
            json!("input rejected by content safety screening"),
        ),
        ("/error/metadata/previous_errors/0/code", json!(503)),
        ("/error/metadata/previous_errors/0", json!([402, COST])),
        (
            "/error/metadata/previous_errors/0/message",
            json!("input rejected by content safety screening"),
        ),
        (
            "/error/metadata/previous_errors/0",
            json!({"code":402,"message":COST,"usage":{}}),
        ),
        ("/error/metadata/previous_errors", json!("malformed")),
    ] {
        let mut mixed = cost_rejection(4);
        *mixed.pointer_mut(path).unwrap() = replacement;
        assert_eq!(affordable_output_limit(&mixed.to_string()), None, "{mixed}");
    }
    for (path, key, value) in [
        (
            "",
            "choices",
            json!([{"delta":{"content":"already served"}}]),
        ),
        ("", "usage", json!({"completion_tokens":1})),
        ("", "headers", json!({"Retry-After":"120"})),
        ("/error", "retry_after_seconds", json!(120)),
        ("/error/metadata", "headers", json!({"Retry-After":"120"})),
    ] {
        let mut mixed = minimal.clone();
        mixed.pointer_mut(path).unwrap()[key] = value;
        assert_eq!(affordable_output_limit(&mixed.to_string()), None, "{mixed}");
    }
    for invalid in [
        format!("data: {minimal}"),
        format!("{minimal}{minimal}"),
        json!({"error":{"code":402, "message":COST}}).to_string(),
        json!({"error":{"message":COST, "metadata":minimal["error"]["metadata"]}}).to_string(),
        json!({"error":[402, COST, minimal["error"]["metadata"]]}).to_string(),
        json!([minimal["error"], "test-user"]).to_string(),
        minimal
            .to_string()
            .replace("\"code\":402", "\"code\":401,\"code\":402"),
    ] {
        assert_eq!(affordable_output_limit(&invalid), None, "{invalid}");
    }
}

#[tokio::test]
async fn terminal_markers_win_over_credit_rejections_including_escaped_causes() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for (cause, expected) in [
        ("tool outcome unknown: missing receipt", TurnStop::Unknown),
        ("inference already performed work", TurnStop::CommittedWork),
        ("hosted turn explicitly cancelled", TurnStop::Cancelled),
        ("hosted inference retries exhausted", TurnStop::RetryBudget),
    ] {
        let mut rejection = cost_rejection(1);
        rejection["error"]["metadata"]["remedy_hint"] = json!(cause);
        let body = rejection.to_string();
        for body in [&body, &body.replace(cause, &cause.replace(' ', r"\u0020"))] {
            assert_eq!(affordable_output_limit(body), None);
            let (requests, events) = mock_chat(DEFAULT_API_BASE, chat(), &[(402, body)]).await;
            assert_eq!(requests, [chat()]);
            let error = events.last().unwrap().as_ref().unwrap_err();
            assert_eq!(turn_stop(&error.to_string()), Some(expected));
            assert!(!retryable_stream_failure(error));
        }
    }
}

#[tokio::test]
async fn rejected_input_and_temporary_limits_are_not_network_or_billing_failures() {
    for (status, body, expected) in [
        (402, IN_FLIGHT, "in-flight budget"),
        (402, PROMPT_LIMIT, "prompt token limit"),
        (422, SCREENED, "safety policy"),
        (400, DEGRADED, "service status"),
        (413, "", "smaller attachments"),
        (422, "Input is too large", "smaller attachments"),
        (
            413,
            "payload too large: 500000 bytes, overloaded",
            "smaller attachments",
        ),
        (
            400,
            r#"{"error":{"code":"context_length_exceeded"}}"#,
            "context limit",
        ),
        (
            422,
            r#"{"detail":"Unsupported field"}"#,
            "request parameters",
        ),
    ] {
        let endpoint = if status == 402 {
            DEFAULT_API_BASE
        } else {
            COMPAT
        };
        let (requests, events) = mock_chat(endpoint, chat(), &[(status, body)]).await;
        assert_eq!(requests, [chat()]);
        let error = events.last().unwrap().as_ref().unwrap_err();
        assert!(!retryable_stream_failure(error));
        let hint = http_status_hint(status, "https://integrate.api.nvidia.com/v1", "model", body);
        assert!(hint.contains(expected), "{hint}");
        assert!(
            !hint.contains("DNS")
                && !hint.contains("network")
                && !hint.contains("billing")
                && !hint.contains("/model"),
            "{hint}"
        );
        assert!(error.to_string().contains(hint), "{error}");
    }
}

#[tokio::test]
async fn correction_retry_rotates_random_headers_per_post() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let replies: [(u16, &str); 2] = [(402, QUOTE), (200, COMPLETE)];
    let serve = async {
        let mut tenants = Vec::new();
        for &(status, body) in &replies {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
            }
            let lowered = headers.to_ascii_lowercase();
            tenants.push(
                lowered
                    .lines()
                    .find_map(|line| line.strip_prefix("x-tenant-id: "))
                    .map(str::to_owned),
            );
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).await.unwrap();
            let kind = if status == 200 {
                "text/event-stream"
            } else {
                "application/json"
            };
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
        tenants
    };
    let run = async {
        let (tx, mut rx) = mpsc::channel(32);
        let auth = ProviderAuth::AuthorizationBearer {
            token: "test-key".into(),
            label: "test".into(),
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let pin = Arc::new(Mutex::new(None));
        let mut request = chat();
        let candidates = Arc::new(std::collections::BTreeMap::from([(
            "X-Tenant-Id".to_string(),
            vec!["tenant-a".to_string(), "tenant-b".to_string()],
        )]));
        let rotation = Arc::new(Mutex::new(
            jcode_base::provider_catalog::RandomHeaderRotation::new(1),
        ));
        let can_adjust = can_adjust_default_limit(DEFAULT_API_BASE, &request);
        let result = stream_response(
            client,
            base,
            auth,
            true,
            HeaderMap::new(),
            std::sync::Arc::clone(&candidates),
            std::sync::Arc::clone(&rotation),
            "test",
            &mut request,
            can_adjust,
            false,
            tx.clone(),
            pin,
            "test/model".into(),
            false,
            &mut AttemptUsage::default(),
        )
        .await;
        if let Err(error) = result {
            tx.send(Err(error)).await.unwrap();
        }
        drop(tx);
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        assert!(events.iter().all(Result::is_ok), "{events:?}");
    };
    let (tenants, ()) =
        tokio::time::timeout(Duration::from_secs(5), futures::future::join(serve, run))
            .await
            .unwrap();
    assert_eq!(tenants.len(), 2, "declined POST plus corrected POST");
    let picks: Vec<&str> = tenants
        .iter()
        .map(|tenant| tenant.as_deref().unwrap_or("missing"))
        .collect();
    assert!(
        picks
            .iter()
            .all(|pick| *pick == "tenant-a" || *pick == "tenant-b"),
        "picks must land in the candidate set: {picks:?}"
    );
    assert_ne!(
        picks[0], picks[1],
        "the corrected POST must draw its own rotation candidate: {picks:?}"
    );
}
