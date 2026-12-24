//! Triage hints only, never evidence of a fix or permission to replay work.
use super::{BAD, Color, GOOD, WARN};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attribution {
    Jcode,
    Unclear,
    External,
}

impl Attribution {
    pub(crate) fn color(self) -> Color {
        match self {
            Self::Jcode => BAD,
            Self::Unclear => WARN,
            Self::External => GOOD,
        }
    }

    pub(crate) fn of(message: &str) -> Self {
        let lower = message.trim().to_ascii_lowercase();
        // Sessions use '429: ...', onboarding uses '429 Too Many Requests: ...'.
        // Neither proves an upstream limit: the gateway also throttles tenants.
        let mut cause = lower.as_str();
        if let Some((header, detail)) = cause.split_once(": ")
            && let Some(code) = header.split_whitespace().next()
            && code.len() == 3
            && code.bytes().all(|b| b.is_ascii_digit())
        {
            cause = detail;
        }
        cause = cause.trim_start_matches("turn execution or persistence failed: ");

        // Uncertain work outranks any accompanying provider hint. A link
        // failure could be on the device, the network or the gateway.
        if cause.contains("tool outcome unknown:") {
            return if cause.contains("execution worker disconnected")
                || cause.contains("worker reply deadline expired")
            {
                Self::Unclear
            } else {
                Self::Jcode
            };
        }
        if cause.contains("hosted turn outcome unknown:") {
            return Self::Unclear;
        }
        // A known provider rejection after earlier work can be a 409 or 502.
        let cause = cause.trim_start_matches("hosted turn not replayable: ");
        let starts = |patterns: &[&str]| patterns.iter().any(|p| cause.starts_with(p));
        if starts(&[
            "session history unavailable",
            "selected serverless account is not in the uploaded vault",
            "selected account is not in the uploaded vault",
            "authproxy routing revision changed",
            "failed to persist ",
            "failed to save session",
            "internal server error",
        ]) {
            Self::Jcode
        } else if starts(&[
            "the model provider rate limited the request",
            "the model provider declined the request. check your provider balance",
            "selected serverless account has exhausted its usage quota",
            "rate limited: ",
            "the usage limit has been reached",
            "usage limit reached",
            "you've hit your usage limit",
            "you’ve hit your usage limit",
            "usage_limit_reached",
            "insufficient_quota",
            "rate_limit_error",
            "anthropic api error (429 too many requests)",
            "anthropic byok error (429 too many requests)",
            "openai api error 429 too many requests",
            "gemini streamgeneratecontent failed: gemini request streamgeneratecontent failed (http 429 ",
            "the model provider rejected your api key.",
            "this organization blocks claude oauth sign-in.",
            "claude oauth refresh token was previously rejected by anthropic.",
            "openai refresh token was previously rejected.",
            "gemini rejected this login.",
            "github copilot rejected this login.",
        ]) || cause.ends_with(" is unavailable: oauth usage exhausted")
            || cause == "oauth usage exhausted"
            || compatible_limit(cause)
        {
            Self::External
        } else {
            Self::Unclear
        }
    }
}

// Older workers include endpoint, model and raw response in one flattened
// diagnostic. Don't turn a number in a model name or quoted body into a limit.
fn compatible_limit(cause: &str) -> bool {
    cause
        .strip_prefix("openai-compatible chat request failed endpoint: ")
        .and_then(|fields| fields.split_once(" response: "))
        .and_then(|(head, _)| head.rsplit_once(" status: "))
        .is_some_and(|(_, status)| {
            matches!(status, "429 too many requests" | "402 payment required")
        })
}
