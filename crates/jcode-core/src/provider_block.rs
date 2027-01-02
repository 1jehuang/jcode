//! Presentation of provider content decisions, shared by the three clients.
//! Only inspect provider errors and stop metadata, never conversation text.
//! This is not a retry, routing, or delivery classifier.

use jcode_tool_types::recovery;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderBlock {
    ContentPolicy,
    CyberPolicy,
    SafetyFilter,
    Refusal,
}

impl ProviderBlock {
    pub const TITLE: &str = "Provider content block";
    pub const SYMBOL: &str = "⊘";

    /// Never interpolate an HTTP body, request fragment, or worker diagnostic
    /// into a notice. Clients with Copy can retain the original separately.
    pub fn detail(self) -> &'static str {
        match self {
            Self::ContentPolicy => {
                "Review the request and any included context against the provider's content policy."
            }
            Self::CyberPolicy => {
                "The provider flagged a possible cybersecurity risk. Review the request and its context."
            }
            Self::SafetyFilter => {
                "A safety filter stopped this turn. Review the request and its context."
            }
            Self::Refusal => "The model declined to answer. Review the request and its context.",
        }
    }

    /// Some display channels, in particular the mobile Cloud bridge, can
    /// carry only a fixed, redacted string. Require a whole notice, not a quote.
    pub fn from_detail(detail: &str) -> Option<Self> {
        [
            Self::ContentPolicy,
            Self::CyberPolicy,
            Self::SafetyFilter,
            Self::Refusal,
        ]
        .into_iter()
        .find(|block| block.detail() == detail)
    }

    /// A ProviderGuardrail event can also describe a transient empty stream.
    /// The explicit stop reason, not the event name, identifies a refusal.
    pub fn from_stop_reason(reason: &str) -> Option<Self> {
        match reason.trim().to_ascii_lowercase().as_str() {
            "refusal" => Some(Self::Refusal),
            "safety"
            | "guardrail"
            | "model_guardrail"
            | "guardrail_intervened"
            | "guardrailintervened"
            | "contentfiltered"
            | "blocklist"
            | "spii" => Some(Self::SafetyFilter),
            "recitation" | "prohibited_content" => Some(Self::ContentPolicy),
            code if code.starts_with("policy_violation_") => Some(Self::ContentPolicy),
            code => Self::from_code(code),
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "cyber_policy" => Some(Self::CyberPolicy),
            "content_policy_violation" | "policy_violation" | "responsibleaipolicyviolation" => {
                Some(Self::ContentPolicy)
            }
            "content_filter" | "content_filtered" | "safety_violation" | "moderation_blocked" => {
                Some(Self::SafetyFilter)
            }
            _ => None,
        }
    }

    /// Match the provider's error slot. A quoted past failure, a model name
    /// or an unrelated permission policy is not evidence of a content block.
    pub fn from_error(message: &str) -> Option<Self> {
        Self::from_stop(None, message)
    }

    /// Combine a provider's optional stop reason and the terminal diagnostic.
    /// Even an explicit filter reason can't supersede a delivery receipt.
    pub fn from_stop(provider_reason: Option<&str>, message: &str) -> Option<Self> {
        let message = message.trim();
        // Never replace the stronger receipt (uncertain tool outcome, work
        // already committed, cancellation, exhausted retry budget) with a
        // suggestion to revise the prompt.
        if recovery::turn_stop(message).is_some() {
            return None;
        }
        if let Some(block) = provider_reason
            .and_then(Self::from_stop_reason)
            .or_else(|| Self::from_detail(message))
        {
            return Some(block);
        }
        let message = message.strip_prefix("Error: ").unwrap_or(message);
        let message = message.strip_prefix("Stream error: ").unwrap_or(message);
        let message = if let Some(turn) = message.strip_prefix("turn failed (") {
            let (status, cause) = turn.split_once("): turn execution or persistence failed: ")?;
            if !matches!(
                status,
                "400 Bad Request" | "502 Bad Gateway" | "409 Conflict"
            ) {
                return None;
            }
            cause
        } else {
            message
        };
        let message = message
            .strip_prefix("Stream error: ")
            .or_else(|| message.strip_prefix("Azure OpenAI Responses stream error: "))
            .unwrap_or(message);

        if let Some(diagnostic) = message
            .strip_prefix("OpenAI-compatible chat request failed\n")
            .or_else(|| message.strip_prefix("Azure OpenAI Responses request failed\n"))
        {
            let (_, response) = diagnostic.split_once("\n  status: ")?;
            let (status, response) = response.split_once("\n  response: ")?;
            if !is_rejection_status(status) {
                return None;
            }
            let body = response
                .split_once("\nHint:")
                .map_or(response, |(body, _)| body);
            return Self::body(body.trim());
        }
        for provider in [
            "OpenAI API error ",
            "Anthropic API error (",
            "Copilot API error (HTTP ",
            "OpenAI BYOK error (",
            "Anthropic BYOK error (",
            "HTTP ",
        ] {
            if let Some(rest) = message.strip_prefix(provider) {
                let (status, body) = rest.split_once(": ")?;
                if !is_rejection_status(status) {
                    return None;
                }
                return Self::body(body.trim());
            }
        }
        if let Some(rest) = message
            .strip_prefix("Gemini ")
            .or_else(|| message.strip_prefix("Antigravity "))
        {
            let reason = rest
                .strip_prefix("blocked the prompt (")
                .or_else(|| rest.strip_prefix("stopped without content ("))?;
            return Self::from_stop_reason(reason.split_once(')')?.0);
        }
        if let Some(reason) =
            message.strip_prefix("Provider guardrail stopped the response (stop_reason: ")
        {
            return Self::from_stop_reason(reason.split_once(')')?.0);
        }
        Self::body(message)
    }

    fn body(body: &str) -> Option<Self> {
        if body.starts_with('{') {
            let Ok(frame) = serde_json::from_str::<serde_json::Value>(body) else {
                return None;
            };
            if recovery::error_envelope_stop(&frame).is_some() {
                return None;
            }
            let error = match frame["type"].as_str() {
                Some("response.failed" | "response.error") => &frame["response"]["error"],
                _ => frame.get("error").unwrap_or(&frame),
            };
            for field in ["code", "type"] {
                if let Some(value) = error[field].as_str()
                    && let Some(block) = Self::from_code(&value.to_ascii_lowercase())
                {
                    return Some(block);
                }
            }
            if error["code"].is_string() {
                return None; // A different structured code outranks its prose.
            }
            return Self::from_description(error["message"].as_str()?);
        }

        // The Responses stream formatter emits `type (code): text` or `code: text`.
        let (header, detail) = body.split_once(':').unwrap_or((body, ""));
        let header = header.trim().to_ascii_lowercase();
        let (kind, code) = header.split_once(" (").unwrap_or((&header, ""));
        if let Some(block) = Self::from_code(kind) {
            return Some(block);
        }
        if matches!(
            kind,
            "invalid_request" | "invalid_request_error" | "bad_request" | "error"
        ) {
            if !code.is_empty() {
                return Self::from_code(code.strip_suffix(')')?);
            }
            return Self::from_description(detail.trim());
        }
        Self::from_description(body)
    }

    // A few providers and the hosted gateway only send a human-readable
    // rejection. Match specific openings, never bare words like "policy".
    fn from_description(text: &str) -> Option<Self> {
        let text = text.to_ascii_lowercase();
        if text.starts_with("this content was flagged for possible cybersecurity risk") {
            return Some(Self::CyberPolicy);
        }
        if [
            "input rejected by content safety screening",
            "the model provider rejected the input during content safety screening",
            "content blocked by safety policy",
            "response blocked by safety filters",
            "the response was filtered due to the prompt triggering",
            "your request was rejected as a result of our safety system",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        {
            return Some(Self::SafetyFilter);
        }
        [
            "your request was blocked due to our usage policy",
            "your request was rejected due to our content policy",
            "this request violates our content policy",
            "output blocked by content filtering policy",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        .then_some(Self::ContentPolicy)
    }
}

fn is_rejection_status(status: &str) -> bool {
    matches!(
        status.trim_end_matches(')').split_whitespace().next(),
        Some("400" | "403" | "422")
    )
}

#[cfg(test)]
mod tests;
