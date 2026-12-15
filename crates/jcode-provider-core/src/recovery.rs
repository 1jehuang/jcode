//! Re-export the wire contract shared with the lightweight SDK.
pub use jcode_tool_types::recovery::{
    CANCELLED, HOSTED_NO_REPLAY, HOSTED_RETRIES_EXHAUSTED, HOSTED_UNKNOWN, INFERENCE_NO_REPLAY,
    TurnStop, turn_stop, turn_stop_lowercase,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{failover, retry_after, transport};
    use jcode_tool_types::UnknownToolOutcome;
    use std::time::Duration;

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
