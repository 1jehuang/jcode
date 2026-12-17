//! Loopback regressions for the boundary between quota, auth and output limits.
use super::*;
use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const COMPAT: &str = "https://compat.example.test/v1";
const QUOTE: &str = r#"{"error":{"code":402,"message":"This request requires more credits, or fewer max_tokens. You requested up to 65536 tokens, but can only afford 34424. To increase your credits, visit the dashboard."}}"#;
const COMPLETE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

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
    mut request: Value,
    replies: &[(u16, &str)],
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
                "HTTP/1.1 {status} Test\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
        if endpoint == DEFAULT_API_BASE {
            if let Err(error) = stream_response(
                client,
                base,
                auth,
                true,
                HeaderMap::new(),
                "test",
                &mut request,
                can_adjust,
                false,
                tx.clone(),
                pin,
                "test/model".into(),
                false,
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
                Arc::new(std::collections::BTreeMap::new()),
                Arc::new(Mutex::new(
                    jcode_base::provider_catalog::RandomHeaderRotation::new(0),
                )),
                "test".into(),
                request,
                false,
                tx,
                pin,
                "test/model".into(),
                false,
                "test-scope".into(),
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
async fn streamed_credit_error_does_not_replay_partial_output() {
    let stream = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"partial\"}}}}]}}\n\ndata: {QUOTE}\n\n"
    );
    let (requests, events) = mock_chat(COMPAT, chat(), &[(200, &stream)]).await;
    assert_eq!(requests, [chat()]);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "partial"))
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::RetryRollback { .. })))
    );
    assert!(!retryable_stream_failure(&anyhow::anyhow!(
        "OpenAI-compatible stream error: {QUOTE}"
    )));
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
    for (endpoint, request, status, body) in [
        (COMPAT, chat(), 402, QUOTE),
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
    assert_eq!(
        affordable_output_limit(&QUOTE.replace("message", "metadata")),
        None
    );
    assert_eq!(affordable_output_limit(&format!("data: {QUOTE}")), None);
}
