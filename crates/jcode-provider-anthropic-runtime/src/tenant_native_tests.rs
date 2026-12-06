//! Native Messages wire regressions for credential snapshots owned by tenants.
use super::*;
use futures::StreamExt;
use serde_json::Value;
use std::io::{Read, Write};
use std::time::Duration;

fn mock(
    status: &'static str,
    response: &'static str,
) -> (String, std::thread::JoinHandle<(String, Value)>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = Vec::new();
        let (headers, body) = loop {
            let mut chunk = [0; 8192];
            let n = socket.read(&mut chunk).unwrap();
            assert!(n > 0);
            bytes.extend_from_slice(&chunk[..n]);
            if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                if bytes.len() >= end + 4 + length {
                    break (
                        headers,
                        serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap(),
                    );
                }
            }
        };
        write!(socket, "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        (headers.to_ascii_lowercase(), body)
    });
    (endpoint, server)
}

fn spec(
    token: &str,
    oauth: bool,
    endpoint: Option<String>,
) -> jcode_base::provider::external::TenantNativeProviderSpec {
    jcode_base::provider::external::TenantNativeProviderSpec {
        model: "claude-future-tenant-model".into(),
        access_token: token.into(),
        oauth,
        account_id: oauth.then(|| format!("account-{token}")),
        endpoint,
    }
}

const RESPONSE: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-tenant\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-future-tenant-model\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"tenant reply\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
);

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn tenant_native_messages_isolate_credentials_and_preserve_images_tools() {
    let _lock = jcode_base::storage::lock_test_env();
    let env_before: Vec<_> = jcode_env::vars_os().collect();
    let (a_endpoint, a_server) = mock("200 OK", RESPONSE);
    let (b_endpoint, b_server) = mock("200 OK", RESPONSE);
    let a = AnthropicProvider::new_tenant(spec("tenant-a", true, Some(a_endpoint))).unwrap();
    let b = AnthropicProvider::new_tenant(spec("tenant-b", false, Some(b_endpoint))).unwrap();
    let messages = [
        Message::user_with_images("describe", vec![("image/png".into(), "aW1hZ2U=".into())]),
        serde_json::from_value(serde_json::json!({"role":"assistant","content":[{"type":"tool_use","id":"call_history","name":"tenant_tool","input":{"query":"prior"}}]})).unwrap(),
        Message::tool_result("call_history", "tenant-history-result", false),
    ];
    let tools = [ToolDefinition::new(
        "tenant_tool",
        "test",
        serde_json::json!({"type":"object","properties":{}}),
    )];
    futures::future::join_all([&a, &b].into_iter().map(|provider| async {
        let mut stream = provider
            .complete(&messages, &tools, "tenant system", None)
            .await
            .unwrap();
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let StreamEvent::TextDelta(delta) = event.unwrap() {
                text.push_str(&delta);
            }
        }
        assert_eq!(text, "tenant reply");
        assert_eq!(provider.model(), "claude-future-tenant-model");
    }))
    .await;
    let (a_headers, a_body) = a_server.join().unwrap();
    let (b_headers, b_body) = b_server.join().unwrap();
    assert!(a_headers.contains("authorization: bearer tenant-a"));
    assert!(!a_headers.contains("tenant-b"));
    assert!(b_headers.contains("x-api-key: tenant-b"));
    assert!(!b_headers.contains("authorization:"));
    for body in [a_body, b_body] {
        assert_eq!(body["model"], "claude-future-tenant-model");
        assert!(body["tools"].to_string().contains("tenant_tool"));
        assert!(body["messages"].to_string().contains("aW1hZ2U="));
        assert!(body["messages"].to_string().contains("image/png"));
        assert!(
            body["messages"]
                .to_string()
                .contains("tenant-history-result")
        );
        assert!(body["messages"].to_string().contains("call_history"));
    }
    assert_eq!(env_before, jcode_env::vars_os().collect::<Vec<_>>());
}

#[tokio::test]
async fn tenant_native_messages_rejection_never_refreshes_host_credentials() {
    let (endpoint, server) = mock(
        "401 Unauthorized",
        r#"{"type":"error","error":{"type":"authentication_error","message":"token expired"}}"#,
    );
    let provider =
        AnthropicProvider::new_tenant(spec("expired-tenant", true, Some(endpoint))).unwrap();
    let mut stream = provider
        .complete(&[Message::user("hello")], &[], "", None)
        .await
        .unwrap();
    let errors = tokio::time::timeout(Duration::from_secs(5), async {
        let mut errors = Vec::new();
        while let Some(event) = stream.next().await {
            if let Err(error) = event {
                errors.push(format!("{error:#}"));
            }
        }
        errors
    })
    .await
    .expect("rejected snapshot must not perform a host OAuth refresh");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("401"), "{errors:?}");
    let (headers, _) = server.join().unwrap();
    assert!(headers.contains("authorization: bearer expired-tenant"));
}

#[tokio::test]
async fn tenant_native_messages_fork_keeps_credential_and_future_model() {
    let (endpoint, server) = mock("200 OK", RESPONSE);
    let provider =
        AnthropicProvider::new_tenant(spec("fork-tenant", true, Some(endpoint))).unwrap();
    let fork = provider.fork();
    drop(provider);
    let mut stream = fork
        .complete(&[Message::user("hello")], &[], "", None)
        .await
        .unwrap();
    while let Some(event) = stream.next().await {
        event.unwrap();
    }
    assert_eq!(fork.model(), "claude-future-tenant-model");
    let (headers, body) = server.join().unwrap();
    assert!(headers.contains("authorization: bearer fork-tenant"));
    assert_eq!(body["model"], "claude-future-tenant-model");
}

#[test]
fn tenant_native_messages_reject_invalid_snapshots() {
    assert!(AnthropicProvider::new_tenant(spec("", false, None)).is_err());
    let mut empty_model = spec("key", false, None);
    empty_model.model.clear();
    assert!(AnthropicProvider::new_tenant(empty_model).is_err());
    assert!(
        AnthropicProvider::new_tenant(spec("key", false, Some("file:///etc/passwd".into())))
            .is_err()
    );
}
