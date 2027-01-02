use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "tenant_persistent_tests.rs"]
mod persistent;
#[path = "tenant_video_tests.rs"]
mod video_tests;

fn spec(oauth: bool) -> TenantNativeProviderSpec {
    TenantNativeProviderSpec {
        model: "gpt-tenant-future-model".to_owned(),
        allow_model_fallback: false,
        fallbacks: Default::default(),
        access_token: "injected-token".to_owned(),
        oauth,
        account_id: Some("injected-account".to_owned()),
        endpoint: None,
    }
}

#[test]
fn tenant_routes_and_native_tools_images_do_not_touch_environment() {
    let _guard = jcode_base::storage::lock_test_env();
    let before: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
    let oauth = TenantOpenAIProvider::new(spec(true)).unwrap();
    assert_eq!(
        oauth.endpoint,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    let api = TenantOpenAIProvider::new(spec(false)).unwrap();
    assert_eq!(api.endpoint, "https://api.openai.com/v1/responses");
    let request = api.request(
        &[ChatMessage::user_with_images(
            "look",
            vec![("image/png".into(), "aGVsbG8=".into())],
        )],
        &[ToolDefinition::new(
            "lookup",
            "Find data",
            json!({"type":"object","properties":{"key":{"type":"string"}}}),
        )],
        "system",
    );
    assert_eq!(request["model"], "gpt-tenant-future-model");
    assert_eq!(request["tools"][0]["type"], "function");
    assert_eq!(request["tools"][0]["name"], "lookup");
    assert!(
        request["input"]
            .to_string()
            .contains("data:image/png;base64,aGVsbG8=")
    );
    assert_eq!(api.fork().model(), api.model());
    assert_eq!(before, std::env::vars_os().collect());
}

async fn mock(status: u16, body: String) -> (String, tokio::task::JoinHandle<(String, Value)>) {
    mock_response(status, body, 0).await
}

async fn mock_response(
    status: u16,
    body: String,
    missing_bytes: usize,
) -> (String, tokio::task::JoinHandle<(String, Value)>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/responses", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { serve(&listener, status, &body, missing_bytes).await });
    (endpoint, task)
}

async fn serve(
    listener: &tokio::net::TcpListener,
    status: u16,
    body: &str,
    missing_bytes: usize,
) -> (String, Value) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut bytes = Vec::new();
    let (header, body_start, length) = loop {
        let mut chunk = [0; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(index) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8(bytes[..index].to_vec()).unwrap();
            let length = header
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            break (header, index + 4, length);
        }
    };
    while bytes.len() < body_start + length {
        let mut chunk = [0; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&chunk[..n]);
    }
    let request = serde_json::from_slice(&bytes[body_start..body_start + length]).unwrap();
    let response = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + missing_bytes
    );
    socket.write_all(response.as_bytes()).await.unwrap();
    (header.to_ascii_lowercase(), request)
}

fn sse() -> String {
    [
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.output_text.delta","delta":"hello"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call","id":"item","call_id":"call","name":"lookup","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"item","delta":"{\"key\":\"value\"}"}),
        json!({"type":"response.function_call_arguments.done","item_id":"item","arguments":"{\"key\":\"value\"}"}),
        json!({"type":"response.completed","response":{"id":"r","usage":{"input_tokens":11,"output_tokens":7}}}),
    ].into_iter().map(|v| format!("data: {v}\n\n")).collect()
}

#[tokio::test]
async fn tenant_native_streams_tools_and_isolates_credentials() {
    let _guard = jcode_base::storage::lock_test_env();
    let before: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
    let mut jobs = Vec::new();
    for (oauth, token, account) in [
        (true, "tenant-a", "account-a"),
        (false, "tenant-b", "account-b"),
    ] {
        let (endpoint, server) = mock(200, sse()).await;
        let mut injected = spec(oauth);
        injected.endpoint = Some(endpoint);
        injected.access_token = token.into();
        injected.account_id = Some(account.into());
        let provider = TenantOpenAIProvider::new(injected).unwrap();
        jobs.push(tokio::spawn(async move {
            let stream = provider.complete(&[ChatMessage::user("hello")], &[], "", None).await.unwrap();
            let events: Vec<_> = stream.collect().await;
            assert!(events.iter().all(Result::is_ok), "{events:?}");
            assert!(matches!(events.first(), Some(Ok(StreamEvent::StatusDetail { detail })) if detail == "tenant native HTTPS"));
            assert!(matches!(events.get(1), Some(Ok(StreamEvent::ConnectionPhase { phase })) if *phase == jcode_message_types::ConnectionPhase::Authenticating));
            assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "hello")));
            assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::ToolUseStart { name, .. }) if name == "lookup")));
            assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::TokenUsage { input_tokens: Some(11), output_tokens: Some(7), .. }))));
            let (headers, request) = server.await.unwrap();
            assert!(headers.starts_with("post /responses http/1.1"));
            assert!(headers.contains(&format!("authorization: bearer {token}")));
            assert_eq!(headers.contains(&format!("chatgpt-account-id: {account}")), oauth);
            assert_eq!(request["model"], "gpt-tenant-future-model");
        }));
    }
    for job in jobs {
        job.await.unwrap();
    }
    assert_eq!(before, std::env::vars_os().collect());
}

#[tokio::test]
async fn tenant_rejected_oauth_fails_without_local_refresh() {
    let (endpoint, server) = mock(401, "{\"error\":\"invalid_token\"}".into()).await;
    let mut injected = spec(true);
    injected.endpoint = Some(endpoint);
    let provider = TenantOpenAIProvider::new(injected).unwrap();
    let events: Vec<_> = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().any(Result::is_err));
    server.await.unwrap();
}

#[tokio::test]
async fn tenant_sse_overload_preserves_bounded_retry_hint() {
    use jcode_provider_core::retry_after::{MAX_RETRY_AFTER, retry_after_from_error};

    let failed = json!({"type":"response.failed", "response":{"error":{
        "type":"service_unavailable_error", "code":"server_is_overloaded",
        "message":"Please try again later.", "retry_after":600
    }}});
    let (endpoint, server) = mock(200, format!("data: {failed}\n\n")).await;
    let mut injected = spec(true);
    injected.endpoint = Some(endpoint);
    let provider = TenantOpenAIProvider::new(injected).unwrap();
    let mut stream = provider.complete(&[], &[], "", None).await.unwrap();
    let error = loop {
        if let Err(error) = stream.next().await.expect("expected a retryable error") {
            break error;
        }
    };
    assert!(error.to_string().contains("server_is_overloaded"));
    let wait = retry_after_from_error(&error).expect("lost the SSE overload hint");
    assert!(!wait.is_zero() && wait <= MAX_RETRY_AFTER);
    assert!(stream.next().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn tenant_https_eof_is_typed_only_for_interrupted_drafts() {
    use jcode_provider_core::transport::TenantOpenAIHttpsEof;
    let draft = json!({"type":"response.output_text.delta","delta":"draft"});
    let thinking = json!({"type":"response.reasoning_summary_text.delta","delta":"thinking"});
    let tool = json!({"type":"response.output_item.added","item":{
        "type":"web_search_call","id":"search","status":"in_progress"
    }});
    let failure = json!({"type":"response.failed","response":{"error":{
        "message":TenantOpenAIHttpsEof.to_string(),"retry_after":1
    }}});
    for (frames, eligible) in [
        (vec![draft.clone()], true),
        (vec![thinking], true),
        (
            vec![json!({"type":"response.created","response":{"id":"r"}})],
            false,
        ),
        (vec![tool, draft.clone()], false),
        (vec![draft, failure], false),
    ] {
        let body = frames
            .into_iter()
            .map(|frame| format!("data: {frame}\n\n"))
            .collect();
        let (endpoint, server) = mock(200, body).await;
        let mut injected = spec(true);
        injected.endpoint = Some(endpoint);
        let provider = TenantOpenAIProvider::new(injected).unwrap();
        let mut stream = provider.complete(&[], &[], "", None).await.unwrap();
        let error = loop {
            if let Err(error) = stream.next().await.expect("missing terminal error") {
                break error;
            }
        };
        server.await.unwrap();
        assert_eq!(error.is::<TenantOpenAIHttpsEof>(), eligible, "{error:#}");
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn truncated_sse_preserves_transport_cause() {
    let (endpoint, server) = mock_response(200, ": ping\n\n".into(), 100).await;
    let mut injected = spec(true);
    injected.endpoint = Some(endpoint);
    let provider = TenantOpenAIProvider::new(injected).unwrap();
    let mut stream = provider
        .complete(&[ChatMessage::user("hello")], &[], "", None)
        .await
        .unwrap();
    let error = loop {
        if let Err(error) = stream.next().await.expect("expected truncated body error") {
            break error;
        }
    };
    server.await.unwrap();
    assert!(error.chain().any(|e| e.is::<reqwest::Error>()), "{error:#}");
    assert!(!format!("{error:#}").contains("Stream error: Stream error"));
}

const PLAN_REJECTION: &str = r#"{"error":{"code":"model_not_in_account"}}"#;

#[tokio::test]
async fn failed_repair_does_not_teach_the_next_tenant_request() {
    let partial = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        "data: {\"type\":\"error\",\"error\":{\"message\":\"server_error\"}}\n\n"
    );
    for (oauth, denial) in [
        (true, PLAN_REJECTION),
        (false, r#"{"detail":"Unsupported tool type: clock"}"#),
        (
            false,
            r#"{"error":{"message":"Tool updates require the full tool history.","type":"invalid_request_error","param":null,"code":null}}"#,
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut route = spec(oauth);
        route.endpoint = Some(format!(
            "http://{}/responses",
            listener.local_addr().unwrap()
        ));
        route.model = "gpt-6.3-astra".into();
        route.allow_model_fallback = true;
        route.fallbacks = Some(Default::default());
        let provider = TenantOpenAIProvider::new(route.clone()).unwrap();
        provider.set_reasoning_effort("persistent").unwrap();
        let expected = provider.request(&[], &[], "");
        let server = tokio::spawn(async move {
            serve(&listener, 400, denial, 0).await;
            serve(&listener, 200, partial, 0).await
        });
        let events: Vec<_> = provider
            .complete(&[], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "partial"))
        );
        assert!(events.iter().any(Result::is_err));
        assert_ne!(server.await.unwrap().1, expected);
        let next = TenantOpenAIProvider::new(route).unwrap();
        next.set_reasoning_effort("persistent").unwrap();
        assert_eq!(next.request(&[], &[], ""), expected);
    }
}

#[tokio::test]
async fn terminal_detail_prevents_quota_reformatting_and_request_repair() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for (oauth, status, message) in [
        (true, 429, "Rate limit reached"),
        (true, 400, "model_not_in_account"),
        (false, 400, "Unsupported tool type: clock"),
        (true, 200, "server_error: model_not_in_account"),
    ] {
        let body = json!({"type":"error","error":{"message":message,"detail":"tool outcome unknown: receipt missing","retry_after":1},"retry_after_seconds":1});
        let wire = if status == 200 {
            format!("data: {body}\n\ndata: {{\"type\":\"response.completed\"}}\n\n")
        } else {
            body.to_string()
        };
        let (endpoint, server) = mock(status, wire).await;
        let mut injected = spec(oauth);
        injected.model = "gpt-6.3-astra".into();
        injected.allow_model_fallback = true;
        injected.endpoint = Some(endpoint);
        let provider = TenantOpenAIProvider::new(injected).unwrap();
        provider.set_reasoning_effort("persistent").unwrap();
        let events: Vec<_> = tokio::time::timeout(Duration::from_secs(5), async {
            provider
                .complete(&[], &[], "", None)
                .await
                .unwrap()
                .collect()
                .await
        })
        .await
        .expect("terminal OpenAI response unexpectedly stalled");
        assert_eq!(
            events.iter().filter(|event| event.is_err()).count(),
            1,
            "{events:?}"
        );
        let error = events.last().unwrap().as_ref().unwrap_err();
        assert_eq!(
            turn_stop(&error.to_string()),
            Some(TurnStop::Unknown),
            "{events:?}"
        );
        assert!(jcode_provider_core::retry_after::retry_after_from_error(error).is_none());
        assert_eq!(server.await.unwrap().1["model"], "gpt-6.3-astra");
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    Ok(StreamEvent::ConnectionPhase {
                        phase: jcode_message_types::ConnectionPhase::SendingRequest
                    })
                ))
                .count(),
            1,
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn tenant_repairs_only_authorized_model_or_rejected_clock_before_streaming() {
    for oauth in [true, false] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut injected = spec(oauth);
        injected.endpoint = Some(format!(
            "http://{}/responses",
            listener.local_addr().unwrap()
        ));
        injected.model = "gpt-6.3-astra".into();
        injected.allow_model_fallback = oauth;
        let provider = TenantOpenAIProvider::new(injected).unwrap();
        provider.set_reasoning_effort("persistent").unwrap();
        let server = tokio::spawn(async move {
            let rejection = if oauth {
                PLAN_REJECTION
            } else {
                r#"{"detail":"Unsupported tool type: clock"}"#
            };
            let first = serve(&listener, 400, rejection, 0).await;
            let second = serve(&listener, 200, &sse(), 0).await;
            (first, second)
        });
        let events: Vec<_> = provider
            .complete(&[ChatMessage::user("hello")], &[], "system", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        let ((first_headers, first), (second_headers, second)) = server.await.unwrap();
        for headers in [first_headers, second_headers] {
            assert!(headers.contains("authorization: bearer injected-token"));
            assert_eq!(
                headers.contains("chatgpt-account-id: injected-account"),
                oauth
            );
        }
        assert_eq!(first["model"], "gpt-6.3-astra");
        assert_eq!(second["model"], provider.model());
        if oauth {
            assert_eq!(first["reasoning"]["effort"], "disabled");
            // Astra itself may now be the bootstrap model. Never retry the
            // model that this account just rejected.
            let expected = CHATGPT_PLAN_FALLBACK_MODELS
                .iter()
                .copied()
                .find(|model| first["model"] != *model)
                .unwrap();
            assert_eq!(provider.model(), expected);
            assert_eq!(second["instructions"], "system");
            assert!(!second["input"].to_string().contains("persistent_mode"));
            assert_ne!(second["reasoning"]["effort"], "disabled");
        } else {
            assert_eq!(second["model"], first["model"]);
            assert!(
                first["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["type"] == "clock")
            );
            assert!(
                second["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|tool| tool["type"] != "clock")
            );
            assert_eq!(second["reasoning"]["effort"], "max");
        }
    }
}

#[tokio::test]
async fn tenant_plan_fallback_never_overrides_pins_auth_or_stream_output() {
    let sse_error = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        "data: {\"type\":\"error\",\"error\":{\"message\":\"server_error model_not_in_account\"}}\n\n"
    );
    for (oauth, allow, status, body) in [
        (true, false, 400, PLAN_REJECTION),
        (false, true, 400, PLAN_REJECTION),
        (true, true, 401, PLAN_REJECTION),
        (true, true, 429, PLAN_REJECTION),
        (true, true, 503, PLAN_REJECTION),
        (
            true,
            true,
            400,
            "model_not_in_account: unable to verify access right now",
        ),
        (true, true, 200, sse_error),
    ] {
        let (endpoint, server) = mock(status, body.into()).await;
        let mut injected = spec(oauth);
        injected.allow_model_fallback = allow;
        injected.endpoint = Some(endpoint);
        let provider = TenantOpenAIProvider::new(injected).unwrap();
        let events: Vec<_> = provider
            .complete(&[], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(provider.model(), "gpt-tenant-future-model");
        assert_eq!(server.await.unwrap().1["model"], provider.model());
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    Ok(StreamEvent::ConnectionPhase {
                        phase: jcode_message_types::ConnectionPhase::SendingRequest
                    })
                ))
                .count(),
            1,
            "{events:?}"
        );
        assert!(events.iter().any(Result::is_err), "{events:?}");
        if status == 200 {
            assert!(events.iter().any(
                |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "partial")
            ));
        }
    }
}
