use super::*;
use jcode_base::provider::external::TenantNativeProviderSpec;
use std::io::{Read, Write};

fn spec(token: &str, oauth: bool, endpoint: Option<String>) -> TenantNativeProviderSpec {
    TenantNativeProviderSpec {
        access_token: token.into(),
        oauth,
        model: "claude-future-tenant-model".into(),
        account_id: Some("tenant-account".into()),
        endpoint,
    }
}

fn serve_once(
    status: &str,
    body: &str,
    content_type: &str,
) -> (String, std::thread::JoinHandle<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let status = status.to_owned();
    let body = body.to_owned();
    let content_type = content_type.to_owned();
    let task = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let n = socket.read(&mut chunk).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&chunk[..n]);
            if let Some(pos) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..pos]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                if bytes.len() >= pos + 4 + length {
                    break;
                }
            }
        }
        write!(socket, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8(bytes).unwrap()
    });
    (endpoint, task)
}

const SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-future-tenant-model\",\"usage\":{\"input_tokens\":17}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call-1\",\"name\":\"Bash\",\"input\":{}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"pwd\\\"}\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

#[tokio::test]
async fn tenant_native_wire_preserves_images_tools_stream_and_token_isolation() {
    let mut tasks = Vec::new();
    for (token, oauth) in [("tenant-oauth", true), ("tenant-api", false)] {
        let (endpoint, server) = serve_once("200 OK", SSE, "text/event-stream");
        tasks.push(tokio::spawn(async move {
            let provider =
                AnthropicProvider::new_tenant(spec(token, oauth, Some(endpoint))).unwrap();
            assert!(provider.oauth_account_scope().pin().is_none());
            assert_eq!(provider.active_oauth_account_email(), None);
            provider.prefetch_models().await.unwrap();
            let messages = [Message::user_with_images(
                "inspect",
                vec![("image/png".into(), "aGVsbG8=".into())],
            )];
            let tools = [ToolDefinition {
                name: "bash".into(),
                description: "Run a command".into(),
                input_schema: json!({"type":"object", "properties":{"command":{"type":"string"}}}),
                defer_loading: false,
            }];
            let mut stream = provider
                .complete(&messages, &tools, "tenant system", None)
                .await
                .unwrap();
            let mut events = Vec::new();
            while let Some(event) = stream.next().await {
                events.push(event.unwrap());
            }
            assert!(events.iter().any(
                |event| matches!(event, StreamEvent::ToolUseStart { id, .. } if id == "call-1")
            ));
            assert!(events.iter().any(
                |event| matches!(event, StreamEvent::ToolInputDelta(input) if input.contains("pwd"))
            ));
            assert!(events.iter().any(|event| matches!(
                event,
                StreamEvent::TokenUsage {
                    input_tokens: Some(17),
                    output_tokens: Some(9),
                    ..
                }
            )));
            let wire = server.join().unwrap();
            let (headers, payload) = wire.split_once("\r\n\r\n").unwrap();
            assert!(headers.contains(token));
            assert!(!headers.contains(if oauth { "tenant-api" } else { "tenant-oauth" }));
            let payload: Value = serde_json::from_str(payload).unwrap();
            assert_eq!(payload["model"], "claude-future-tenant-model");
            assert_eq!(payload["stream"], true);
            assert!(payload["messages"].to_string().contains("aGVsbG8="));
            assert_eq!(payload["tools"][0]["name"], "bash");
            if oauth {
                assert!(
                    payload["metadata"]["user_id"]
                        .as_str()
                        .unwrap()
                        .contains("tenant-account")
                );
            }
            assert!(provider.set_oauth_account(Some("host-account")).is_err());
            assert!(
                provider
                    .set_credential_mode(AnthropicCredentialMode::Auto)
                    .is_err()
            );
            provider.set_model("claude-another-future-model").unwrap();
            assert_eq!(provider.model(), "claude-another-future-model");
            provider.invalidate_credentials().await;
            assert_eq!(
                provider.get_access_token().await.unwrap(),
                (token.into(), oauth)
            );
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn tenant_rejected_oauth_never_attempts_host_refresh() {
    let (endpoint, server) = serve_once(
        "401 Unauthorized",
        "{\"error\":{\"type\":\"authentication_error\",\"message\":\"invalid token\"}}",
        "application/json",
    );
    let provider =
        AnthropicProvider::new_tenant(spec("tenant-rejected", true, Some(endpoint))).unwrap();
    let mut stream = provider
        .complete(&[Message::user("hello")], &[], "", None)
        .await
        .unwrap();
    let mut error = None;
    while let Some(event) = stream.next().await {
        if let Err(err) = event {
            error = Some(err);
        }
    }
    assert!(error.unwrap().to_string().contains("401"));
    assert!(provider.credentials.read().await.is_none());
    assert!(server.join().unwrap().contains("tenant-rejected"));
}

#[test]
fn tenant_native_rejects_empty_credentials_and_non_http_endpoints() {
    assert!(AnthropicProvider::new_tenant(spec("", false, None)).is_err());
    assert!(
        AnthropicProvider::new_tenant(spec("secret", true, Some("file:///etc/passwd".into())))
            .is_err()
    );
}

#[test]
fn tenant_native_scope_cannot_bind_or_restore_local_accounts() {
    let provider = AnthropicProvider::new_tenant(spec("tenant-only", true, None)).unwrap();
    let pin = jcode_provider_core::AccountPin::new("host-account", None);
    assert!(provider.set_oauth_account(None).is_err());
    assert!(
        provider
            .set_oauth_account_pin(&pin)
            .unwrap_err()
            .to_string()
            .contains("vault-managed")
    );
    assert!(
        provider
            .restore_account_pin(jcode_provider_core::AccountProviderKind::Claude, &pin)
            .unwrap_err()
            .to_string()
            .contains("vault-managed")
    );
    assert!(provider.oauth_account_scope().pin().is_none());
}
