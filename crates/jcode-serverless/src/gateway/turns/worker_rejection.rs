//! Existing reverse workers send the provider's HTTP error as a multiline
//! diagnostic. Read the transport fields before whitespace folding, truncation
//! or the legacy quota heuristic. Never act on a status quoted in the body.
use jcode_provider_core::models::LOCAL_CHAT_MODEL_REQUIRED;
use jcode_provider_core::recovery::{TurnStop, error_envelope_stop, turn_stop};
use jcode_provider_core::transport::{
    BEDROCK_CREDENTIALS_NOT_LOADED, bedrock_credentials_not_loaded,
};
use serde_json::Value;

const BAD_INPUT: &str = "400 Bad Request";
pub(super) const PLAN_MODEL_UNAVAILABLE: &str = "This model isn't available on your ChatGPT account. Run /refresh-model-list on the signed-in device, then use /model to choose a model listed for that login.";
const CONFLICT: &str = "409 Conflict";
const OPENROUTER: &str = "https://openrouter.ai/api/v1/chat/completions";
const INVALID_KEY: &str = "The model provider rejected your API key. Update the key for that provider with /login key or select a different login with /model.";
const TOO_LARGE: &str = "The request is too large for this model. Try a shorter chat, remove large attachments, or select a model with more input capacity using /model.";
const BALANCE: &str =
    "The model provider declined the request. Check your provider balance and spending limits.";
const COMPATIBLE: &str = "OpenAI-compatible chat request failed";
const SEND_FAILED: &str = "Failed to send OpenAI-compatible chat request\n  endpoint: ";
const LOCAL_HINTS: [&str; 3] = [
    "\nLocal endpoint hint:",
    "\nOllama hint:",
    "\nLM Studio hint:",
];
const GEMINI: &str = "Gemini streamGenerateContent failed: Gemini request streamGenerateContent failed (HTTP 400 Bad Request): ";
const COPILOT: &str = "Copilot API error (HTTP 400 Bad Request): ";
const COPILOT_EXCHANGE: &str = "No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Details: GitHub Copilot: Copilot token exchange failed (HTTP 401 Unauthorized): { Use `/usage` to check limits and `/login <provider>` to re-authenticate.";
const MULTIMODAL_DISABLED: &str = "Received multimodal data but multimodal processing is not enabled. Use --enable-multimodal flag to enable multimodal processing.";
const COPILOT_MODEL: &str = "This model is not available through Jcode's GitHub Copilot integration. Run /refresh-model-list and choose an available Copilot model with /model.";
const COPILOT_LOGIN: &str = "GitHub Copilot rejected this login. Sign in again with /login copilot on the device running the model, or choose another login with /model.";
const MULTIMODAL: &str = "This model endpoint cannot process images or other media in the chat. Choose a multimodal model with /model or start a text-only chat without attachments.";
const MISSING_MODEL: &str = "The model does not exist or this login cannot use it. Run /refresh-model-list and choose an available model with /model.";
const MISSING_TAG: &str = "Ollama could not find this model. Check `ollama list` on the device running Ollama or install the model with `ollama pull`. Run /refresh-model-list and choose the exact installed tag with /model.";
const NO_TOOLS: &str = "The selected model does not support tool calls. Choose a chat model with tool support using /model.";
const NOT_FOUND: &str = "The model provider could not find the endpoint or model (HTTP 404). Check the API base URL and version (usually /v1) on the device running the model. Run /refresh-model-list and select the exact model ID with /model.";

/// Preserve the strongest boundary, including Unicode-escaped causes and
/// outer plain-text uncertainty, even if the rest of the diagnostic is malformed.
fn envelope_stop(detail: &str, response: &Value) -> Option<TurnStop> {
    match error_envelope_stop(response) {
        Some(stop) => turn_stop(&format!("{} {detail}", stop.marker())),
        None => turn_stop(detail),
    }
}

/// Old workers sent only the first line of the exchange error (the lone `{`),
/// or an unwrapped stream error. Never search a mixed provider list or prose.
fn legacy(detail: &str) -> Option<(&'static str, String)> {
    match detail {
        COPILOT_EXCHANGE => return Some((CONFLICT, COPILOT_LOGIN.into())),
        MULTIMODAL_DISABLED => return Some((BAD_INPUT, MULTIMODAL.into())),
        LOCAL_CHAT_MODEL_REQUIRED => return Some((BAD_INPUT, LOCAL_CHAT_MODEL_REQUIRED.into())),
        _ => {}
    }
    let Some(body) = detail.strip_prefix(COPILOT) else {
        return bedrock(detail);
    };
    let Ok(response) = serde_json::from_str::<Value>(body) else {
        return None;
    };
    if let Some(stop) = envelope_stop(detail, &response) {
        return Some(("502 Bad Gateway", stop.marker().into()));
    }
    let reason = match response["error"]["code"].as_str()? {
        "model_not_available_for_integrator" => COPILOT_MODEL,
        "model_deprecated" => {
            "GitHub Copilot retired this model. Run /refresh-model-list and choose an available Copilot model with /model. Update Jcode if it keeps selecting the retired default."
        }
        _ => return None,
    };
    Some((CONFLICT, reason.into()))
}

/// After classification only fixed guidance, not the provider response,
/// reaches the outer committed-work marker.
pub(super) fn needs_work_review(reason: &str) -> bool {
    matches!(
        reason,
        MULTIMODAL
            | COPILOT_MODEL
            | COPILOT_LOGIN
            | MISSING_MODEL
            | MISSING_TAG
            | NO_TOOLS
            | LOCAL_CHAT_MODEL_REQUIRED
            | NOT_FOUND
            | PLAN_MODEL_UNAVAILABLE
    )
}

/// Redaction only: a stronger stop can precede or follow the raw diagnostic.
/// A quotation must never select an action, status or account.
pub(super) fn contains_legacy_diagnostic(detail: &str) -> bool {
    [
        COPILOT,
        COPILOT_EXCHANGE,
        MULTIMODAL_DISABLED,
        LOCAL_CHAT_MODEL_REQUIRED,
        COMPATIBLE,
        SEND_FAILED,
    ]
    .iter()
    .any(|wire| detail.contains(wire))
}

/// Older workers include a debug chain, potentially with private profile
/// details. Neither quoted statuses nor arbitrary connector errors are proof
/// of a credential failure. Never send the raw chain back to a display sink.
fn bedrock(detail: &str) -> Option<(&'static str, String)> {
    const LEGACY: &str = "Bedrock request failed. Check AWS credentials, region, model access, and IAM permissions. Original error: ";
    const MISSING: &str = "AWS credentials were not found. Set AWS_BEARER_TOKEN_BEDROCK, AWS_PROFILE, AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY, or run `aws sso login`.";
    if matches!(detail, BEDROCK_CREDENTIALS_NOT_LOADED | MISSING) {
        return Some((CONFLICT, BEDROCK_CREDENTIALS_NOT_LOADED.into()));
    }
    let raw = detail.strip_prefix(LEGACY)?;
    if !raw.starts_with("DispatchFailure(") {
        return None;
    }
    if let Some(stop) = turn_stop(raw) {
        return Some(("502 Bad Gateway", stop.marker().into()));
    }
    if bedrock_credentials_not_loaded(raw) {
        return Some((CONFLICT, BEDROCK_CREDENTIALS_NOT_LOADED.into()));
    }
    Some(("502 Bad Gateway", "The device running the model could not complete the Bedrock request. Check the AWS endpoint and region on that device.".into()))
}

/// Never infer a provider error from a status quoted in a transport failure,
/// model name, or request payload. The prefixes are from released workers.
fn envelope(detail: &str) -> Option<(&str, &str, &str, &str)> {
    if let Some(body) = detail.strip_prefix("OpenAI API error 401 Unauthorized: ") {
        return Some(("openai", "", "401 Unauthorized", body));
    }
    if let Some(body) = detail.strip_prefix(GEMINI) {
        return Some(("gemini", "", BAD_INPUT, body));
    }
    let rest = detail
        .strip_prefix(COMPATIBLE)?
        .strip_prefix("\n  endpoint: ")?;
    let (endpoint, rest) = rest.split_once('\n')?;
    let (model, rest) = rest.strip_prefix("  model: ")?.split_once('\n')?;
    let (_, rest) = rest.strip_prefix("  auth: ")?.split_once('\n')?;
    let (status, rest) = rest.strip_prefix("  status: ")?.split_once('\n')?;
    let body = rest.strip_prefix("  response: ")?;
    Some((endpoint, model, status, body))
}

/// Do not forward the URL (which may include credentials), auth label or
/// raw HTTP payload of an unrecognized worker failure to any display sink.
/// Use the actual transport code, not "429" in a URL, model or quoted error.
pub(super) fn fallback(detail: &str) -> Option<(&'static str, String)> {
    if let Some(failure) = legacy(detail) {
        return Some(failure);
    }
    if detail.starts_with(SEND_FAILED) {
        let reason = if LOCAL_HINTS.iter().any(|hint| detail.contains(hint)) {
            "The device running the model could not reach its local endpoint. Check that the local server is running, the model is loaded and the base URL is correct."
        } else {
            "The device running the model could not send the request. Check the provider endpoint and network connection on that device."
        };
        return Some(("502 Bad Gateway", reason.into()));
    }
    http_fallback(detail).or_else(|| {
        // An outer context or malformed field is not a trustworthy status.
        // Still suppress the entire diagnostic, including endpoint and body.
        (detail.contains(COMPATIBLE) || detail.contains(SEND_FAILED)).then(|| {
            (
                "502 Bad Gateway",
                "The device running the model reported a provider error.".into(),
            )
        })
    })
}

fn http_fallback(detail: &str) -> Option<(&'static str, String)> {
    let (_, _, status, _) = envelope(detail)?;
    let Ok(code) = status.split_once(' ')?.0.parse::<u16>() else {
        return None;
    };
    let http = match code {
        429 => "429 Too Many Requests",
        401..=403 => CONFLICT,
        400 | 404 | 410 | 413 | 422 => BAD_INPUT,
        _ => "502 Bad Gateway",
    };
    let reason = match code {
        429 => "The model provider rate limited the request (HTTP 429). Check the provider's usage limits and reset time.".into(),
        401 | 403 => "The model provider denied this request. Check your provider login and model permissions.".into(),
        402 => BALANCE.into(),
        404 => NOT_FOUND.into(),
        413 => TOO_LARGE.into(),
        400..=499 => format!("The model provider rejected the request (HTTP {code}). Check that the model accepts the supplied input and parameters."),
        500..=599 => format!("The model provider returned HTTP {code}. Check the provider's service status."),
        _ => return None,
    };
    Some((http, reason))
}

/// Go's JSON encoder terminates the response with a newline. The worker then
/// inserts its own newline and one hint. Permit only JSON whitespace before
/// that line, never a second response, and do not interpret the hint's text.
fn valid_response_tail(tail: &str) -> bool {
    let whitespace = [' ', '\t', '\r', '\n'];
    let tail = tail.trim_end_matches(whitespace);
    if tail.is_empty() {
        return true;
    }
    let Some(line) = tail.rfind('\n') else {
        return false;
    };
    let (space, hint) = tail.split_at(line);
    space.trim_matches(whitespace).is_empty()
        && !hint.contains('\r')
        && (hint.starts_with("\nHint:")
            || LOCAL_HINTS.iter().any(|prefix| hint.starts_with(prefix)))
}

/// Match Ollama's OpenAI-compatible chat errors to the exact requested model,
/// not model-like text elsewhere in a diagnostic. Never echo the tag or URL.
fn ollama_rejection(
    endpoint: &str,
    model: &str,
    status: &str,
    error: &Value,
) -> Option<&'static str> {
    if !crate::gateway::valid_served_model(model)
        || !error["code"].is_null()
        || !error["param"].is_null()
    {
        return None;
    }
    let message = error["message"].as_str()?;
    match (status, error["type"].as_str()?) {
        ("404 Not Found", "not_found_error")
            if message == format!("model '{model}' not found")
                || message == format!(r#"model "{model}" not found, try pulling it first"#) =>
        {
            // Do not infer a local installation from a hint, port substring,
            // query parameter or userinfo on an arbitrary compatible endpoint.
            Some(match endpoint {
                "http://localhost:11434/v1/chat/completions"
                | "http://127.0.0.1:11434/v1/chat/completions"
                | "http://[::1]:11434/v1/chat/completions" => MISSING_TAG,
                _ => MISSING_MODEL,
            })
        }
        (BAD_INPUT, "invalid_request_error") => {
            let full = message.strip_suffix(" does not support tools")?;
            let name = full.strip_prefix("registry.ollama.ai/").unwrap_or(full);
            let short = name.strip_prefix("library/").unwrap_or(name);
            [full, name, short]
                .into_iter()
                .any(|id| id == model || id.strip_suffix(":latest") == Some(model))
                .then_some(NO_TOOLS)
        }
        _ => None,
    }
}

/// Only return fixed guidance and parsed numbers. The body can contain keys,
/// account identifiers, request fragments, and misleading retry instructions.
pub(super) fn classify(detail: &str) -> Option<(&'static str, String)> {
    if let Some(failure) = legacy(detail) {
        return Some(failure);
    }
    let (endpoint, model, status, body) = envelope(detail)?;
    // A hint follows the JSON. Do not search that hint (or nested previous
    // errors) for a different status or billing reason.
    let mut decoder = serde_json::Deserializer::from_str(body).into_iter::<Value>();
    let Some(Ok(response)) = decoder.next() else {
        return None;
    };
    if let Some(stop) = envelope_stop(detail, &response) {
        return Some(("502 Bad Gateway", stop.marker().into()));
    }
    if !valid_response_tail(&body[decoder.byte_offset()..]) {
        return None;
    }
    let error = &response["error"];
    let code = error["code"].as_str();
    // A code alone can identify some rejections, but never match a text rule.
    let message = error["message"].as_str().unwrap_or("");
    if endpoint == "gemini" {
        let invalid = error["details"]
            .as_array()?
            .iter()
            .any(|d| d["reason"] == "API_KEY_INVALID");
        return invalid.then(|| (CONFLICT, INVALID_KEY.into()));
    }
    if let Some(reason) = ollama_rejection(endpoint, model, status, error) {
        return Some((BAD_INPUT, reason.into()));
    }
    // 400 stops deterministic input retries on older relays. A model login
    // conflict is not a 401 on the tenant grant or a Jcode usage allowance.
    match status {
        "422 Unprocessable Entity" if message == "input rejected by content safety screening" => Some((
            BAD_INPUT,
            "The model provider rejected the input during content safety screening (HTTP 422). Review the message and included context against the provider's policy before sending again.".into(),
        )),
        "400 Bad Request" if response["detail"].as_str().is_some_and(|detail| {
            detail.starts_with("Function id '") && detail.ends_with("': DEGRADED function cannot be invoked")
        }) => Some((
            BAD_INPUT,
            "The selected model is temporarily unavailable at the provider. Wait for service to recover or choose an available model with /model.".into(),
        )),
        "400 Bad Request" if error["type"] == "exceed_context_size_error" || code == Some("context_length_exceeded") => Some((BAD_INPUT, TOO_LARGE.into())),
        "413 Payload Too Large" => Some((BAD_INPUT, TOO_LARGE.into())),
        "401 Unauthorized" if code == Some("invalid_api_key")
            || (error["type"] == "authentication_error" && message.to_ascii_lowercase().starts_with("authentication fails, your api key")) => Some((CONFLICT, INVALID_KEY.into())),
        "400 Bad Request" if message.starts_with("The provided messages contain images, but") => Some((
            BAD_INPUT,
            "This model cannot accept images. Start a chat without image attachments or choose an image-capable model with /model.".into(),
        )),
        "400 Bad Request" if message == MULTIMODAL_DISABLED => Some((BAD_INPUT, MULTIMODAL.into())),
        "404 Not Found" if message.starts_with("Model ")
            && message.contains(" not found: no model is currently loaded") => Some((
            BAD_INPUT,
            "No model is loaded at this endpoint. Load a model on the inference server, then run /refresh-model-list and select its exact ID with /model.".into(),
        )),
        "404 Not Found" if code == Some("model_not_found") => Some((BAD_INPUT, MISSING_MODEL.into())),
        "402 Payment Required" if endpoint == OPENROUTER && error["code"] == 402 => {
            openrouter_limit(message, &error["metadata"])
        }
        "402 Payment Required" if error["type"] == "insufficient_balance_error" => Some((CONFLICT, BALANCE.into())),
        "403 Forbidden" if error["type"] == "new_api_error" && message.starts_with("Not enough quota to pre-consume") => Some((CONFLICT, BALANCE.into())),
        _ => None,
    }
}

/// Released clients scan the entire display string for independent status
/// numbers. Omit an optional quantity rather than accidentally failing over.
fn safe_quantity(value: u32) -> bool {
    !matches!(value, 401..=403 | 413 | 429)
}

fn openrouter_limit(message: &str, metadata: &Value) -> Option<(&'static str, String)> {
    if let Some(counts) = message.strip_prefix("Prompt tokens limit exceeded: ") {
        let (size, limit) = counts.split_once(" > ")?;
        let limit = limit
            .split_once(". ")
            .map_or(limit.trim_end_matches('.'), |(n, _)| n);
        let (Ok(size), Ok(limit)) = (size.parse::<u32>(), limit.parse::<u32>()) else {
            return None;
        };
        if size <= limit {
            return None;
        }
        let cause = if safe_quantity(size) && safe_quantity(limit) {
            format!("{size} input tokens exceed the {limit} allowed for this request")
        } else {
            "the input exceeds the allowance for this request".to_owned()
        };
        return Some((
            BAD_INPUT,
            format!(
                "OpenRouter rejected the prompt: {cause}. Try a shorter chat, reduce attachments, or choose a lower-cost model with /model."
            ),
        ));
    }
    if message.starts_with("This request requires more credits, or fewer max_tokens.") {
        return Some((CONFLICT, "OpenRouter rejected the output reservation. Lower JCODE_OPENROUTER_MAX_TOKENS, check your provider credits, or choose a lower-cost model with /model.".into()));
    }
    match (metadata["reason"].as_str()?, metadata["limit_source"].as_str()?) {
        ("weight_exceeds_budget", "openrouter_credits") => Some((
            CONFLICT,
            "OpenRouter cannot reserve the maximum cost of this request with the available credits. Shorten the prompt, lower JCODE_OPENROUTER_MAX_TOKENS, or choose a lower-cost model with /model.".into(),
        )),
        ("in_flight_budget_exhausted", "openrouter_in_flight_budget") => {
            let mut reason = "Other requests are holding your OpenRouter credits. Wait for those requests to finish.".to_owned();
            if let Some(raw) = metadata["headers"]["Retry-After"].as_str()
                && let Ok(seconds) = raw.parse::<u32>()
                && (1..=86400).contains(&seconds)
                && safe_quantity(seconds)
            {
                reason.push_str(&format!(" OpenRouter suggests waiting {seconds} seconds."));
            }
            Some((CONFLICT, reason))
        }
        _ => None,
    }
}
