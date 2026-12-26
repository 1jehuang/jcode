//! Typed pre-acceptance failures guide transport and tenant fallback.

use super::{WEBSOCKET_UPGRADE_REQUIRED_ERROR, WsError};
use jcode_provider_core::recovery::{error_body_stop, turn_stop};
use jcode_provider_core::retry_after::{RetryAfter, error_with_retry_after};

#[derive(Debug)]
pub(super) enum OpenAIStreamFailure {
    OpaqueWsRejection,
    FallbackToHttps(anyhow::Error),
    /// A tenant ChatGPT plan rejected the model before accepting the request.
    /// SSE errors, even those quoting the same message, never set this.
    TenantPlanRejected(anyhow::Error),
    Other(anyhow::Error),
}

impl OpenAIStreamFailure {
    /// A handshake error's Display contains only the HTTP status. Inspect the
    /// available body first, but never log it or expose it to the consumer.
    pub(super) fn websocket_connect(error: WsError) -> Self {
        if let WsError::Http(response) = &error {
            if let Some(body) = response.body()
                && let Some(stop) = error_body_stop(&String::from_utf8_lossy(body))
            {
                return Self::Other(anyhow::anyhow!(
                    "{} WebSocket handshake rejected ({})",
                    stop.marker(),
                    response.status()
                ));
            }
            if response.status() == WEBSOCKET_UPGRADE_REQUIRED_ERROR {
                return Self::FallbackToHttps(anyhow::anyhow!(
                    "Falling back from websockets to HTTPS transport"
                ));
            }
        }
        Self::FallbackToHttps(anyhow::anyhow!(
            "Failed to connect websocket stream: {error}"
        ))
    }

    /// Close reasons and plaintext proxy notices are control data, not
    /// assistant content. Preserve a stop without echoing the full frame.
    pub(super) fn websocket_control(detail: &str, fallback: &'static str) -> Self {
        match error_body_stop(detail) {
            Some(stop) => Self::Other(anyhow::Error::msg(stop.marker())),
            None => Self::FallbackToHttps(anyhow::Error::msg(fallback)),
        }
    }

    /// A retryable error event inside an accepted stream. The retry owner needs
    /// the same bounded hint as for HTTP failures.
    pub(super) fn stream_error(message: &str, retry_after_secs: Option<u64>) -> Self {
        Self::Other(error_with_retry_after(
            format!("Stream error: {message}"),
            retry_after_secs
                .map(std::time::Duration::from_secs)
                .map(RetryAfter::from_duration),
        ))
    }

    pub(super) fn permits_continuation_replay(message: &str) -> bool {
        let lower = message.to_ascii_lowercase();
        turn_stop(&lower).is_none()
            && (super::openai_stream_runtime::is_retryable_error(&lower)
                || lower.contains("previous_response_not_found")
                || lower.contains("no tool output found for function call"))
    }

    pub(super) fn detail(&self) -> String {
        match self {
            Self::Other(error) | Self::TenantPlanRejected(error) | Self::FallbackToHttps(error) => {
                format!("{error:#}")
            }
            Self::OpaqueWsRejection => "invalid_request_error: Invalid request".into(),
        }
    }

    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Other(error) | Self::TenantPlanRejected(error) | Self::FallbackToHttps(error) => {
                error
            }
            Self::OpaqueWsRejection => anyhow::anyhow!("invalid_request_error: Invalid request"),
        }
    }
}

impl From<anyhow::Error> for OpenAIStreamFailure {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_provider_core::recovery::TurnStop;
    use tokio_tungstenite::tungstenite::http::Response;

    #[test]
    fn handshake_stop_beats_upgrade_and_redacts_the_response() {
        let rejection = |status: u16, body: &str| {
            let response = Response::builder()
                .status(status)
                .body(Some(body.as_bytes().to_vec()))
                .unwrap();
            OpenAIStreamFailure::websocket_connect(WsError::Http(response))
        };
        for status in [426, 503] {
            let failure = rejection(
                status,
                r#"{"error":{"detail":"tool outcome unknown\u003a private receipt"}}"#,
            );
            assert!(matches!(failure, OpenAIStreamFailure::Other(_)));
            assert_eq!(turn_stop(&failure.detail()), Some(TurnStop::Unknown));
            assert!(!failure.detail().contains("private receipt"));
            assert!(matches!(
                rejection(status, "no websocket support"),
                OpenAIStreamFailure::FallbackToHttps(_)
            ));
        }
    }

    #[test]
    fn continuation_repair_does_not_override_terminal_cause() {
        for reason in [
            "previous_response_not_found",
            "No tool output found for function call call_test",
            "connection reset",
        ] {
            assert!(OpenAIStreamFailure::permits_continuation_replay(reason));
            let frame = serde_json::json!({"response":{"error":{"message":reason,"retry_after":2}},"error":{"detail":"hosted turn explicitly cancelled"}});
            let (message, hint) = jcode_provider_openai::stream::extract_error_with_retry(&frame);
            assert!(!OpenAIStreamFailure::permits_continuation_replay(&message));
            assert_eq!(hint, None);
        }
    }
}
