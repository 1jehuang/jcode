use super::*;

/// v1.10.0 reports a missing active slot as exhaustion. Match only that
/// worker's complete single-note preflight, not mixed quota/auth errors,
/// wrapped provider prose, or a turn that has already produced a receipt.
pub(super) fn missing_worker_login(error: &anyhow::Error) -> bool {
    let detail = format!("{error:#}");
    if detail == jcode_provider_core::failover::MISSING_PROVIDER {
        return true;
    }
    let Some(label) = detail
        .strip_prefix("No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Details: ")
        .and_then(|note| note.strip_suffix(": not configured Use `/usage` to check limits and `/login <provider>` to re-authenticate."))
    else {
        return false;
    };
    matches!(
        label,
        "Anthropic"
            | "OpenAI"
            | "GitHub Copilot"
            | "Antigravity"
            | "Gemini"
            | "Cursor"
            | "AWS Bedrock"
            | "OpenRouter"
    )
}

/// A released worker can JSON-escape the stop marker. Only decode the same
/// envelopes and diagnostic fields that will actually be classified on the wire.
pub(in crate::gateway) fn escaped_worker_loss(detail: &str) -> bool {
    detail.contains('\\')
        && worker_rejection::classify(detail)
            .is_some_and(|(_, reason)| reason == jcode_provider_core::recovery::HOSTED_UNKNOWN)
}

pub(super) fn execution_failure(
    error: anyhow::Error,
    committed: bool,
) -> (&'static str, anyhow::Error) {
    // A dispatched tool may already have changed the workspace. Losing its
    // receipt (now or in an earlier background task) is a session conflict,
    // not a transient upstream failure. Never infer this from provider prose.
    if error.is::<jcode_tool_types::UnknownToolOutcome>() {
        return (
            "409 Conflict",
            error.context(HOSTED_NO_REPLAY.trim_end_matches(':')),
        );
    }
    let detail = format!("{error:#}");
    if let Some((status, reason)) = worker_rejection::classify(&detail) {
        // This is a diagnostic, never permission to repeat the whole turn.
        let error = anyhow::Error::msg(reason);
        return if committed {
            (
                "409 Conflict",
                error.context(HOSTED_NO_REPLAY.trim_end_matches(':')),
            )
        } else {
            (status, error)
        };
    }
    if committed {
        // A 429 here could trigger a whole-turn retry on an older client. Keep
        // the stop marker AND distinguish a local conflict from a broken gateway.
        // A provider can also report a definitive plan reset between two
        // rounds, before the vault has recorded the depleted account. A
        // generic 429, transport error or uncertain outcome is not proof.
        let status = if VaultRouteError::from_detail(&detail).is_some()
            || guidance::worker_binding_conflict(&detail)
            || jcode_provider_core::is_definitive_usage_exhaustion(&detail)
        {
            "409 Conflict"
        } else {
            "502 Bad Gateway"
        };
        return (
            status,
            error.context(HOSTED_NO_REPLAY.trim_end_matches(':')),
        );
    }
    if error.is::<crate::gateway::usage::Exhausted>()
        && jcode_provider_core::recovery::turn_stop(&format!("{error:#}")).is_none()
    {
        return ("402 Payment Required", error);
    }
    (upstream_failure_status(&error), error)
}

/// HTTP status for a failed turn execution. Upstream rate-limit and quota
/// failures surface as 429 so clients classify them as rate limits and fail
/// over, instead of a generic 502 that only restores the prompt.
pub(super) fn upstream_failure_status(error: &anyhow::Error) -> &'static str {
    let raw = format!("{error:#}");
    let detail = raw.to_ascii_lowercase();
    if jcode_provider_core::recovery::turn_stop_lowercase(&detail).is_some() {
        return "502 Bad Gateway";
    }
    if let Some((status, _)) = worker_rejection::fallback(&raw) {
        return status;
    }
    if error.to_string() == jcode_provider_core::models::ChatGptModelUnavailable.to_string() {
        return "400 Bad Request";
    }
    if jcode_provider_core::parse_failover_prompt_message(&error.to_string()).is_some() {
        return "409 Conflict";
    }
    if let Some(route) = VaultRouteError::from_detail(&raw) {
        return match route {
            VaultRouteError::Exhausted => "429 Too Many Requests",
            _ => "409 Conflict",
        };
    }
    if login_conflict(&detail).is_some()
        || detail.ends_with("selected serverless account is not in the uploaded vault")
        || detail.ends_with("selected serverless account is cooling down")
    {
        return "409 Conflict";
    }
    let has_code = |code: &str| {
        detail.match_indices(code).any(|(start, _)| {
            let bytes = detail.as_bytes();
            let end = start + code.len();
            (start == 0 || !bytes[start - 1].is_ascii_digit())
                && (end == bytes.len() || !bytes[end].is_ascii_digit())
        })
    };
    let rate_or_quota = [
        "too many requests",
        "rate limit",
        "rate_limit",
        "usage limit",
        "usage_limit",
        "quota",
        "credit balance",
    ]
    .iter()
    .any(|needle| detail.contains(needle))
        || has_code("429")
        || has_code("402");
    if rate_or_quota {
        "429 Too Many Requests"
    } else {
        "502 Bad Gateway"
    }
}
