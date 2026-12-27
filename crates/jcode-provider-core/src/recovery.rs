//! Re-export the wire contract shared with the lightweight SDK.
mod hosted;
mod video;
pub use hosted::{HostedCause, hosted_cause, hosted_turn_status};
pub use video::PreviewUnavailable;

pub use jcode_tool_types::recovery::{
    CANCELLED, HOSTED_NO_REPLAY, HOSTED_RETRIES_EXHAUSTED, HOSTED_UNKNOWN, INFERENCE_NO_REPLAY,
    TurnStop, error_envelope_stop, turn_stop, turn_stop_lowercase,
};

/// The local serverless client has already waited for its own endpoint. Do not
/// let an outer retry or account switch start another wait for the same draft.
pub const SERVERLESS_RECONNECT_EXHAUSTED: &str = "Could not reconnect to the Jcode serverless runtime. Your message was not sent. Retry when connected.";

pub const SERVERLESS_UPLOAD_EXHAUSTED: &str =
    "Not sent. The upload timed out before work started. Retry when connected.";

/// Old daemons used a no-replay marker even for this pre-work refusal. Only
/// the complete receipt is conclusive, never a quoted error or a bare 408.
pub fn serverless_upload_exhausted(message: &str) -> bool {
    const LEGACY: &str = concat!(
        "hosted turn not replayable: 408 Request Timeout: body read timeout. ",
        "Your message did not fully reach the gateway, likely because the network connection dropped. ",
        "It was not resent, so send it again once you are back online."
    );
    matches!(message, SERVERLESS_UPLOAD_EXHAUSTED | LEGACY)
}

/// Exact, sanitized gateway reason for a provider rejecting the login when
/// the vault could not renew it. Not a retry or replay permission.
pub const HOSTED_LOGIN_REJECTED: &str = concat!(
    "The provider rejected this login and Jcode could not refresh it. ",
    "Sign in again with /login, or choose another account with /model."
);

/// Exact gateway diagnostics for vault admission, before any provider request.
/// The continuity client and terminal must agree with the gateway on these
/// strings. Neither one alone is evidence of an uncommitted turn.
pub const HOSTED_ACCOUNT_COOLDOWN: &str = concat!(
    "The selected serverless account is cooling down. ",
    "Check /account for limits and reset times, or choose another login with /model."
);
pub const HOSTED_POOL_UNAVAILABLE: &str = concat!(
    "None of the accounts enabled for automatic switching are available. ",
    "Check /account for usage and reset times, or select an account with /model."
);

/// Inspect an error envelope before a transport drops fields or formats a
/// status. JSON allows any character in the marker to be Unicode-escaped.
/// Do not use this on successful responses, tool arguments or text deltas.
pub fn error_body_stop(body: &str) -> Option<TurnStop> {
    if body.contains(r"\u")
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
    {
        return turn_stop(&value.to_string());
    }
    turn_stop(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{failover, retry_after, transport};
    use jcode_tool_types::UnknownToolOutcome;
    use std::time::Duration;

    #[test]
    fn structured_causes_ignore_echoed_output_and_tool_arguments() {
        let mut frame = serde_json::json!({
            "error": {"message":"503", "arguments":{"message":HOSTED_UNKNOWN}},
            "response":{"output":[{"message":CANCELLED}]},
            "input":[{"error":HOSTED_NO_REPLAY}]
        });
        assert_eq!(error_envelope_stop(&frame), None);
        frame["response"]["status_message"] = CANCELLED.into();
        assert_eq!(error_envelope_stop(&frame), Some(TurnStop::Cancelled));
        frame["details"] = serde_json::json!([{"cause": UnknownToolOutcome::MARKER}]);
        assert_eq!(error_envelope_stop(&frame), Some(TurnStop::Unknown));
    }

    #[test]
    fn decoded_uncertainty_precedes_outer_stop_and_retry_status() {
        let body = r#"{"error":{"message":"hosted turn explicitly cancelled","cause":"tool outcome unknown\u003a 503"}}"#;
        assert_eq!(error_body_stop(body), Some(TurnStop::Unknown));
        assert_eq!(error_body_stop("503 service unavailable"), None);
    }

    #[test]
    fn terminal_causes_are_not_provider_failures_even_inside_http_errors() {
        for (marker, stop) in [
            (UnknownToolOutcome::MARKER, TurnStop::Unknown),
            (HOSTED_UNKNOWN, TurnStop::Unknown),
            (INFERENCE_NO_REPLAY, TurnStop::CommittedWork),
            (HOSTED_NO_REPLAY, TurnStop::CommittedWork),
            (HOSTED_RETRIES_EXHAUSTED, TurnStop::RetryBudget),
            (CANCELLED, TurnStop::Cancelled),
        ] {
            assert_eq!(turn_stop(stop.marker()), Some(stop));
            let message = format!(
                "OpenAI API error 503: connection reset: {} 401 unauthorized",
                marker.to_uppercase()
            );
            assert_eq!(turn_stop(&message), Some(stop));
            assert!(!transport::is_transient_provider_error(&message));
            assert!(!transport::is_transient_transport_error(&message));
            assert!(!transport::should_refresh_oauth(401, &message));
            assert!(!crate::error_looks_like_credential_failure(&message));
            for reason in [
                "429 Too Many Requests",
                "prompt is too long",
                "quota exhausted",
            ] {
                let failure = format!("{marker} {reason}");
                assert!(!failover::classify_failover_error_message(&failure).should_failover());
                assert!(!failover::is_definitive_usage_exhaustion(&failure));
                assert!(!retry_after::should_retry_recoverable_rate_limit(
                    &failure,
                    Some(Duration::from_secs(1)),
                    true
                ));
            }
            let hint = retry_after::RetryAfter::from_duration(Duration::from_secs(1));
            let error =
                retry_after::error_with_retry_after("429 Too Many Requests".into(), Some(hint));
            assert!(retry_after::retry_after_from_error(&error).is_some());
            assert!(retry_after::retry_after_from_error(&error.context(marker)).is_none());
        }
    }

    #[test]
    fn terminal_errors_do_not_authorize_switches_via_first_line_consent() {
        let mut prompt = crate::ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Claude".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI".into(),
            target_route: None,
            reason: "429 Too Many Requests".into(),
            estimated_input_chars: 80,
            estimated_input_tokens: 20,
        };
        let ordinary = prompt.to_error_message();
        assert_eq!(
            crate::parse_failover_prompt_message(&ordinary),
            Some(prompt.clone())
        );
        assert!(
            crate::parse_failover_prompt_message(&format!("{ordinary}\n{CANCELLED}")).is_none()
        );
        prompt.reason = format!("{HOSTED_UNKNOWN} 429");
        let escaped = prompt
            .to_error_message()
            .replace("unknown:", r"unknown\u003a");
        assert!(crate::parse_failover_prompt_message(&escaped).is_none());
    }

    #[test]
    fn legacy_conflicts_require_the_specific_gateway_error_and_uncertainty_wins() {
        assert_eq!(
            turn_stop(
                "turn failed (409 Conflict): turn execution or persistence failed: turn explicitly cancelled"
            ),
            Some(TurnStop::Cancelled)
        );
        assert_eq!(
            turn_stop("turn failed (409 Conflict): session already has an active turn"),
            Some(TurnStop::Unknown)
        );
        assert_eq!(
            turn_stop("turn failed (409 Conflict): selected serverless account is cooling down"),
            None
        );
        assert_eq!(
            turn_stop(&format!(
                "{HOSTED_NO_REPLAY} {CANCELLED} {} missing receipt",
                UnknownToolOutcome::MARKER
            )),
            Some(TurnStop::Unknown)
        );
    }
}
