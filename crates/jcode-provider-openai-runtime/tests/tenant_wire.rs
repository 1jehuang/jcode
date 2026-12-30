//! Wire-level tenant isolation regression tests. No external services or credentials.
use futures::StreamExt;
use jcode_base::provider::external::TenantNativeProviderSpec;
use jcode_message_types::{Message, StreamEvent, ToolDefinition};
use jcode_provider_core::Provider;
use jcode_provider_openai_runtime::TenantOpenAIProvider;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn fixture() -> (String, tokio::task::JoinHandle<(String, Value)>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/responses", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let (headers, body_start, length) = loop {
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            assert!(read > 0, "client closed before request completed");
            request.extend_from_slice(&chunk[..read]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8(request[..end].to_vec()).unwrap();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                break (headers, end + 4, length);
            }
        };
        while request.len() < body_start + length {
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            request.extend_from_slice(&chunk[..read]);
        }
        let body = serde_json::from_slice(&request[body_start..body_start + length]).unwrap();
        let events = [
            json!({"type":"response.output_text.delta","delta":"tenant 日本語"}),
            json!({"type":"response.completed","response":{"id":"resp_tenant","model":"gpt-future-tenant","status":"completed","output":[],"usage":{"input_tokens":9,"output_tokens":3}}}),
        ].into_iter().map(|event| format!("data: {event}\n\n")).collect::<String>();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", events.len(), events).as_bytes()).await.unwrap();
        (headers, body)
    });
    (endpoint, task)
}

async fn turn(token: &str, account: Option<&str>) -> (String, Value) {
    let (endpoint, wire) = fixture().await;
    let provider = TenantOpenAIProvider::new(TenantNativeProviderSpec {
        model: "gpt-future-tenant".into(),
        allow_model_fallback: false,
        fallbacks: Default::default(),
        access_token: token.into(),
        oauth: account.is_some(),
        account_id: account.map(str::to_owned),
        endpoint: Some(endpoint),
    })
    .unwrap();
    assert_eq!(provider.model(), "gpt-future-tenant");
    assert!(
        provider
            .set_oauth_account(Some("host-account-must-not-load"))
            .is_err()
    );
    let messages = [Message::user_with_images(
        "describe",
        vec![("image/png".into(), "aW1hZ2U=".into())],
    )];
    let tools = [ToolDefinition::new(
        "tenant_lookup",
        "lookup",
        json!({"type":"object","properties":{"key":{"type":"string"}}}),
    )];
    // The gateway supplies an opaque, already scoped session key, never a login.
    provider.set_session_id("test-cache-session");
    let fork = provider.fork();
    provider.set_session_id("different-session");
    let mut stream = fork
        .complete(&messages, &tools, "tenant-specific system", None)
        .await
        .unwrap();
    let mut text = String::new();
    let mut ended = false;
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::MessageEnd { .. } => ended = true,
            _ => {}
        }
    }
    assert_eq!(text, "tenant 日本語");
    assert!(ended, "native terminal stream event was lost");
    let (headers, body) = wire.await.unwrap();
    assert_eq!(body["model"], "gpt-future-tenant");
    assert_eq!(body["stream"], true);
    assert_eq!(body["prompt_cache_key"], "test-cache-session");
    let session_header = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("session-id")
            .then(|| value.trim())
    });
    assert_eq!(session_header, account.map(|_| "test-cache-session"));
    assert_eq!(body["instructions"], "tenant-specific system");
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "tenant_lookup")
    );
    assert!(
        body["input"]
            .to_string()
            .contains("data:image/png;base64,aW1hZ2U=")
    );
    (headers, body)
}

#[tokio::test]
async fn concurrent_tenants_keep_tokens_accounts_images_and_tools_isolated() {
    let (api, oauth) = tokio::join!(
        turn("tenant-api-key", None),
        turn("tenant-oauth-token", Some("tenant-account"))
    );
    assert!(
        api.0
            .to_lowercase()
            .contains("authorization: bearer tenant-api-key")
    );
    assert!(!api.0.contains("tenant-oauth-token"));
    assert!(!api.0.to_lowercase().contains("chatgpt-account-id:"));
    assert!(
        oauth
            .0
            .to_lowercase()
            .contains("authorization: bearer tenant-oauth-token")
    );
    assert!(
        oauth
            .0
            .to_lowercase()
            .contains("chatgpt-account-id: tenant-account")
    );
    assert!(!oauth.0.contains("tenant-api-key"));
}
