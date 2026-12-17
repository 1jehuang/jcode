use super::*;
use crate::provider_activity::ResponseUsage;
use serde_json::Value;

pub(super) fn resolve_openai_request_model(
    preferred_model: &str,
    is_chatgpt_mode: bool,
) -> (&str, Option<&'static str>) {
    if preferred_model != SIDECAR_OPENAI_MODEL {
        return (preferred_model, None);
    }

    match (
        is_chatgpt_mode,
        crate::provider::is_model_available_for_account(SIDECAR_OPENAI_MODEL),
    ) {
        (true, Some(false)) => (
            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL,
            Some(SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING),
        ),
        _ => (SIDECAR_OPENAI_MODEL, Some(SIDECAR_OPENAI_REASONING)),
    }
}

pub(super) fn build_openai_request(
    model: &str,
    system: &str,
    user_message: &str,
    stream: bool,
    reasoning_effort: Option<&str>,
) -> serde_json::Value {
    let mut instructions = String::new();
    if !system.is_empty() {
        instructions.push_str(system);
    }

    let mut request = serde_json::json!({
        "model": model,
        "instructions": instructions,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{
                "type": "input_text",
                "text": user_message,
            }],
        }],
        "stream": stream,
        "store": false,
    });

    if let Some(raw) = reasoning_effort {
        let effort = raw.trim().to_ascii_lowercase();
        let effort = crate::prompt::swarm_root_reasoning_effort(&effort)
            .unwrap_or(&effort)
            .trim()
            .to_ascii_lowercase();
        if matches!(
            effort.as_str(),
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            request["reasoning"] = serde_json::json!({ "effort": effort });
        } else {
            crate::logging::warn(&format!(
                "Ignoring unsupported OpenAI sidecar reasoning effort '{raw}'"
            ));
        }
    }

    request
}

pub(super) fn classify_openai_model_unavailable(status: StatusCode, body: &str) -> Option<String> {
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
        || lower.contains("invalid model");

    // A transient access check ("unable to verify model access right now,
    // please retry") is not a denial. Recording it would make the next turn
    // silently swap the user's selected model for a fallback.
    use crate::provider::is_transient_model_access_message;
    if !mentions_model || !unavailable || is_transient_model_access_message(&lower) {
        return None;
    }

    if matches!(
        status,
        StatusCode::NOT_FOUND
            | StatusCode::FORBIDDEN
            | StatusCode::BAD_REQUEST
            | StatusCode::UNPROCESSABLE_ENTITY
    ) {
        let trimmed = body.trim();
        return Some(if trimmed.is_empty() {
            format!("model denied by OpenAI API (status {})", status)
        } else {
            format!(
                "model denied by OpenAI API (status {}): {}",
                status, trimmed
            )
        });
    }

    None
}

pub(super) fn is_openai_model_unavailable(status: StatusCode, body: &str) -> bool {
    classify_openai_model_unavailable(status, body).is_some()
}

// Keep the HTTP status available to fallback selection even if reading the body fails.
async fn error_body(response: reqwest::Response) -> String {
    response
        .text()
        .await
        .unwrap_or_else(|error| format!("Failed to read error response: {error}"))
}

pub(super) async fn parse_openai_response(
    response: reqwest::Response,
    model: &str,
    destination: Option<UsageDestination>,
    streaming: bool,
) -> Result<String, OpenAiSidecarError> {
    if !response.status().is_success() {
        return Err(OpenAiSidecarError::Api {
            status: response.status(),
            body: error_body(response).await,
        });
    }
    if streaming {
        return collect_openai_sse_text(response, model, destination)
            .await
            .map_err(OpenAiSidecarError::other);
    }

    let result: Value = response
        .json()
        .await
        .context("Failed to parse OpenAI API response")
        .map_err(OpenAiSidecarError::other)?;
    let text = extract_openai_response_text(&result).map_err(OpenAiSidecarError::other)?;
    record_openai_sidecar_usage(model, Some(&result), None, destination).await;
    Ok(text)
}

fn validate_openai_completion(response: &Value, terminal_event: bool) -> Result<()> {
    // A successful HTTP status alone can also wrap an error or a queued response.
    // Without a status, require an output array or an explicit terminal SSE event.
    let terminal = match response.get("status") {
        Some(status) => matches!(status.as_str(), Some("completed" | "incomplete")),
        None => terminal_event || response["output"].is_array(),
    };
    anyhow::ensure!(
        terminal
            && response.is_object()
            && response["error"].is_null()
            && !matches!(response["type"].as_str(), Some("error" | "response.failed")),
        "OpenAI API did not return a completed response"
    );
    Ok(())
}

/// Collect text from an OpenAI Responses API SSE stream.
///
/// Parses `data: <json>` lines and accumulates text deltas from
/// `response.output_text.delta` events, stopping on completion/done.
async fn collect_openai_sse_text(
    response: reqwest::Response,
    model: &str,
    destination: Option<UsageDestination>,
) -> Result<String> {
    use futures::StreamExt;
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let mut buf = String::new();
    let mut resolved_model = None;

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.context("Error reading SSE stream")?;
        buf.push_str(&String::from_utf8_lossy(&bytes));

        // Process all complete lines in the buffer
        while let Some(newline_pos) = buf.find('\n') {
            let line = buf[..newline_pos].trim_end_matches('\r').to_string();
            buf = buf[newline_pos + 1..].to_string();

            if let Some(data) = crate::util::sse_data_line(&line) {
                if data == "[DONE]" {
                    return Ok(text);
                }
                if let Ok(event) = serde_json::from_str::<SseEvent>(data) {
                    if let Some(model) = openai_sidecar_response_model(event.response.as_ref()) {
                        resolved_model = Some(model.to_owned());
                    }
                    match event.kind.as_str() {
                        "response.output_text.delta" => {
                            if let Some(delta) = event.delta {
                                text.push_str(&delta);
                            }
                        }
                        "response.completed" | "response.incomplete" => {
                            anyhow::ensure!(event.error.is_none(), "OpenAI SSE completion error");
                            if let Some(response) = &event.response {
                                validate_openai_completion(response, true)?;
                            }
                            record_openai_sidecar_usage(
                                model,
                                event.response.as_ref(),
                                resolved_model.as_deref(),
                                destination,
                            )
                            .await;
                            return Ok(text);
                        }
                        "response.failed" | "response.cancelled" | "error" => {
                            let msg = event
                                .error
                                .as_ref()
                                .and_then(|e| e.as_str())
                                .unwrap_or("unknown error");
                            anyhow::bail!("OpenAI SSE error: {}", msg);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    Ok(text)
}

/// Keep the native inclusive counts until the pricing/telemetry boundary.
pub(super) fn parse_openai_usage(response: Option<&Value>) -> ResponseUsage {
    let Some(crate::message::StreamEvent::TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
    }) = response.and_then(jcode_provider_openai::stream::extract_usage_from_response)
    else {
        return ResponseUsage::default();
    };
    ResponseUsage {
        input: input_tokens,
        output: output_tokens,
        read: cache_read_input_tokens,
        write: cache_creation_input_tokens,
        ttls: None,
    }
}

pub(super) fn openai_sidecar_response_model(response: Option<&Value>) -> Option<&str> {
    jcode_provider_core::nonempty_response_model(
        response
            .and_then(|response| response.get("model"))
            .and_then(|model| model.as_str()),
    )
}

async fn record_openai_sidecar_usage(
    model: &str,
    response: Option<&Value>,
    observed_model: Option<&str>,
    destination: Option<UsageDestination>,
) {
    record_sidecar_usage(
        destination,
        "openai",
        model,
        openai_sidecar_response_model(response).or(observed_model),
        response.and_then(|r| r["service_tier"].as_str()),
        parse_openai_usage(response),
    )
    .await;
}

/// Both Claude credential paths receive the same Messages response shape.
pub(super) async fn parse_claude_response(
    response: reqwest::Response,
    model: &str,
    destination: Option<UsageDestination>,
) -> Result<String> {
    if !response.status().is_success() {
        return Err(SidecarHttpError {
            provider: "Claude",
            status: response.status(),
            body: error_body(response).await,
        }
        .into());
    }
    let result: ClaudeMessagesResponse = response
        .json()
        .await
        .context("Failed to parse Claude API response")?;
    anyhow::ensure!(
        result.error.is_none() && matches!(result.kind.as_deref(), None | Some("message")),
        "Claude API did not return a message"
    );
    record_sidecar_usage(
        destination,
        "claude",
        model,
        jcode_provider_core::nonempty_response_model(result.model.as_deref()),
        result.usage["speed"].as_str(),
        parse_claude_usage(&result.usage),
    )
    .await;

    Ok(result
        .content
        .into_iter()
        .filter_map(|block| match block {
            ClaudeContentBlock::Text { text } => Some(text),
            ClaudeContentBlock::Other => None,
        })
        .collect())
}

pub(super) fn parse_claude_usage(usage: &Value) -> ResponseUsage {
    let creation = &usage["cache_creation"];
    let five = creation["ephemeral_5m_input_tokens"].as_u64();
    let hour = creation["ephemeral_1h_input_tokens"].as_u64();
    let ttls = (five.is_some() || hour.is_some()).then_some(crate::message::CacheWriteTtls {
        five_minutes: five.unwrap_or(0),
        one_hour: hour.unwrap_or(0),
    });
    let write = usage["cache_creation_input_tokens"].as_u64().or_else(|| {
        let ttls = ttls?;
        ttls.five_minutes.checked_add(ttls.one_hour)
    });
    ResponseUsage {
        input: usage["input_tokens"].as_u64(),
        output: usage["output_tokens"].as_u64(),
        read: usage["cache_read_input_tokens"].as_u64(),
        write,
        ttls,
    }
}

/// Consume exactly one accepted attempt. Missing counters mean unpriced local
/// usage, not a provider token report. Sidecars have no local stream to forward.
async fn record_sidecar_usage(
    destination: Option<UsageDestination>,
    provider: &str,
    requested_model: &str,
    resolved_model: Option<&str>,
    tier: Option<&str>,
    usage: ResponseUsage,
) {
    if let Some(destination) = destination {
        let _local_event = destination
            .record(resolved_model.unwrap_or(requested_model), tier, usage)
            .await;
    }
    if !usage.has_counts() {
        return;
    }
    crate::telemetry::record_provider_usage_with_model_attribution(
        None,
        provider,
        requested_model,
        resolved_model,
        crate::telemetry::UsageSource::Sidecar,
        [usage.input, usage.output, usage.read, usage.write],
    );
}

/// Extract text from a non-streaming OpenAI Responses API JSON response.
fn extract_openai_response_text(result: &Value) -> Result<String> {
    validate_openai_completion(result, false)?;
    let mut text = String::new();
    if let Some(output) = result.get("output").and_then(|v| v.as_array()) {
        for item in output {
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if item_type == "message"
                && let Some(content) = item.get("content").and_then(|v| v.as_array())
            {
                for block in content {
                    let block_type = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if (block_type == "output_text" || block_type == "text")
                        && let Some(t) = block.get("text").and_then(|v| v.as_str())
                    {
                        text.push_str(t);
                    }
                }
            }
        }
    }
    Ok(text)
}

pub(super) fn build_claude_system_param(system: &str) -> Option<ClaudeApiSystem<'_>> {
    let mut blocks = Vec::new();
    blocks.push(ClaudeApiSystemBlock {
        block_type: "text",
        text: CLAUDE_OAUTH_BILLING_BLOCK,
    });
    if !system.is_empty() {
        blocks.push(ClaudeApiSystemBlock {
            block_type: "text",
            text: system,
        });
    }
    Some(ClaudeApiSystem::Blocks(blocks))
}

/// Build the system param for the direct API-key path.
///
/// The OAuth billing block is only valid for the subscription endpoint; a
/// direct API key talks to the standard Messages API. So this only carries
/// the caller's own system prompt (if any).
pub(super) fn build_claude_api_key_system_param(system: &str) -> Option<ClaudeApiSystem<'_>> {
    if system.is_empty() {
        return None;
    }
    Some(ClaudeApiSystem::Blocks(vec![ClaudeApiSystemBlock {
        block_type: "text",
        text: system,
    }]))
}

/// Whether the sidecar's Claude backend should use the direct API key rather
/// than OAuth. True when the runtime is pinned to Anthropic API-key mode
/// (`claude-api`), or when no OAuth credentials are present at all. Mirrors the
/// main provider's resolution so memory features authenticate the same way the
/// agent does.
pub(super) fn anthropic_sidecar_prefers_api_key() -> bool {
    match jcode_provider_core::runtime_env_pinned_mode(
        jcode_provider_core::DualAuthProvider::Anthropic,
    ) {
        Some(jcode_provider_core::AuthMode::ApiKey) => true,
        Some(jcode_provider_core::AuthMode::Oauth) => false,
        None => auth::claude::load_credentials().is_err(),
    }
}

/// Recognize the Anthropic "OAuth not allowed for this organization" 403 so the
/// sidecar can transparently fall back to the API key.
pub(super) fn is_anthropic_oauth_forbidden(err: &anyhow::Error) -> bool {
    let msg = err.to_string();
    msg.contains("403")
        && (msg.contains("OAuth authentication is currently not allowed")
            || msg.contains("permission_error"))
}
