//! Terminal boundaries carried through provider, gateway and client error chains.
//! Check these before acting on nested HTTP status, credentials or Retry-After.

use crate::UnknownToolOutcome;

pub const HOSTED_NO_REPLAY: &str = "hosted turn not replayable:";
pub const HOSTED_RETRIES_EXHAUSTED: &str = "hosted inference retries exhausted";
pub const INFERENCE_NO_REPLAY: &str = "inference already performed work";
pub const HOSTED_UNKNOWN: &str = "hosted turn outcome unknown:";
pub const CANCELLED: &str = "hosted turn explicitly cancelled";

/// The provider could not check access, not a verdict that access was denied.
/// Match the specific check, not generic retry wording on real auth errors.
pub fn model_access_check_failed_lowercase(lower: &str) -> bool {
    [
        "unable to verify model access",
        "could not verify model access",
        "couldn't verify model access",
        "failed to verify model access",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStop {
    Unknown,
    CommittedWork,
    RetryBudget,
    Cancelled,
}

impl TurnStop {
    /// A short wire prefix survives redaction and truncation of the cause.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Unknown => HOSTED_UNKNOWN,
            Self::CommittedWork => HOSTED_NO_REPLAY,
            Self::RetryBudget => HOSTED_RETRIES_EXHAUSTED,
            Self::Cancelled => CANCELLED,
        }
    }
}

/// A tool with a missing receipt remains uncertain even when an outer layer
/// has already marked the turn as non-replayable. Also accept the original
/// gateway conflict responses from before explicit wire markers were added.
pub fn turn_stop(message: &str) -> Option<TurnStop> {
    turn_stop_lowercase(&message.to_ascii_lowercase())
}

/// Inspect a decoded error frame before reducing it to a single display
/// message. Response output and echoed requests can quote these markers as
/// ordinary data. Only descend into diagnostics, never into those payloads.
pub fn error_envelope_stop(envelope: &serde_json::Value) -> Option<TurnStop> {
    use serde_json::Value;

    fn collect(value: &Value, causes: &mut String) {
        match value {
            Value::String(text) => {
                if !causes.is_empty() {
                    causes.push('\n');
                }
                causes.push_str(text);
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, causes);
                }
            }
            Value::Object(fields) => {
                for (key, field) in fields {
                    match key.as_str() {
                        "error" | "errors" | "innererror" | "inner_error" | "cause" | "causes"
                        | "detail" | "details" | "message" | "reason" | "status_message"
                        | "status_details" | "error_description" | "response" => {
                            collect(field, causes)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let mut causes = String::new();
    collect(envelope, &mut causes);
    turn_stop(&causes)
}

/// Same decision for callers that already normalized their error to ASCII lowercase.
pub fn turn_stop_lowercase(lower: &str) -> Option<TurnStop> {
    if lower.contains(UnknownToolOutcome::MARKER)
        || lower.contains(HOSTED_UNKNOWN)
        || lower.contains("turn failed (409 conflict): session already has an active turn")
        || lower.contains("turn failed (409 conflict): session already owned or unavailable")
        || lower.contains("turn failed (409 conflict): invalid or unavailable handoff")
    {
        Some(TurnStop::Unknown)
    } else if lower.contains(CANCELLED)
        || lower.contains("turn failed (409 conflict): turn execution or persistence failed: turn explicitly cancelled")
        || lower.contains("turn cancelled before remote submission")
    {
        Some(TurnStop::Cancelled)
    } else if lower.contains(HOSTED_NO_REPLAY)
        || lower == HOSTED_NO_REPLAY.trim_end_matches(':')
        || lower.contains(INFERENCE_NO_REPLAY)
    {
        Some(TurnStop::CommittedWork)
    } else if lower.contains(HOSTED_RETRIES_EXHAUSTED) {
        Some(TurnStop::RetryBudget)
    } else {
        None
    }
}
