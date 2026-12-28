//! Model routing helpers for the Copilot API: reasoning efforts, endpoint
//! selection, and retryable error classification.

/// Reasoning efforts supported by Copilot's claude-sonnet-5 route,
/// per live `/models` capabilities (issue #558).
pub(crate) const SONNET5_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Efforts for `model`: catalog-advertised levels when known, else the
/// claude-sonnet-5 fallback used before the catalog is available.
pub(crate) fn copilot_model_efforts(
    catalog: &std::collections::HashMap<String, Vec<String>>,
    model: &str,
) -> Vec<String> {
    if let Some(levels) = catalog.get(model) {
        return levels.clone();
    }
    if model == "claude-sonnet-5" {
        SONNET5_EFFORTS.iter().map(|e| e.to_string()).collect()
    } else {
        Vec::new()
    }
}

pub(crate) fn copilot_model_uses_responses_api(model: &str) -> bool {
    model.trim().to_ascii_lowercase().starts_with("gpt-5.6")
}

pub(crate) fn copilot_api_path(uses_responses_api: bool) -> &'static str {
    if uses_responses_api {
        "responses"
    } else {
        "chat/completions"
    }
}

fn model_choice_error(model: &str, code: &str) -> anyhow::Error {
    let reason = if code == "model_deprecated" {
        "retired"
    } else {
        "unavailable"
    };
    anyhow::anyhow!(
        "GitHub Copilot model `{model}` is {reason} ({code}). Run `/refresh-model-list`, then choose an available Copilot model with `/model`. Update `JCODE_COPILOT_MODEL` or `provider.default_model` if pinned."
    )
}

pub(crate) fn validate_copilot_model(model: &str) -> anyhow::Result<()> {
    if jcode_provider_copilot::is_retired_model(model) {
        return Err(model_choice_error(model, "model_deprecated"));
    }
    Ok(())
}

pub(crate) fn model_rejection(model: &str, envelope: &serde_json::Value) -> Option<anyhow::Error> {
    if jcode_provider_core::recovery::error_envelope_stop(envelope).is_some() {
        return None;
    }
    let error = envelope.get("error").unwrap_or(envelope);
    let code = error.get("code").or_else(|| error.get("type"))?.as_str()?;
    match code {
        "model_deprecated" | "model_not_supported" | "model_not_found" => {
            Some(model_choice_error(model, code))
        }
        _ => None,
    }
}

pub(crate) fn is_retryable_error(error_str: &str) -> bool {
    if jcode_provider_core::recovery::turn_stop(error_str).is_some() {
        return false;
    }
    jcode_provider_core::is_transient_transport_error(error_str)
        || error_str.contains("500 internal server error")
        || error_str.contains("502 bad gateway")
        || error_str.contains("503 service unavailable")
        || error_str.contains("504 gateway timeout")
        || error_str.contains("overloaded")
        || error_str.contains("429 too many requests")
        || error_str.contains("rate limit")
        || error_str.contains("rate_limit")
        || error_str.contains("stream error")
        || error_str.contains("stream read timeout")
}
