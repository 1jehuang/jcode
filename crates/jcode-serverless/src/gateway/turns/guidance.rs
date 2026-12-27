//! Redaction, recovery guidance and terminal markers for hosted turn failures.
use super::{HOSTED_NO_REPLAY, VaultRouteError};
use jcode_provider_core::recovery::{HOSTED_UNKNOWN, TurnStop};

/// Match the worker's terminal Claude refresh result, not an upstream body
/// quoting it. Expiry checks and forced renewals wrap the same result.
fn claude_refresh_rejected(detail: &str) -> bool {
    let detail = if let Some(notes) = detail.strip_prefix("no tokens/providers left:") {
        let Some((_, cause)) = notes.split_once(" details: anthropic: ") else {
            return false;
        };
        cause
    } else {
        detail
    };
    let detail = detail
        .strip_prefix("claude oauth token is expired and refresh failed: ")
        .or_else(|| detail.strip_prefix("oauth refresh endpoint rejected the refresh token: "))
        .unwrap_or(detail);
    if detail.starts_with("claude oauth refresh token was previously rejected by anthropic")
        || detail.starts_with(
            "claude refresh token was previously rejected by the provider and cannot be refreshed.",
        )
    {
        return true;
    }
    let Some((status, rest)) = detail
        .strip_prefix("claude token refresh fallback without scope failed: ")
        .unwrap_or(detail)
        .strip_prefix("claude token refresh failed (")
        .and_then(|s| s.split_once("): "))
    else {
        return false;
    };
    matches!(
        status,
        "400 bad request" | "401 unauthorized" | "403 forbidden"
    ) && rest
        .split_once(". run `/login claude` to sign in again.")
        .is_some_and(|(code, _)| {
            jcode_provider_core::transport::rejected_oauth_grant_code(code).is_some()
        })
}

/// Match only the complete lookup error from a reverse inference call, never
/// a provider quoting it or a failure with an uncertain dispatch outcome.
pub(super) fn worker_binding_conflict(detail: &str) -> bool {
    detail.eq_ignore_ascii_case("no active provider for this worker inference request")
        || detail.eq_ignore_ascii_case("no attached inference worker for session")
}

/// Older workers forward raw OAuth errors. A terminal rejection is a login
/// conflict, not a retryable gateway outage or an expired Jcode account.
pub(super) fn login_conflict(lower: &str) -> Option<&'static str> {
    let committed = lower.starts_with(HOSTED_NO_REPLAY);
    let lower = lower
        .strip_prefix(HOSTED_NO_REPLAY)
        .unwrap_or(lower)
        .trim_start();
    // Committed vault conflicts retain their exact wire messages.
    if !committed && lower.eq_ignore_ascii_case(VaultRouteError::PoolUnavailable.message()) {
        return Some(
            "None of the accounts enabled for automatic switching are available. Check /account for usage and reset times, or select an account with /model.",
        );
    }
    if lower.starts_with("anthropic api error (403 forbidden): ")
        && lower.contains("oauth authentication is currently not allowed")
    {
        return Some(
            "This organization blocks Claude OAuth sign-in. Ask your administrator to allow it, or choose another login with /model.",
        );
    }
    if lower.starts_with("auth proxy did not replace rejected credential:")
        || lower.starts_with("auth proxy oauth renewal unavailable:")
    {
        return Some(if lower.contains("api keys are not supported") {
            "A platform API key cannot sign in to ChatGPT. Update Jcode and use /login to select ChatGPT or explicitly choose the separately billed OpenAI API key option."
        } else {
            jcode_provider_core::recovery::HOSTED_LOGIN_REJECTED
        });
    }
    if worker_binding_conflict(lower) {
        return Some(if committed {
            "This turn lost access to the model on your device. Check the conversation and workspace for completed work before continuing. Reconnect that device and check /model. If this recurs, update Jcode on that device."
        } else {
            "The connection to the device running this model is no longer active. Reconnect that device and check /model. If this recurs, update Jcode on that device."
        });
    }
    if lower
        .starts_with("this client is no longer supported for gemini code assist for individuals")
    {
        return Some(
            "Gemini Code Assist no longer accepts this individual login. Use /login to connect Antigravity or /model to choose another provider.",
        );
    }
    if !committed && lower == "selected serverless account is cooling down" {
        return Some(
            "The selected serverless account is cooling down. Check /account for limits and reset times, or choose another login with /model.",
        );
    }
    if lower.starts_with("auth proxy routing unavailable (403") {
        return Some(
            "Jcode could not access this session's logins. Reconnect to refresh the session, or use /login to sign in to Jcode again.",
        );
    }
    if claude_refresh_rejected(lower) {
        return Some(
            "Claude OAuth refresh token was previously rejected by Anthropic. Sign in again with /login claude, or choose another login with /model.",
        );
    }
    if let Some(raw) = lower.strip_prefix(
        "gemini code assist setup failed during loadcodeassist: gemini token refresh failed: ",
    ) && let Ok(envelope) = serde_json::from_str::<serde_json::Value>(raw)
        && envelope["error"] == "invalid_grant"
    {
        return Some(
            "Gemini rejected this login. Sign in again with /login or choose another login with /model.",
        );
    }
    if lower.contains("openai refresh token was previously rejected")
        || (lower.contains("openai token refresh failed")
            && (jcode_provider_core::transport::has_rejected_oauth_grant(lower)
                || lower.contains("your session has ended")))
    {
        return Some(
            "OpenAI refresh token was previously rejected. Sign in again with /login openai, or choose another login with /model.",
        );
    }
    None
}

/// Build a client-facing error body that carries the upstream cause, with
/// credential-looking tokens redacted and length bounded.
pub(super) fn client_error_body(detail: &str) -> String {
    // A nested stop can be past the length limit or inside a consent offer.
    // Promote it before redaction so older clients also see the wire marker.
    if let Some(stop) = jcode_provider_core::recovery::turn_stop(detail) {
        let marker = stop.marker();
        let summary = if detail.contains("[jcode-provider-failover]")
            || (stop != TurnStop::CommittedWork
                && super::worker_rejection::contains_legacy_diagnostic(detail))
        {
            // Never display a suppressed consent envelope or raw worker report.
            marker.to_owned()
        } else if detail.starts_with(marker) {
            sanitized_error_detail(detail)
        } else {
            sanitized_error_detail(&format!("{marker} {detail}"))
        };
        return format!("turn execution or persistence failed: {summary}");
    }
    // This is a typed control message, not upstream error prose. Preserve its
    // JSON first line for the local consent UI rather than whitespace-folding
    // or truncating it. The reason still contains untrusted upstream error
    // prose, so redact and bound that field before serializing the envelope.
    if let Some(mut prompt) = jcode_provider_core::parse_failover_prompt_message(detail) {
        prompt.reason = sanitized_error_detail(&prompt.reason);
        return prompt.to_error_message();
    }

    format!(
        "turn execution or persistence failed: {}",
        sanitized_error_detail(detail)
    )
}

/// Only recognize a connection loss from the complete reverse inference chain.
/// An agent-style model may have done work before its stream ended. Never
/// expose its arbitrary diagnostic, or promote a quoted status to retry advice.
fn worker_loss(detail: &str) -> Option<&'static str> {
    use jcode_provider_core::recovery::INFERENCE_NO_REPLAY;
    let cause = detail.strip_prefix(HOSTED_UNKNOWN)?.trim_start();
    let cause = cause
        .strip_prefix(HOSTED_NO_REPLAY)
        .unwrap_or(cause)
        .trim_start();
    // The agent adds this context after a tool or MessageEnd, independently
    // of the gateway's commitment marker. Require the separator and inner stop.
    let cause = if let Some(rest) = cause.strip_prefix(INFERENCE_NO_REPLAY) {
        rest.strip_prefix(": ")?
            .strip_prefix(HOSTED_UNKNOWN)?
            .trim_start()
    } else {
        cause
            .strip_prefix(HOSTED_UNKNOWN)
            .unwrap_or(cause)
            .trim_start()
    };
    let dispatched = cause.strip_prefix("worker failed after dispatch: ");
    let loss = dispatched
        .and_then(|reason| reason.strip_prefix(HOSTED_UNKNOWN))
        .map(str::trim_start)
        .unwrap_or(cause);
    match loss {
        "inference worker disconnected or silent: execution worker disconnected"
        | "inference worker disconnected: inference worker disconnected" => Some(
            "The connection to the device running the model closed before a final reply arrived. Reconnect that device.",
        ),
        "inference worker disconnected or silent: worker reply deadline expired"
        | "inference worker disconnected or silent: worker reply deadline expired: deadline has elapsed" => {
            Some(
                "The device running the model did not reply in time (reply deadline expired). Reconnect that device.",
            )
        }
        _ if dispatched.is_some() => {
            Some("The model worker reported an error after the request was sent.")
        }
        _ => None,
    }
}

fn sanitized_error_detail(detail: &str) -> String {
    if let Some(reason) = worker_loss(detail) {
        return format!(
            "{HOSTED_UNKNOWN} {reason} The request may have run. Check the conversation and workspace before continuing. Do not repeat the request automatically."
        );
    }
    let stop = jcode_provider_core::recovery::turn_stop(detail);
    // A reverse worker and the gateway can both mark the same completed work.
    // Remove only copies of the winning marker when looking for a safe cause.
    let mut cause = detail.trim_start();
    if let Some(stop) = stop {
        while let Some(rest) = cause.strip_prefix(stop.marker()) {
            cause = rest.trim_start();
        }
    }
    // A pre-stream plan rejection is not permission to replay earlier work.
    // Keep the status and selected login intact. Do not echo the generic
    // instruction to resend when this turn has already done work.
    let reason = if cause == jcode_provider_core::models::ChatGptModelUnavailable.to_string() {
        Some(super::worker_rejection::PLAN_MODEL_UNAVAILABLE.to_owned())
    } else {
        super::worker_rejection::fallback(cause)
            .map(|(_, reason)| reason)
            .or_else(|| login_conflict(&detail.to_ascii_lowercase()).map(str::to_owned))
    };
    let advice = reason.as_deref().unwrap_or(cause);
    if stop == Some(TurnStop::CommittedWork) && super::worker_rejection::needs_work_review(advice) {
        return format!(
            "{HOSTED_NO_REPLAY} Check the conversation and workspace for completed work before continuing. {advice}"
        );
    }
    if let Some(reason) = reason {
        return match stop {
            Some(stop) => format!("{} {reason}", stop.marker()),
            None => reason,
        };
    }
    const MAX: usize = 600;
    let detail = jcode_provider_metadata::redact_key_tokens(detail);
    let mut secret_value = false;
    let redacted: Vec<String> = detail
        .split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            let looks_secret = secret_value
                || lower.starts_with("sk-")
                || lower.starts_with("bearer")
                || lower.contains("api_key=")
                || lower.contains("token=")
                || (word.len() >= 32
                    && word
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
            // Header schemes and their values need not share a word.
            secret_value = lower.trim_matches(['\"', '\'']) == "bearer"
                || lower.ends_with(":bearer")
                || lower.ends_with("=bearer")
                || matches!(lower.as_str(), "x-api-key:" | "api-key:" | "api_key:");
            if looks_secret {
                "[redacted]".to_string()
            } else {
                word.to_string()
            }
        })
        .collect();
    let mut detail = redacted.join(" ");
    if detail.len() > MAX {
        let mut cut = MAX;
        while !detail.is_char_boundary(cut) {
            cut -= 1;
        }
        detail.truncate(cut);
        detail.push_str("...");
    }
    detail
}
