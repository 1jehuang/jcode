//! Shared transport-level error classification for provider runtimes.
//!
//! Every provider (Anthropic, OpenAI, Gemini, Cursor, ...) needs to decide
//! whether a request failure is a transient transport fault worth retrying on
//! a fresh connection, or a real error to surface. Keeping the classifier here
//! ensures all providers recognize the same fault vocabulary.

use anyhow::Result;
use std::time::Duration;

/// Default total attempts (including the initial request) for native providers.
pub const MAX_ATTEMPTS: u32 = 3;
pub const RETRY_BASE_DELAY_MS: u64 = 1000;

/// Only the tenant Responses transport can attest to a clean HTTP EOF
/// during a draft. Its display text is diagnostic, never replay permission.
#[derive(Debug)]
pub struct TenantOpenAIHttpsEof;

impl std::fmt::Display for TenantOpenAIHttpsEof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenAI HTTPS stream ended before message completion marker")
    }
}

impl std::error::Error for TenantOpenAIHttpsEof {}

/// Shared by the local Bedrock adapter and gateways serving older workers.
pub const BEDROCK_CREDENTIALS_NOT_LOADED: &str = "AWS credentials were not found. Check the AWS profile or renew SSO on the device running Jcode. For a Bedrock API key, run /login bedrock.";

/// The SDK displays only `dispatch failure`. Match its credential source in
/// the debug chain, not a connector failure or a quote in a service response.
pub fn bedrock_credentials_not_loaded(raw: &str) -> bool {
    raw.starts_with("DispatchFailure(DispatchFailure { source: ConnectorError { kind: Other(None), source: CredentialsNotLoaded(CredentialsNotLoaded {")
}

const REJECTED_GRANTS: &[&str] = &[
    "invalid_grant",
    "invalid_refresh_token",
    "refresh_token_invalidated",
    "refresh_token_expired",
    "refresh_token_reused",
    "unauthorized_client",
];

/// Exact control field, unlike the free-form diagnostics from legacy workers.
pub fn rejected_oauth_grant_code(code: &str) -> Option<&'static str> {
    REJECTED_GRANTS.iter().copied().find(|&known| known == code)
}

/// Only return fixed labels, never provider text. A proxy or availability
/// error is not evidence that the user's refresh token is unusable.
pub fn oauth_refresh_rejection(status: u16, body: &[u8]) -> Option<&'static str> {
    if !matches!(status, 400 | 401 | 403) {
        return None;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        // Malformed gateway responses cannot establish a permanent rejection.
        return None;
    };
    let error = &value["error"];
    let code = if error.is_object() {
        &error["code"]
    } else {
        error
    };
    if !code.is_null() {
        // Even a non-grant code is authoritative. An invalid_scope or
        // availability diagnostic can mention a revoked token in passing.
        return rejected_oauth_grant_code(code.as_str()?);
    }
    // Some endpoint variants return only the description, not a code.
    let message = error["message"]
        .as_str()
        .or_else(|| value["error_description"].as_str())?
        .to_ascii_lowercase();
    if message.contains("refresh token has already been used") {
        Some("refresh_token_reused")
    } else if message.contains("your session has ended")
        || message.contains("invalid refresh token")
        || message.contains("refresh token not found")
        || message.contains("token has been revoked")
    {
        Some("refresh_token_invalidated")
    } else {
        None
    }
}

/// Used for older workers' errors as well as the fixed labels above.
pub fn has_rejected_oauth_grant(lower: &str) -> bool {
    REJECTED_GRANTS.iter().any(|code| lower.contains(code))
        || lower.contains("refresh token has already been used")
}

/// Shared by local streams and tenant preflight. For native HTTP errors the
/// status takes precedence over arbitrary text quoted in the response body.
pub fn native_http_status(message: &str) -> Option<u16> {
    let prefix = ["openai api error ", "anthropic api error ("]
        .into_iter()
        .find(|prefix| {
            message
                .get(..prefix.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        })?;
    let token = message[prefix.len()..].split([' ', ':', ')']).next()?;
    match reqwest::StatusCode::from_bytes(token.as_bytes()) {
        Ok(status) => Some(status.as_u16()),
        Err(_) => None,
    }
}

/// Some providers signal expired OAuth credentials as a 403. Do not refresh
/// for an ordinary model access denial, or a 4xx body quoting a different code.
pub fn should_refresh_oauth(status: u16, body: &str) -> bool {
    if crate::recovery::turn_stop(body).is_some() {
        return false;
    }
    if status == 401 {
        return true;
    }
    if status != 403 {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    [
        "token expired",
        "expired token",
        "token has expired",
        "token is expired",
        "invalid token",
        "invalid_token",
        "token_expired",
        "unauthorized",
        "authentication_error",
        "invalid_grant",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

pub fn is_transient_provider_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    if crate::recovery::turn_stop_lowercase(&lower).is_some() {
        return false;
    }
    if let Some(status) = native_http_status(message) {
        return matches!(status, 408 | 500 | 502 | 503 | 504 | 529);
    }
    transient_transport_fault(&lower)
        || lower.contains("stream disconnected before completion")
        || lower.contains("ended before message completion marker")
        || lower.contains("upstream connect error or disconnect/reset before headers")
        || lower.contains("500 internal server error")
        || lower.contains("502 bad gateway")
        || lower.contains("503 service unavailable")
        || lower.contains("504 gateway timeout")
        || lower.contains("overloaded")
        || lower.contains("api_error")
        || lower.contains("internal server error")
        || lower.contains("server_error")
}

/// Send a request while bounding the wait for response headers.
///
/// Reqwest's `send` future covers connection establishment and the wait for
/// response headers, but streaming body reads happen after it resolves. Provider
/// stream loops apply their own idle timeout to those body reads, so using the
/// same budget here closes the zero-response-bytes gap without imposing an
/// overall deadline on a legitimately long stream.
pub async fn send_with_initial_response_timeout(
    request: reqwest::RequestBuilder,
    timeout: Duration,
) -> Result<reqwest::Response> {
    match tokio::time::timeout(timeout, request.send()).await {
        Ok(response) => Ok(response?),
        Err(_) => anyhow::bail!(
            "Initial response timeout: no response headers received within {timeout:?}"
        ),
    }
}

/// Whether an error message describes a transient transport-level fault
/// (connection reset, DNS hiccup, TLS teardown, HTTP/2 stream error, ...)
/// that is likely to succeed on retry with a fresh connection.
pub fn is_transient_transport_error(error_str: &str) -> bool {
    let lower = error_str.to_ascii_lowercase();
    crate::recovery::turn_stop_lowercase(&lower).is_none() && transient_transport_fault(&lower)
}

fn transient_transport_fault(lower: &str) -> bool {
    lower.contains("connection reset")
        || lower.contains("connection closed")
        || lower.contains("connection refused")
        || lower.contains("connection aborted")
        || lower.contains("broken pipe")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("operation timed out")
        || lower.contains("error decoding")
        || lower.contains("error reading")
        || lower.contains("unexpected eof")
        // rustls reports an abrupt TCP close mid-stream as "peer closed
        // connection without sending TLS close_notify" (its docs URL spells
        // it "unexpected-eof", which the space-separated marker above does
        // not match).
        || lower.contains("close_notify")
        || lower.contains("peer closed connection")
        || lower.contains("tls handshake eof")
        // reqwest/hyper wrap connect-phase failures as "client error
        // (Connect)" and connection-level faults as "connection error: ...".
        || lower.contains("client error (connect)")
        || lower.contains("connection error")
        // hyper h1: connection closed while a response was still incomplete.
        || lower.contains("incomplete message")
        || lower.contains("request or response body error")
        || lower.contains("badrecordmac")
        || lower.contains("bad_record_mac")
        || lower.contains("fatal alert: badrecordmac")
        || lower.contains("fatal alert: bad_record_mac")
        || lower.contains("received fatal alert: badrecordmac")
        || lower.contains("received fatal alert: bad_record_mac")
        || lower.contains("decryption failed or bad record mac")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("failed to lookup address information")
        || lower.contains("dns error")
        || lower.contains("name or service not known")
        || lower.contains("no route to host")
        || lower.contains("network is unreachable")
        || lower.contains("host is unreachable")
        // HTTP/2 transport faults on reused/multiplexed connections. These are
        // transient: a fresh connection on retry typically succeeds. Seen as
        // "http2 error: stream error received: unspecific protocol error detected"
        // or RST_STREAM / GOAWAY frames from the server or an intermediary.
        || lower.contains("http2 error")
        || lower.contains("stream error")
        || lower.contains("stream_read_error")
        || lower.contains("protocol error")
        || lower.contains("refused_stream")
        || lower.contains("refused stream")
        || lower.contains("enhance_your_calm")
        || lower.contains("goaway")
        || lower.contains("go away")
        || lower.contains("sendrequest")
}

#[cfg(test)]
mod tests {
    use super::{is_transient_transport_error, send_with_initial_response_timeout};
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn oauth_rejection_requires_a_grant_error_not_a_transient_or_quoted_code() {
        use super::oauth_refresh_rejection;
        let reused = br#"{"error":{"code":"refresh_token_reused","message":"private"}}"#;
        assert_eq!(
            oauth_refresh_rejection(401, reused),
            Some("refresh_token_reused")
        );
        for status in [408, 429, 500, 502, 503] {
            assert_eq!(oauth_refresh_rejection(status, reused), None);
        }
        for code in super::REJECTED_GRANTS {
            let body = serde_json::json!({"error":code}).to_string();
            assert_eq!(oauth_refresh_rejection(400, body.as_bytes()), Some(*code));
            assert!(super::has_rejected_oauth_grant(code));
        }
        assert_eq!(oauth_refresh_rejection(400, br#"{"error":{"message":"Your refresh token has already been used to generate a new access token."}}"#), Some("refresh_token_reused"));
        assert_eq!(
            oauth_refresh_rejection(401, br#"{"error_description":"Invalid refresh token"}"#),
            Some("refresh_token_invalidated")
        );
        assert_eq!(
            oauth_refresh_rejection(
                401,
                br#"{"error":{"code":null,"message":"Your session has ended."}}"#
            ),
            Some("refresh_token_invalidated")
        );
        for body in [
            r#"{"error":"invalid_scope","error_description":"Invalid scope, not an invalid refresh token"}"#,
            r#"{"error":{"code":"temporarily_unavailable","message":"Cannot check whether token has been revoked"}}"#,
            r#"{"error":{"code":503,"message":"Cannot check whether token has been revoked"}}"#,
        ] {
            assert_eq!(oauth_refresh_rejection(400, body.as_bytes()), None);
        }
        assert_eq!(
            oauth_refresh_rejection(401, br#"{"error":{"message":"quoted invalid_grant"}}"#),
            None
        );
        assert_eq!(oauth_refresh_rejection(400, b"malformed body"), None);
    }

    #[tokio::test]
    async fn accepted_request_without_response_headers_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind blackhole server");
        let address = listener.local_addr().expect("read blackhole address");
        let (request_seen_tx, request_seen_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("set request read timeout");
            let mut request = [0_u8; 4096];
            let bytes_read = stream.read(&mut request).expect("read request");
            assert!(bytes_read > 0, "client should send request bytes");
            request_seen_tx.send(()).expect("report request received");

            // Keep the socket open without sending status or response headers.
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        });

        let request = reqwest::Client::new()
            .post(format!("http://{address}/chat/completions"))
            .body("{}");
        let timeout = Duration::from_millis(250);
        let started = Instant::now();
        let error = send_with_initial_response_timeout(request, timeout)
            .await
            .expect_err("blackholed response should time out");

        assert!(
            error.to_string().contains("Initial response timeout"),
            "unexpected error: {error:#}"
        );
        assert!(
            is_transient_transport_error(&error.to_string()),
            "initial response timeouts must enter provider retry machinery"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "initial response wait exceeded its timeout"
        );
        request_seen_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("server should receive the request before the timeout");

        let _ = release_tx.send(());
        server.join().expect("blackhole server should exit");
    }

    #[test]
    fn oauth_refresh_is_not_a_model_permission_or_quota_retry() {
        assert!(super::should_refresh_oauth(401, ""));
        for body in [
            "OAuth token has expired",
            "invalid_token",
            "authentication_error",
        ] {
            assert!(super::should_refresh_oauth(403, body));
            assert!(!super::should_refresh_oauth(429, body));
        }
        for body in [
            "not allowed for this model",
            "token limit exceeded",
            "plan expired",
        ] {
            assert!(!super::should_refresh_oauth(403, body));
        }
    }

    #[test]
    fn native_status_beats_untrusted_response_text() {
        for message in [
            "OpenAI API error +401: denied",
            "Anthropic API error (0429): invalid",
            "OpenAI API error 50: invalid",
            "OpenAI API error 503x: invalid",
            "OpenAI API error 🕒: invalid",
            "proxy: OpenAI API error 503: quoted",
        ] {
            assert_eq!(super::native_http_status(message), None, "{message}");
        }
        for message in [
            "stream disconnected before completion",
            "stream ended before message completion marker",
            "upstream connect error or disconnect/reset before headers",
            "OpenAI API error 503 Service Unavailable: upstream connect error",
            "anthropic api error (529 <unknown status code>): overloaded",
            "OpenAI API error 502: quoted 401 unauthorized",
            "connection reset by peer",
        ] {
            assert!(super::is_transient_provider_error(message), "{message}");
        }
        for message in [
            "OpenAI API error 400 Bad Request: invalid timeout",
            "Anthropic API error (401 Unauthorized): connection reset",
            "OpenAI API error 429: overloaded",
        ] {
            assert!(!super::is_transient_provider_error(message), "{message}");
        }
    }

    #[test]
    fn http2_stream_protocol_error_is_transient() {
        // Exact shape reqwest/h2 surfaces for a reset on a reused HTTP/2 connection.
        let msg = "error sending request for url (https://api.anthropic.com/v1/messages): \
                   client error (SendRequest): http2 error: stream error received: \
                   unspecific protocol error detected";
        assert!(is_transient_transport_error(msg));
    }

    #[test]
    fn http2_goaway_and_refused_stream_are_transient() {
        assert!(is_transient_transport_error("http2 error: GOAWAY received"));
        assert!(is_transient_transport_error("stream error: REFUSED_STREAM"));
    }

    #[test]
    fn auth_errors_are_not_transient() {
        assert!(!is_transient_transport_error("401 unauthorized"));
        assert!(!is_transient_transport_error("invalid x-api-key"));
    }

    /// Real transport-error shapes harvested from ~/.jcode/logs.
    #[test]
    fn real_world_transport_errors_are_transient() {
        let real_errors = [
            "client error (Connect): dns error: failed to lookup address information: \
             Name or service not known",
            "client error (SendRequest): http2 error: keep-alive timed out: operation timed out",
            "client error (SendRequest): connection error: peer closed connection without \
             sending TLS close_notify: https://docs.rs/rustls/latest/rustls/manual/_03_howto/index.html#unexpected-eof",
            "client error (Connect): operation timed out",
            "client error (SendRequest): connection error: timed out",
            "client error (Connect): tls handshake eof",
            "error decoding response body: request or response body error: operation timed out",
        ];
        for error in real_errors {
            assert!(
                is_transient_transport_error(error),
                "should be transient: {error}"
            );
        }
    }

    /// OpenAI-compatible stream failure with structured upstream_error payload.
    /// Regression test for issue #885: stream_read_error should be retried.
    #[test]
    fn openai_compatible_stream_read_error_is_transient() {
        // Formatted output from extract_error_with_retry when receiving:
        // { "type": "error", "error": { "type": "upstream_error", "code": "stream_read_error" } }
        assert!(is_transient_transport_error(
            "upstream_error: stream_read_error"
        ));
        // Also test the identifier in isolation (case-insensitive)
        assert!(is_transient_transport_error("stream_read_error"));
    }
}
