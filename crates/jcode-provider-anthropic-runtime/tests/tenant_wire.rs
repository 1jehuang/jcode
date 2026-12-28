//! Native Messages transport must keep concurrent tenant credentials isolated.
use futures::StreamExt;
use jcode_base::provider::external::TenantNativeProviderSpec;
use jcode_message_types::{Message, StreamEvent, ToolDefinition};
use jcode_provider_anthropic_runtime::AnthropicProvider;
use jcode_provider_core::Provider;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn fixture() -> (String, tokio::task::JoinHandle<(String, Value)>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/messages", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let (headers, start, length) = loop {
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            assert!(read > 0);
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
        while request.len() < start + length {
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            request.extend_from_slice(&chunk[..read]);
        }
        let body = serde_json::from_slice(&request[start..start + length]).unwrap();
        let events = [
            ("message_start", json!({"type":"message_start","message":{"id":"msg_tenant","model":"claude-future-tenant","usage":{"input_tokens":7,"output_tokens":0}}})),
            ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"tenant 日本語"}})),
            ("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}})),
            ("message_stop", json!({"type":"message_stop"})),
        ].into_iter().map(|(kind, event)| format!("event: {kind}\ndata: {event}\n\n")).collect::<String>();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", events.len(), events).as_bytes()).await.unwrap();
        (headers, body)
    });
    (endpoint, task)
}

async fn turn(token: &str, oauth: bool) -> (String, Value) {
    let (endpoint, wire) = fixture().await;
    let provider = AnthropicProvider::new_tenant(TenantNativeProviderSpec {
        model: "claude-future-tenant".into(),
        allow_model_fallback: false,
        fallbacks: Default::default(),
        access_token: token.into(),
        oauth,
        account_id: Some("tenant-account".into()),
        endpoint: Some(endpoint),
    })
    .unwrap();
    assert_eq!(provider.model(), "claude-future-tenant");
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
    let mut stream = provider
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
    assert!(ended);
    let (headers, body) = wire.await.unwrap();
    assert_eq!(body["model"], "claude-future-tenant");
    assert_eq!(body["stream"], true);
    assert!(
        body["system"]
            .to_string()
            .contains("tenant-specific system")
    );
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "tenant_lookup")
    );
    assert!(body["messages"].to_string().contains("aW1hZ2U="));
    assert!(body["messages"].to_string().contains("image/png"));
    (headers, body)
}

#[tokio::test]
async fn concurrent_tenants_keep_native_messages_tools_images_and_oauth_isolated() {
    let (api, oauth) = tokio::join!(
        turn("tenant-api-key", false),
        turn("tenant-oauth-token", true)
    );
    assert!(api.0.to_lowercase().contains("x-api-key: tenant-api-key"));
    assert!(!api.0.contains("tenant-oauth-token"));
    assert!(!api.0.to_lowercase().contains("authorization:"));
    assert!(
        oauth
            .0
            .to_lowercase()
            .contains("authorization: bearer tenant-oauth-token")
    );
    assert!(!oauth.0.to_lowercase().contains("x-api-key:"));
    assert!(!oauth.0.contains("tenant-api-key"));
    assert!(
        oauth.1["metadata"]["user_id"]
            .as_str()
            .unwrap()
            .contains("tenant-account")
    );
}
