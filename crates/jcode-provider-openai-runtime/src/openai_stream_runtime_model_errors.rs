use super::*;

pub(super) fn should_refresh_token(status: StatusCode, body: &str) -> bool {
    jcode_provider_core::transport::should_refresh_oauth(status.as_u16(), body)
}

pub(super) fn maybe_record_runtime_model_unavailable_from_stream_error(
    catalog_scope: &str,
    model: &str,
    message: &str,
) {
    let reason = classify_unavailable_model_error(StatusCode::BAD_REQUEST, message)
        .or_else(|| classify_unavailable_model_error(StatusCode::FORBIDDEN, message));

    if let Some(reason) = reason {
        jcode_base::provider::record_model_unavailable_for_scope(catalog_scope, model, &reason);
        jcode_base::logging::warn(&format!(
            "Recorded OpenAI model '{}' as unavailable from stream error: {}",
            model, reason
        ));
    }
}

pub(super) fn classify_unavailable_model_error(status: StatusCode, body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();

    let mentions_model = lower.contains("model")
        || lower.contains("slug")
        || lower.contains("engine")
        || lower.contains("deployment");
    let unavailable = lower.contains("not available")
        || lower.contains("unavailable")
        || lower.contains("does not have access")
        || lower.contains("not enabled")
        || lower.contains("not found")
        || lower.contains("unknown model")
        || lower.contains("unsupported model")
        || lower.contains("invalid model")
        || crate::tenant::is_chatgpt_plan_model_rejection(body);

    // A transient access check ("unable to verify model access right now,
    // please retry") is not a denial. Recording it would make the next turn
    // silently swap the user's selected model for a fallback.
    if !mentions_model
        || !unavailable
        || is_transient_model_access_message(&lower)
        || jcode_provider_core::recovery::turn_stop_lowercase(&lower).is_some()
    {
        return None;
    }

    if status == StatusCode::NOT_FOUND
        || status == StatusCode::FORBIDDEN
        || status == StatusCode::BAD_REQUEST
        || status == StatusCode::UNPROCESSABLE_ENTITY
    {
        let trimmed = body.trim();
        let reason = if trimmed.is_empty() {
            format!("model denied by OpenAI API (status {})", status)
        } else {
            format!(
                "model denied by OpenAI API (status {}): {}",
                status, trimmed
            )
        };
        return Some(reason);
    }

    None
}

/// Whether a model-access error body describes a temporary failure to check
/// access rather than a definitive denial. Expects lowercase input.
pub(crate) fn is_transient_model_access_message(lower: &str) -> bool {
    jcode_base::provider::is_transient_model_access_message(lower)
}

/// Check if an error is transient and should be retried
pub(in super::super) fn is_retryable_error(error_str: &str) -> bool {
    is_retryable_error_with_hint(error_str, None)
}

pub(crate) fn is_retryable_error_with_hint(
    error_str: &str,
    hint: Option<std::time::Duration>,
) -> bool {
    use jcode_provider_core::transport::{is_transient_provider_error, native_http_status};
    if jcode_provider_core::recovery::turn_stop(error_str).is_some() {
        return false;
    }
    if let Some(status) = native_http_status(error_str)
        && status != 429
    {
        return is_transient_provider_error(error_str)
            || (matches!(status, 400 | 403 | 404 | 422)
                && is_transient_model_access_message(error_str));
    }
    if error_str.contains("429 too many requests")
        || error_str.contains("rate limit")
        || error_str.contains("rate_limit")
        || native_http_status(error_str) == Some(429)
    {
        return jcode_provider_core::retry_after::should_retry_recoverable_rate_limit(
            error_str, hint, true,
        );
    }
    // Shared transport-layer classifier used by every other provider. This
    // covers transient TLS/network faults (connection reset/closed/refused/
    // aborted, broken pipe, timeouts, unexpected EOF, error decoding/reading,
    // TLS BadRecordMac / fatal-alert, TLS handshake EOF, DNS/route failures,
    // and HTTP/2 stream/protocol faults). Keeping the OpenAI path delegated
    // here ensures retry behavior is unified across providers (issue #338).
    jcode_provider_core::transport::is_transient_provider_error(error_str)
        // OpenAI-specific transport wrapper.
        || error_str.contains("failed to send request to openai api")
        // Stream/decode errors specific to the OpenAI streaming runtime.
        || error_str.contains("incomplete message")
        || error_str.contains("falling back from websockets to https transport")
        // Transient model-access verification failures: retry the same model.
        || is_transient_model_access_message(&error_str.to_ascii_lowercase())
        || error_str.contains("an error occurred while processing your request")
        || error_str.contains("please include the request id")
        // Auth: we just force-refreshed the OpenAI token in place and want the
        // retry loop to reconnect with the fresh credentials.
        || error_str.contains("openai token refreshed, retrying")
        || error_str.contains("openai credentials changed before request, retrying")
}
