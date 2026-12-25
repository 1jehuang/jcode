//! Triage hints only, never evidence of a fix or permission to replay work.
use super::{BAD, Color, GOOD, WARN};

/// Fixed labels, longest first. Never promote a task ID or upstream payload
/// into view by just stripping the gateway's safety markers.
pub(super) enum Preview {
    Unknown(&'static [&'static str]),
    Committed(&'static [&'static str]),
    Known(&'static [&'static str]),
}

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
        Self::classify(message).0
    }

    pub(super) fn classify(message: &str) -> (Self, Option<(&str, Preview)>) {
        // Sessions use '429: ...', onboarding uses '429 Too Many Requests: ...'.
        // Neither proves an upstream limit: the gateway also throttles tenants.
        let mut cause = message.trim();
        let mut status = None;
        if let Some((header, detail)) = cause.split_once(": ")
            && let Some(code) = header.split_whitespace().next()
            && code.len() == 3
            && code.bytes().all(|b| b.is_ascii_digit())
        {
            status = Some(code);
            cause = detail;
        }
        let lower = cause.to_ascii_lowercase();
        let cause = lower.trim_start_matches("turn execution or persistence failed: ");

        // Uncertain work outranks any accompanying provider hint. A link
        // failure could be on the device, the network or the gateway.
        let unknown = |fault, labels| (fault, status.map(|s| (s, Preview::Unknown(labels))));
        if let Some((_, tool)) = cause.split_once("tool outcome unknown:") {
            if cause.contains("execution worker disconnected") {
                return unknown(Self::Unclear, &["worker lost", "worker", "link", "wk"]);
            }
            if cause.contains("worker reply deadline expired") {
                return unknown(Self::Unclear, &["worker timeout", "timeout", "wk"]);
            }
            let tool = tool.trim_start();
            let labels: &[&str] = if tool
                .starts_with("bash continued on the execution device after its timeout")
            {
                &["Bash timeout", "timeout", "Bash", "TO"]
            } else if tool.contains("(no receipt)") || tool.starts_with("missing batch receipts") {
                &["no receipt", "no ack", "ack", "bg"]
            } else {
                &["tool result", "tool", "op"]
            };
            return unknown(Self::Jcode, labels);
        }
        if let Some((_, turn)) = cause.split_once("hosted turn outcome unknown:") {
            let labels: &[&str] = if turn
                .trim_start()
                .starts_with("the device running the model stopped responding")
            {
                &["device silent", "no reply", "device", "dev", "dv"]
            } else {
                &["turn result", "turn", "op"]
            };
            return unknown(Self::Unclear, labels);
        }
        // A known provider rejection after earlier work can be a 409 or 502.
        let committed = cause.starts_with(jcode_serverless::gateway::HOSTED_NO_REPLAY);
        let cause = cause
            .trim_start_matches(jcode_serverless::gateway::HOSTED_NO_REPLAY)
            .trim_start();
        let starts = |patterns: &[&str]| patterns.iter().any(|p| cause.starts_with(p));
        let (fault, labels): (_, Option<&[&str]>) = if starts(&[
            "session history unavailable",
            "selected serverless account is not in the uploaded vault",
            "selected account is not in the uploaded vault",
            "authproxy routing revision changed",
            "failed to persist ",
            "failed to save session",
            "internal server error",
        ]) {
            (Self::Jcode, None)
        } else if starts(&[
            "the model provider rate limited the request",
            "rate limited: ",
            "rate_limit_error",
            "anthropic api error (429 too many requests)",
            "anthropic byok error (429 too many requests)",
            "openai api error 429 too many requests",
            "gemini streamgeneratecontent failed: gemini request streamgeneratecontent failed (http 429 ",
        ]) {
            (Self::External, Some(&["rate limit", "limit", "rate", "RL"]))
        } else if starts(&[
            "the model provider declined the request. check your provider balance",
            "selected serverless account has exhausted its usage quota",
            "the usage limit has been reached",
            "usage limit reached",
            "you've hit your usage limit",
            "you’ve hit your usage limit",
            "usage_limit_reached",
            "insufficient_quota",
        ]) || cause.ends_with(" is unavailable: oauth usage exhausted")
            || cause == "oauth usage exhausted"
            || compatible_limit(cause)
        {
            (
                Self::External,
                Some(&["provider limit", "limit", "cap", "PL"]),
            )
        } else if starts(&[
            "the model provider rejected your api key.",
            "this organization blocks claude oauth sign-in.",
            "claude oauth refresh token was previously rejected by anthropic.",
            "openai refresh token was previously rejected.",
            "gemini rejected this login.",
            "github copilot rejected this login.",
        ]) {
            (Self::External, Some(&["login rejected", "login", "auth"]))
        } else if cause.starts_with("this turn lost access to the model on your device.") {
            (Self::Unclear, Some(&["model unbound", "model", "link"]))
        } else {
            (Self::Unclear, None)
        };
        let preview = match (labels, committed) {
            (Some(labels), true) => Some(Preview::Committed(labels)),
            (None, true) => Some(Preview::Known(&["no replay", "no redo", "×"])),
            (_, false) => None,
        };
        (fault, status.zip(preview))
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
