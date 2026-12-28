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
            if let Some(preview) = gateway_preview(header, detail) {
                return (Self::Unclear, Some((code, preview)));
            }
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
        if let Some((context, turn)) = cause.split_once("hosted turn outcome unknown:") {
            let turn = turn.trim_start();
            // Keep the stop even when nested, but only identify the new model
            // failures from the gateway's own leading diagnostic, not a quote.
            let diagnosis = |text: &str| context.is_empty() && turn.starts_with(text);
            let labels: &[&str] = if turn
                .starts_with("the device running the model stopped responding")
            {
                &["device silent", "no reply", "device", "dev", "dv"]
            } else if diagnosis(
                "the connection to the device running the model closed before a final reply arrived.",
            ) {
                &["model link", "link", "LK"]
            } else if diagnosis(
                "the device running the model did not reply in time (reply deadline expired).",
            ) {
                &["model timeout", "timeout", "time", "TO"]
            } else if diagnosis("the model worker reported an error after the request was sent.") {
                &["post-dispatch", "sent", "TX"]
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
            (_, false) => status.and_then(|code| plain_preview(code, cause)),
        };
        (fault, status.zip(preview))
    }
}

// Match complete gateway messages before case folding or removing wrappers.
// A 409 may follow completed work. The stream EOF is only a hint with that stop.
fn gateway_preview(header: &str, detail: &str) -> Option<Preview> {
    let detail = detail
        .strip_prefix("turn execution or persistence failed: ")
        .unwrap_or(detail);
    let committed = detail
        .strip_prefix(jcode_serverless::gateway::HOSTED_NO_REPLAY)
        .and_then(|s| s.strip_prefix(' '));
    let labels: &[&str] = match (header, committed.unwrap_or(detail)) {
        (
            "409" | "409 Conflict",
            "OpenRouter cannot reserve the maximum cost of this request with the available credits. Shorten the prompt, lower JCODE_OPENROUTER_MAX_TOKENS, or choose a lower-cost model with /model.",
        ) => &[
            "OpenRouter max cost · trim input",
            "OpenRouter max cost",
            "max cost",
            "cost",
            "max",
        ],
        (
            "409" | "409 Conflict",
            "OpenRouter rejected the output reservation. Lower JCODE_OPENROUTER_MAX_TOKENS, check your provider credits, or choose a lower-cost model with /model.",
        ) => &[
            "OpenRouter · lower output tokens",
            "output reservation",
            "reserve",
            "out",
        ],
        (
            "409" | "409 Conflict",
            "Jcode could not refresh the selected serverless login. Check /login or choose another account with /model.",
        ) => &["login refresh · /login", "login refresh", "renewal", "auth"],
        (
            "502" | "502 Bad Gateway",
            "OpenAI HTTPS stream ended before message completion marker"
            | "inference already performed work: OpenAI HTTPS stream ended before message completion marker",
        ) if committed.is_some() => {
            return Some(Preview::Committed(&[
                "OpenAI EOF · review",
                "OpenAI EOF",
                "EOF",
            ]));
        }
        _ => return None,
    };
    Some(if committed.is_some() {
        // Each conflict's first label suggests a change. After work, show
        // only the condition and reserve room for the no-replay warning.
        Preview::Committed(&labels[1..])
    } else {
        Preview::Known(labels)
    })
}

// These messages identify a condition, not whose fault it is. Match the whole
// gateway diagnosis so an arbitrary upstream status cannot become a hint.
fn plain_preview(status: &str, cause: &str) -> Option<Preview> {
    let labels: &[&str] = match (status, cause) {
        (
            "409",
            "the selected serverless account is cooling down. check /account for limits and reset times, or choose another login with /model.",
        ) => &[
            "account cooldown · /account",
            "account cooldown",
            "cooldown",
            "cool",
            "cd",
        ],
        (
            "400",
            "the model does not exist or this login cannot use it. run /refresh-model-list and choose an available model with /model.",
        ) => &["model ID · check access", "model ID", "ID"],
        (
            "400",
            "this model isn't available on your chatgpt account. use /model to choose an available model, then resend."
            | "this model isn't available on your chatgpt account. run /refresh-model-list on the signed-in device, then use /model to choose a model listed for that login.",
        ) => &[
            "ChatGPT plan · /model",
            "ChatGPT plan",
            "GPT plan",
            "plan",
            "GPT",
        ],
        (
            "400",
            "the model provider rejected the request (http 404). check that the model accepts the supplied input and parameters."
            | "the model provider returned http 404. check the configured base url on the device running the model. run /refresh-model-list and select the exact model id with /model."
            | "the model provider could not find the endpoint or model (http 404). check the api base url and version (usually /v1) on the device running the model. run /refresh-model-list and select the exact model id with /model.",
        ) => &[
            "provider 404 · check URL/model",
            "provider 404",
            "prov 404",
            "P404",
            "404",
        ],
        (
            "400",
            "the model provider rejected the request (http 400). check that the model accepts the supplied input and parameters.",
        ) => &[
            "provider 400 · check model/input",
            "provider 400",
            "prov 400",
            "P400",
            "400",
        ],
        _ => return None,
    };
    Some(Preview::Known(labels))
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
