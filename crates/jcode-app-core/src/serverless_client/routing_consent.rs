//! Preserve the shared structured error so the local TUI owns failover consent.
use jcode_provider_core::{ProviderFailoverPrompt, parse_failover_prompt_message};

pub(super) fn from_response(body: &str) -> Option<ProviderFailoverPrompt> {
    // Modern gateways send the exact structured error. Older gateways may
    // prefix the error chain. Only recognize an intact first JSON line, never
    // interpret arbitrary error prose as approval to retry or change accounts.
    let body = body.trim();
    parse_failover_prompt_message(body).or_else(|| {
        let body = body.strip_prefix("turn execution or persistence failed: ")?;
        parse_failover_prompt_message(body)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_roundtrip_keeps_exact_account_and_model() {
        let prompt = ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Claude (work)".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI (personal)".into(),
            target_route: Some("openai-oauth@personal:gpt-future-2099".into()),
            reason: "429 Too Many Requests: temporary rate limit".into(),
            estimated_input_chars: 12345,
            estimated_input_tokens: 3456,
        };
        for body in [
            prompt.to_error_message(),
            format!(
                "turn execution or persistence failed: {}",
                prompt.to_error_message()
            ),
        ] {
            let recovered = from_response(&body).unwrap();
            assert_eq!(recovered, prompt);
            assert_eq!(
                parse_failover_prompt_message(&recovered.to_error_message()),
                Some(prompt.clone())
            );
        }
    }

    #[test]
    fn ordinary_failure_never_becomes_consent() {
        for body in [
            "429 switch to OpenAI",
            "{\"target_route\":\"openai-api:gpt\"}",
            "[jcode-provider-failover]{bad json}",
        ] {
            assert!(from_response(body).is_none());
        }
    }

    #[tokio::test]
    async fn http_turn_preserves_prompt_for_local_ui_without_retry() {
        let _runtime = crate::serverless_client::test_runtime();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let expected = ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Claude (work)".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI (personal)".into(),
            target_route: Some("openai-oauth@personal:gpt-future".into()),
            reason: "429 Too Many Requests".into(),
            estimated_input_chars: 32000,
            estimated_input_tokens: 8000,
        };
        let body = expected.to_error_message();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut bytes = [0; 4096];
                let n = socket.read(&mut bytes).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&bytes[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            socket.write_all(format!("HTTP/1.1 409 Conflict\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        });
        let error = super::super::send_turn(&url, "consent-test", "grant", "anthropic", "hello")
            .await
            .unwrap_err()
            .to_string();
        server.await.unwrap();
        assert_eq!(parse_failover_prompt_message(&error), Some(expected));
        assert!(!error.starts_with("turn failed"));
    }

    #[tokio::test]
    async fn gateway_prompt_reaches_local_ui_without_retry_or_wrapper() {
        let _runtime = crate::serverless_client::test_runtime();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let prompt = ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Claude (work)".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI (personal)".into(),
            target_route: Some("openai-oauth@personal:gpt-future".into()),
            reason: "429 temporary rate limit".into(),
            estimated_input_chars: 100,
            estimated_input_tokens: 25,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let body = prompt.to_error_message();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buffer[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            socket.write_all(format!("HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            // No second server response exists. Automatic cross-provider retry
            // would hang/fail instead of returning the shared prompt verbatim.
        });
        let error =
            super::super::send_turn(&url, "consent-test", "test-grant", "anthropic", "hello")
                .await
                .unwrap_err()
                .to_string();
        server.await.unwrap();
        assert_eq!(error, prompt.to_error_message());
        assert_eq!(parse_failover_prompt_message(&error), Some(prompt));
    }
}
