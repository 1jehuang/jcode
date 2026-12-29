//! Wire regressions for `JCODE_ANTHROPIC_HEADERS` overriding built-in headers.
use super::*;
use std::io::{Read, Write};
use std::time::Duration;

const RESPONSE: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-h\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
);

/// Accept one Messages request and return its lowercased header block.
fn serve_one(listener: &std::net::TcpListener) -> String {
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 8192];
        let count = socket.read(&mut chunk).unwrap();
        assert!(count > 0, "request ended before complete body");
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]);
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            if bytes.len() >= end + 4 + length {
                let body = RESPONSE;
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                return headers.to_ascii_lowercase();
            }
        }
    }
}

#[tokio::test]
async fn configured_headers_override_builtin_auth_without_duplicates() {
    let _lock = jcode_base::storage::lock_test_env();
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => jcode_base::env::set_var(key, value),
                    None => jcode_base::env::remove_var(key),
                }
            }
        }
    }
    let keys = [
        "JCODE_HOME",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_ENV_FILE",
        "JCODE_RUNTIME_PROVIDER",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ACTIVE_PROVIDER",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
    ];
    let _environment = RestoreEnv(
        keys.into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect(),
    );
    for key in keys {
        jcode_base::env::remove_var(key);
    }
    let _home = tempfile::TempDir::new().unwrap();
    jcode_base::env::set_var("JCODE_HOME", _home.path());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || serve_one(&listener));

    // A configured x-api-key must replace the key loaded from the profile,
    // not append a second one. Same for anthropic-beta.
    jcode_base::env::set_var("JCODE_ANTHROPIC_API_BASE", &endpoint);
    jcode_base::env::set_var("JCODE_RUNTIME_PROVIDER", "claude-api");
    jcode_base::env::set_var("ANTHROPIC_API_KEY", "profile-key");
    jcode_base::env::set_var(
        "JCODE_ANTHROPIC_HEADERS",
        r#"{"x-api-key":"override-key","anthropic-beta":"custom-beta-list"}"#,
    );

    let mut provider = AnthropicProvider::new();
    provider.client = Client::builder().no_proxy().build().unwrap();
    let mut stream = provider
        .complete(&[Message::user("hello")], &[], "", None)
        .await
        .expect("local API-key chat request");
    while let Some(event) = stream.next().await {
        event.expect("local stream event");
    }
    let headers = server.join().unwrap();

    let key_lines: Vec<_> = headers
        .lines()
        .filter(|line| line.starts_with("x-api-key:"))
        .collect();
    assert_eq!(
        key_lines,
        vec!["x-api-key: override-key"],
        "configured x-api-key must replace, not duplicate, the built-in one"
    );
    assert!(
        !headers.contains("profile-key"),
        "the replaced credential must not ship alongside the configured one"
    );
    let beta_lines: Vec<_> = headers
        .lines()
        .filter(|line| line.starts_with("anthropic-beta:"))
        .collect();
    assert_eq!(
        beta_lines,
        vec!["anthropic-beta: custom-beta-list"],
        "configured anthropic-beta must remain the only beta header"
    );
    assert!(headers.contains("anthropic-version:"));
}
