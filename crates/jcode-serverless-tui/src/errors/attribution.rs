/// Fixed labels, longest first. Never promote a task ID or upstream payload
/// into view by just stripping the gateway's safety markers.
pub(super) enum Preview {
    Unknown(&'static [&'static str]),
    Committed(&'static [&'static str]),
    Known(&'static [&'static str]),
}

impl Preview {
    pub(super) fn of(message: &str) -> Option<(&str, Self)> {
        let (header, detail) = message.trim().split_once(": ")?;
        let status = header.split_whitespace().next()?;
        if status.len() != 3 || !status.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let lower = detail.to_ascii_lowercase();
        let cause = lower.trim_start_matches("turn execution or persistence failed: ");

        // Uncertain work outranks any accompanying provider hint.
        let unknown = |labels| Some((status, Self::Unknown(labels)));
        if let Some((_, tool)) = cause.split_once("tool outcome unknown:") {
            if cause.contains("execution worker disconnected") {
                return unknown(&["worker lost", "worker", "link", "wk"]);
            }
            if cause.contains("worker reply deadline expired") {
                return unknown(&["worker timeout", "timeout", "wk"]);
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
            return unknown(labels);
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
            return unknown(labels);
        }
        // A known provider rejection after earlier work can be a 409 or 502.
        if !cause.starts_with(jcode_serverless::gateway::HOSTED_NO_REPLAY) {
            return None;
        }
        let cause = cause
            .trim_start_matches(jcode_serverless::gateway::HOSTED_NO_REPLAY)
            .trim_start();
        let starts = |patterns: &[&str]| patterns.iter().any(|p| cause.starts_with(p));
        let labels: Option<&[&str]> = if starts(&[
            "session history unavailable",
            "selected serverless account is not in the uploaded vault",
            "selected account is not in the uploaded vault",
            "authproxy routing revision changed",
            "failed to persist ",
            "failed to save session",
            "internal server error",
        ]) {
            None
        } else if starts(&[
            "the model provider rate limited the request",
            "rate limited: ",
            "rate_limit_error",
            "anthropic api error (429 too many requests)",
            "anthropic byok error (429 too many requests)",
            "openai api error 429 too many requests",
            "gemini streamgeneratecontent failed: gemini request streamgeneratecontent failed (http 429 ",
        ]) {
            Some(&["rate limit", "limit", "rate", "RL"])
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
            Some(&["provider limit", "limit", "cap", "PL"])
        } else if starts(&[
            "the model provider rejected your api key.",
            "this organization blocks claude oauth sign-in.",
            "claude oauth refresh token was previously rejected by anthropic.",
            "openai refresh token was previously rejected.",
            "gemini rejected this login.",
            "github copilot rejected this login.",
        ]) {
            Some(&["login rejected", "login", "auth"])
        } else if cause.starts_with("this turn lost access to the model on your device.") {
            Some(&["model unbound", "model", "link"])
        } else {
            None
        };
        let preview = match labels {
            Some(labels) => Self::Committed(labels),
            None => Self::Known(&["no replay", "no redo", "×"]),
        };
        Some((status, preview))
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
