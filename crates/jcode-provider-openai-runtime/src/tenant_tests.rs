use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn spec(oauth: bool) -> TenantNativeProviderSpec {
    TenantNativeProviderSpec {
        model: "gpt-tenant-future-model".to_owned(),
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
    let task = tokio::spawn(async move {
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
    });
    (endpoint, task)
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
