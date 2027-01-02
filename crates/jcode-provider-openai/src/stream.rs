use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bytes::Bytes;
use futures::Stream;
use jcode_message_types::{StreamEvent, sanitize_tool_id};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

static FALLBACK_TOOL_CALL_COUNTER: AtomicU64 = AtomicU64::new(1);
static NORMALIZED_NULL_TOOL_ARGUMENTS: AtomicU64 = AtomicU64::new(0);

use crate::websocket_health::{is_structured_response_event, is_websocket_fallback_notice};

#[path = "stream_text.rs"]
mod text;
pub use text::ResponseText;

/// Only for `error` / `response.failed` envelopes. Preserve sibling causes
/// before selecting the human-readable message and retry hint.
pub fn extract_error_with_retry(frame: &Value) -> (String, Option<u64>) {
    let response = &frame["response"];
    let error = [&response["error"], &frame["error"]]
        .into_iter()
        .find(|error| !error.is_null())
        .unwrap_or(frame);
    let (message, hint) = format_stream_error(response, error);
    match jcode_provider_core::recovery::error_envelope_stop(frame) {
        Some(stop) => (format!("{} {message}", stop.marker()), None),
        None => (message, hint),
    }
}

fn format_stream_error(response: &Value, error: &Value) -> (String, Option<u64>) {
    let message = error
        .get("message")
        .and_then(|v| v.as_str())
        .or_else(|| error.as_str())
        .or_else(|| response["status_message"].as_str())
        .or_else(|| response["message"].as_str())
        .unwrap_or("OpenAI response stream error (unknown)")
        .to_string();
    let message_lower = message.to_lowercase();
    // Recovery needs both the overload code and any conflicting account error
    // type in the header, even when the provider repeats them in its prose.
    let code = error.get("code").and_then(Value::as_str);
    let overload = code == Some("server_is_overloaded");
    let error_type = error
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| !kind.trim().is_empty())
        .filter(|kind| !matches!(*kind, "error" | "response.failed" | "response.error"))
        .filter(|kind| overload || !message_lower.contains(&kind.to_lowercase()));
    let code = code.filter(|code| overload || !message_lower.contains(&code.to_lowercase()));

    let message = match (error_type, code) {
        (Some(kind), Some(code)) => format!("{kind} ({code}): {message}"),
        (Some(kind), None) => format!("{kind}: {message}"),
        (None, Some(code)) => format!("{code}: {message}"),
        (None, None) => message,
    };

    let retry_after = error
        .get("retry_after")
        .and_then(|v| v.as_u64())
        .or_else(|| response["retry_after"].as_u64());

    (message, retry_after)
}
#[derive(Deserialize, Debug)]
struct ResponseSseEvent {
    #[serde(rename = "type")]
    kind: String,
    item: Option<Value>,
    delta: Option<String>,
    item_id: Option<String>,
    output_index: Option<u64>,
    content_index: Option<Value>,
    annotation: Option<Value>,
    annotations: Option<Value>,
    part: Option<Value>,
    text: Option<Value>,
    summary_index: Option<u64>,
    call_id: Option<String>,
    name: Option<String>,
    arguments: Option<String>,
    input: Option<String>,
    response: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct StreamingToolCallState {
    identities: HashSet<String>,
    fallback_id: String,
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
    emitted_id: Option<String>,
    started: bool,
    emitted_arguments: usize,
    complete: bool,
    order: usize,
}

fn normalize_openai_tool_arguments(raw_arguments: String) -> String {
    let trimmed = raw_arguments.trim();
    if trimmed.is_empty() || trimmed == "null" {
        let total = NORMALIZED_NULL_TOOL_ARGUMENTS.fetch_add(1, Ordering::Relaxed) + 1;
        jcode_logging::warn(&format!(
            "[openai] Normalized empty/null tool arguments to empty object (total={})",
            total
        ));
        "{}".to_string()
    } else {
        raw_arguments
    }
}

fn streaming_tool_item_id(item: &Value) -> Option<String> {
    item.get("id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.trim().is_empty())
        .or_else(|| {
            item.get("item_id")
                .and_then(|v| v.as_str())
                .filter(|id| !id.trim().is_empty())
        })
        .map(|id| id.to_string())
}

fn tool_call_state<'a>(
    calls: &'a mut HashMap<String, StreamingToolCallState>,
    completed: &mut HashSet<String>,
    output_index: Option<u64>,
    item_id: Option<&str>,
    call_id: Option<&str>,
) -> Option<&'a mut StreamingToolCallState> {
    let item_id = item_id.filter(|id| !id.trim().is_empty());
    let call_id = call_id.filter(|id| !id.trim().is_empty());
    // Some Responses-compatible providers regenerate item IDs on every event.
    // output_index is stable even on argument deltas without a call_id. Keep
    // aliases so item-only/call-only snapshots still find the same call.
    // Keep raw item IDs for callers of the public parser's completed-item set,
    // and namespace synthetic identities away from ordinary provider IDs.
    let identities: Vec<String> = output_index
        .map(|index| format!("\0output:{index}"))
        .into_iter()
        .chain(item_id.map(str::to_string))
        .chain(call_id.map(|id| format!("\0call:{id}")))
        .collect();
    if identities.iter().any(|id| completed.contains(id)) {
        completed.extend(identities);
        return None;
    }
    let key = identities
        .iter()
        .find_map(|identity| {
            calls
                .iter()
                .find_map(|(key, state)| state.identities.contains(identity).then(|| key.clone()))
        })
        .or_else(|| identities.first().cloned())?;
    let order = calls.values().map(|state| state.order).max().unwrap_or(0) + 1;
    let state = calls.entry(key).or_insert_with(|| StreamingToolCallState {
        order,
        fallback_id: item_id.or(call_id).map(str::to_string).unwrap_or_else(|| {
            format!(
                "fallback_call_{}",
                FALLBACK_TOOL_CALL_COUNTER.fetch_add(1, Ordering::Relaxed)
            )
        }),
        ..Default::default()
    });
    state.identities.extend(identities);
    Some(state)
}

fn update_tool_call_from_item(
    state: &mut StreamingToolCallState,
    item: &Value,
    complete: bool,
) -> bool {
    if let Some(id) = item
        .get("call_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
    {
        state.call_id = Some(id.to_string());
    }
    if let Some(name) = item.get("name").and_then(Value::as_str) {
        state.name = Some(name.to_string());
    }
    let arguments = item
        .get("arguments")
        .or_else(|| item.get("input"))
        .map(|value| {
            value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string())
        });
    if complete {
        complete_tool_arguments(state, arguments)
    } else {
        if state.arguments.is_empty() {
            state.arguments = arguments.unwrap_or_default();
        }
        true
    }
}

fn inconsistent_tool_arguments() -> Option<StreamEvent> {
    Some(StreamEvent::Error {
        message: "OpenAI tool argument snapshot differs from streamed arguments".to_string(),
        retry_after_secs: None,
    })
}

fn stream_tool_calls(
    calls: &mut HashMap<String, StreamingToolCallState>,
    completed: &mut HashSet<String>,
    pending: &mut VecDeque<StreamEvent>,
) -> Option<StreamEvent> {
    // Keyed events let every named call advance independently, even when an
    // earlier call has not supplied any arguments yet.
    let mut ready: Vec<_> = calls
        .iter()
        .filter(|(_, state)| {
            state.started || state.name.as_ref().is_some_and(|name| !name.is_empty())
        })
        .map(|(id, state)| (state.order, id.clone()))
        .collect();
    ready.sort_by_key(|(order, _)| *order);
    for (_, item_id) in ready {
        let state = calls.get_mut(&item_id).expect("selected tool call");
        let id = state
            .emitted_id
            .get_or_insert_with(|| {
                sanitize_tool_id(
                    state
                        .call_id
                        .as_deref()
                        .filter(|id| !id.trim().is_empty())
                        .unwrap_or(&state.fallback_id),
                )
            })
            .clone();
        if !state.started {
            pending.push_back(StreamEvent::ToolUseStart {
                id: id.clone(),
                name: state.name.clone().expect("named tool call"),
            });
            state.started = true;
        }
        if state.complete {
            state.arguments = normalize_openai_tool_arguments(std::mem::take(&mut state.arguments));
        }
        // Hold only a possible empty/null value until it can be normalized.
        // Ordinary JSON fragments flow through without waiting for valid JSON.
        if state.complete || !"null".starts_with(state.arguments.trim()) {
            let delta = &state.arguments[state.emitted_arguments..];
            if !delta.is_empty() {
                pending.push_back(StreamEvent::ToolInputDeltaFor {
                    id: id.clone(),
                    delta: delta.to_string(),
                });
                state.emitted_arguments = state.arguments.len();
            }
        }
        if !state.complete {
            continue;
        }
        pending.push_back(StreamEvent::ToolUseEndFor { id });
        let state = calls.remove(&item_id).expect("completed tool call");
        completed.extend(state.identities);
    }
    pending.pop_front()
}

fn complete_tool_arguments(state: &mut StreamingToolCallState, arguments: Option<String>) -> bool {
    if let Some(arguments) = arguments {
        // A done snapshot normally repeats the deltas. Only its unseen suffix
        // may be appended, otherwise the consumer would parse duplicated JSON.
        if !arguments.starts_with(&state.arguments[..state.emitted_arguments]) {
            return false;
        }
        state.arguments = arguments;
    }
    state.complete = true;
    true
}

pub fn parse_openai_response_event(
    data: &str,
    response_text: &mut ResponseText,
    saw_thinking_delta: &mut bool,
    streaming_tool_calls: &mut HashMap<String, StreamingToolCallState>,
    completed_tool_items: &mut HashSet<String>,
    pending: &mut VecDeque<StreamEvent>,
) -> Option<StreamEvent> {
    parse_event(
        data,
        response_text,
        saw_thinking_delta,
        streaming_tool_calls,
        completed_tool_items,
        pending,
        &mut EventMetadata::default(),
    )
}

#[derive(Default)]
struct EventMetadata {
    model: Option<String>,
    persistent: bool,
    // A previous message's late citations and boundary precede any next item.
    before: VecDeque<StreamEvent>,
    // Only stateless, client-executed tools need complete output replay. Keep
    // it on this stream, never in general provider-native history or logs.
    output: Option<Vec<Value>>,
    completed: bool,
}

fn parse_event(
    data: &str,
    response_text: &mut ResponseText,
    saw_thinking_delta: &mut bool,
    streaming_tool_calls: &mut HashMap<String, StreamingToolCallState>,
    completed_tool_items: &mut HashSet<String>,
    pending: &mut VecDeque<StreamEvent>,
    metadata: &mut EventMetadata,
) -> Option<StreamEvent> {
    // Use only upstream response metadata, never the requested model alias.
    // Keep this in the shared parser so WebSocket and HTTP transports agree.
    let mut event = parse_openai_response_event_inner(
        data,
        response_text,
        saw_thinking_delta,
        streaming_tool_calls,
        completed_tool_items,
        pending,
        metadata,
    );
    if let Some(model) = metadata.model.take() {
        if let Some(event) = event {
            pending.push_front(event);
        }
        event = Some(StreamEvent::ResolvedModel { model });
    }
    if !metadata.before.is_empty() {
        if let Some(event) = event {
            pending.push_front(event);
        }
        while let Some(prior) = metadata.before.pop_back() {
            pending.push_front(prior);
        }
        return pending.pop_front();
    }
    event
}

fn parse_openai_response_event_inner(
    data: &str,
    response_text: &mut ResponseText,
    saw_thinking_delta: &mut bool,
    streaming_tool_calls: &mut HashMap<String, StreamingToolCallState>,
    completed_tool_items: &mut HashSet<String>,
    pending: &mut VecDeque<StreamEvent>,
    metadata: &mut EventMetadata,
) -> Option<StreamEvent> {
    if data == "[DONE]" {
        response_text.finish(None, pending);
        pending.push_back(StreamEvent::MessageEnd { stop_reason: None });
        return pending.pop_front();
    }

    if is_websocket_fallback_notice(data) {
        if let Some(stop) = jcode_provider_core::recovery::error_body_stop(data) {
            return Some(StreamEvent::Error {
                message: stop.marker().into(),
                retry_after_secs: None,
            });
        }
        jcode_logging::warn("OpenAI stream transport notice (body omitted)");
        return None;
    }

    if data
        .to_lowercase()
        .contains("stream disconnected before completion")
        && !is_structured_response_event(data)
    {
        return Some(StreamEvent::Error {
            message: data.to_string(),
            retry_after_secs: None,
        });
    }

    let mut event: ResponseSseEvent = match serde_json::from_str(data) {
        Ok(parsed) => parsed,
        Err(error) => {
            jcode_logging::warn(&format!(
                "OpenAI SSE JSON parse failed: {} (payload omitted)",
                error
            ));
            return None;
        }
    };

    metadata.model = event
        .response
        .as_ref()
        .and_then(|response| response.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.trim().is_empty())
        .map(str::to_owned);

    if matches!(
        event.kind.as_str(),
        "response.completed" | "response.incomplete"
    ) && let Some(response) = event.response.as_ref()
    {
        jcode_logging::info(&format!(
            "OPENAI_CACHE_RESPONSE: {}",
            cache_response_evidence(response)
        ));
    }

    match event.kind.as_str() {
        "response.completed" | "response.incomplete" => {
            response_text.finish(event.response.as_ref(), pending)
        }
        "response.output_text.annotation.added"
        | "response.output_text.done"
        | "response.content_part.done" => {
            response_text.metadata(event);
            return None;
        }
        "response.in_progress" | "rate_limits.updated" => {}
        _ if !response_text.boundary.is_empty() => response_text.finish(None, &mut metadata.before),
        _ => {}
    }

    if let Some(items) = metadata.output.as_mut() {
        match event.kind.as_str() {
            "response.output_item.done" => items.extend(event.item.iter().cloned()),
            "response.completed" => {
                metadata.completed = true;
                // Prefer the authoritative output. Some compatible endpoints
                // only expose the completed items in the preceding SSE frames.
                if let Some(Value::Array(output)) =
                    event.response.as_mut().and_then(|r| r.get_mut("output"))
                    && !output.is_empty()
                {
                    *items = std::mem::take(output);
                }
            }
            _ => {}
        }
    }

    match event.kind.as_str() {
        "response.created" => {
            return event.response.as_ref().and_then(extract_service_tier);
        }
        "response.output_text.delta" => return response_text.delta(event),
        "response.reasoning_summary_part.added" => {
            // Each summary part is a separate paragraph, not another token
            // chunk. Preserve its boundary just as the item.done fallback's
            // summary.join("\n") does, without splitting ordinary deltas or
            // adding a leading blank line before the first part.
            if event.summary_index.is_some_and(|index| index > 0) && *saw_thinking_delta {
                return Some(StreamEvent::ThinkingDelta("\n".to_string()));
            }
        }
        "response.reasoning.delta" | "response.reasoning_summary_text.delta" => {
            if let Some(delta) = event.delta {
                *saw_thinking_delta = true;
                return Some(StreamEvent::ThinkingDelta(delta));
            }
        }
        "response.reasoning.done" | "response.output_item.added" => {
            if let Some(item) = &event.item {
                if item.get("type").and_then(Value::as_str) == Some("web_search_call") {
                    return Some(StreamEvent::ProviderNative {
                        provider: jcode_message_types::provider_native::PROVIDER_NATIVE_OPENAI
                            .to_string(),
                        item: item.clone(),
                    });
                }
                if item.get("type").and_then(|v| v.as_str()) == Some("reasoning") {
                    return Some(StreamEvent::ThinkingStart);
                }
                if matches!(
                    item.get("type").and_then(|v| v.as_str()),
                    Some("function_call") | Some("custom_tool_call")
                ) {
                    let state = tool_call_state(
                        streaming_tool_calls,
                        completed_tool_items,
                        event.output_index,
                        streaming_tool_item_id(item).as_deref(),
                        item.get("call_id").and_then(Value::as_str),
                    )?;
                    update_tool_call_from_item(state, item, false);
                    return stream_tool_calls(streaming_tool_calls, completed_tool_items, pending);
                }
            }
        }
        "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
            let state = tool_call_state(
                streaming_tool_calls,
                completed_tool_items,
                event.output_index,
                event.item_id.as_deref(),
                event.call_id.as_deref(),
            )?;
            if let Some(call_id) = event.call_id.filter(|id| !id.trim().is_empty()) {
                state.call_id = Some(call_id);
            }
            if let Some(name) = event.name {
                state.name = Some(name);
            }
            if let Some(delta) = event.delta {
                state.arguments.push_str(&delta);
            }
            return stream_tool_calls(streaming_tool_calls, completed_tool_items, pending);
        }
        "response.function_call_arguments.done" | "response.custom_tool_call_input.done" => {
            let state = tool_call_state(
                streaming_tool_calls,
                completed_tool_items,
                event.output_index,
                event.item_id.as_deref(),
                event.call_id.as_deref(),
            )?;
            if let Some(call_id) = event.call_id.filter(|id| !id.trim().is_empty()) {
                state.call_id = Some(call_id);
            }
            if let Some(name) = event.name {
                state.name = Some(name);
            }
            if !complete_tool_arguments(state, event.arguments.or(event.input)) {
                return inconsistent_tool_arguments();
            }
            return stream_tool_calls(streaming_tool_calls, completed_tool_items, pending);
        }
        "response.output_item.done" => {
            if let Some(item) = event.item {
                use jcode_message_types::provider_native::{
                    OPENAI_MESSAGE_PHASE, PROVIDER_NATIVE_OPENAI, is_openai_timing_item,
                };
                if metadata.persistent && is_openai_timing_item(&item) {
                    return Some(StreamEvent::ProviderNative {
                        provider: PROVIDER_NATIVE_OPENAI.into(),
                        item,
                    });
                }
                if matches!(
                    item.get("type").and_then(|v| v.as_str()),
                    Some("function_call") | Some("custom_tool_call")
                ) && (event.output_index.is_some()
                    || streaming_tool_item_id(&item).is_some()
                    || item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !id.trim().is_empty()))
                {
                    let state = tool_call_state(
                        streaming_tool_calls,
                        completed_tool_items,
                        event.output_index,
                        streaming_tool_item_id(&item).as_deref(),
                        item.get("call_id").and_then(Value::as_str),
                    )?;
                    if !update_tool_call_from_item(state, &item, true) {
                        return inconsistent_tool_arguments();
                    }
                    return stream_tool_calls(streaming_tool_calls, completed_tool_items, pending);
                }
                let is_message = item.get("type").and_then(Value::as_str) == Some("message");
                let phase = if metadata.persistent && is_message {
                    item["phase"]
                        .as_str()
                        .filter(|p| matches!(*p, "commentary" | "final_answer"))
                        .map(str::to_owned)
                } else {
                    None
                };
                let first =
                    handle_openai_output_item(item, response_text, saw_thinking_delta, pending);
                if is_message {
                    // Some endpoints only supply URLs on response.completed.
                    // Keep the citation frame open for that snapshot, but do
                    // not delay ordinary messages or their streamed text.
                    let boundary = if response_text.has_markers() {
                        &mut response_text.boundary
                    } else {
                        &mut *pending
                    };
                    // Follow the text (including late citation corrections) with
                    // its phase without saving a second copy of the answer.
                    if let Some(phase) = phase {
                        boundary.push_back(StreamEvent::ProviderNative {
                            provider: PROVIDER_NATIVE_OPENAI.into(),
                            item: serde_json::json!({"type":OPENAI_MESSAGE_PHASE, "phase":phase}),
                        });
                    }
                    // output_item.done, not reasoning or response.completed, is
                    // the actual assistant-message boundary. Preserve fallback
                    // text before the marker and reset deduplication per message.
                    boundary.push_back(StreamEvent::TextDone);
                }
                return first.or_else(|| pending.pop_front());
            }
        }
        "response.incomplete" => {
            if let Some(tier) = event.response.as_ref().and_then(extract_service_tier) {
                pending.push_back(tier);
            }
            let stop_reason = event
                .response
                .as_ref()
                .and_then(|response| extract_stop_reason_from_response(response, false))
                .or_else(|| Some("incomplete".to_string()));
            if let Some(response) = event.response
                && let Some(usage_event) = extract_usage_from_response(&response)
            {
                pending.push_back(usage_event);
            }
            pending.push_back(StreamEvent::MessageEnd { stop_reason });
            return pending.pop_front();
        }
        "response.completed" => {
            if let Some(tier) = event.response.as_ref().and_then(extract_service_tier) {
                pending.push_back(tier);
            }
            // A progress message can precede a tool call in the same response.
            // Marking that batch as truncated discards its calls and forces a
            // full replay instead of answering them on the warm WebSocket.
            let tools_complete =
                !completed_tool_items.is_empty() && streaming_tool_calls.is_empty();
            let stop_reason = event
                .response
                .as_ref()
                .and_then(|response| extract_stop_reason_from_response(response, tools_complete));
            if let Some(response) = event.response
                && let Some(usage_event) = extract_usage_from_response(&response)
            {
                pending.push_back(usage_event);
            }
            pending.push_back(StreamEvent::MessageEnd { stop_reason });
            return pending.pop_front();
        }
        "response.failed" | "response.error" | "error" => {
            jcode_logging::warn(&format!(
                "OpenAI stream error event (type={}, body omitted)",
                event.kind
            ));
            // Decode uncommon error frames in full without allocating for
            // arbitrary extra fields on every token or tool-argument delta.
            let (message, retry_after_secs) = match serde_json::from_str(data) {
                Ok(frame) => extract_error_with_retry(&frame),
                // The typed event may have skipped an invalid diagnostic
                // field. An error still ends the stream, never silently drop it.
                Err(_) => {
                    let message = jcode_provider_core::recovery::turn_stop(data)
                        .map_or("OpenAI stream returned an invalid error envelope", |stop| {
                            stop.marker()
                        });
                    (message.to_owned(), None)
                }
            };
            return Some(StreamEvent::Error {
                message,
                retry_after_secs,
            });
        }
        _ => {}
    }

    None
}

// Keep this explicitly allowlisted. Never log the response body: it can contain
// user text, tool arguments, encrypted reasoning, and provider-private fields.
fn cache_response_evidence(response: &Value) -> Value {
    let identifier = |field: &str| {
        response.get(field).and_then(Value::as_str).filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._/".contains(&c))
        })
    };
    let usage = response.get("usage");
    let diagnostic = response.get("prompt_cache_diagnostics");
    let allowed_diagnostic = |field: &str, allowed: &[&str]| {
        diagnostic
            .and_then(|value| value.get(field))
            .and_then(Value::as_str)
            .filter(|value| allowed.contains(value))
            .map(str::to_owned)
    };
    serde_json::json!({
        "response_id_hash": response.get("id").and_then(Value::as_str)
            .map(|id| jcode_provider_core::fingerprint::stable_hash_json(&Value::String(id.to_owned()))),
        "model": identifier("model"),
        "service_tier": identifier("service_tier"),
        "input_tokens": usage.and_then(|value| value.get("input_tokens")).and_then(Value::as_u64),
        "cached_tokens": usage.and_then(|value| extract_input_token_detail(value, "cached_tokens")),
        "cache_write_tokens": usage.and_then(|value| extract_input_token_detail(value, "cache_write_tokens")),
        "diagnostic_type": allowed_diagnostic("type", &["cache_hit", "cache_miss", "comparison_response_not_found", "unavailable"]),
        "diagnostic_reason": allowed_diagnostic("reason", &[
            "model_changed", "prompt_cache_key_changed", "service_tier_changed", "tools_changed",
            "text_format_changed", "reasoning_effort_changed", "verbosity_changed", "context_compacted", "input_changed",
        ]),
        "comparison_reusable_tokens": diagnostic.and_then(|value| value.get("comparison_reusable_tokens")).and_then(Value::as_u64),
        "cache_missed_tokens": diagnostic.and_then(|value| value.get("cache_missed_tokens")).and_then(Value::as_u64),
    })
}

fn extract_service_tier(response: &Value) -> Option<StreamEvent> {
    let tier = response.get("service_tier")?.as_str()?.trim();
    (!tier.is_empty()).then(|| StreamEvent::ServiceTier {
        tier: tier.to_string(),
        requested: None,
    })
}

fn extract_last_assistant_message_phase(response: &Value) -> Option<String> {
    let output = response.get("output")?.as_array()?;
    output.iter().rev().find_map(|item| {
        if item.get("type").and_then(|v| v.as_str()) != Some("message") {
            return None;
        }
        if item.get("role").and_then(|v| v.as_str()) != Some("assistant") {
            return None;
        }
        item.get("phase")
            .and_then(|v| v.as_str())
            .map(|phase| phase.to_string())
    })
}

fn extract_stop_reason_from_response(response: &Value, tools_complete: bool) -> Option<String> {
    let status = response.get("status").and_then(|v| v.as_str());
    if status == Some("completed") {
        if !tools_complete
            && extract_last_assistant_message_phase(response).as_deref() == Some("commentary")
        {
            return Some("commentary".to_string());
        }
        return None;
    }

    let incomplete_reason = response
        .get("incomplete_details")
        .and_then(|v| v.get("reason"))
        .and_then(|v| v.as_str());

    if let Some(reason) = incomplete_reason {
        return Some(reason.to_string());
    }

    status
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
}

pub fn handle_openai_output_item(
    item: Value,
    response_text: &mut ResponseText,
    saw_thinking_delta: &mut bool,
    pending: &mut VecDeque<StreamEvent>,
) -> Option<StreamEvent> {
    let item_type = item.get("type")?.as_str()?;
    match item_type {
        "compaction" => {
            let encrypted_content = item
                .get("encrypted_content")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string())?;
            return Some(StreamEvent::Compaction {
                trigger: "openai_native_auto".to_string(),
                pre_tokens: None,
                openai_encrypted_content: Some(encrypted_content),
            });
        }
        "function_call" | "custom_tool_call" => {
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let raw_arguments = item
                .get("arguments")
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .or_else(|| {
                    item.get("input").and_then(|v| {
                        if v.is_object() || v.is_array() {
                            Some(v.to_string())
                        } else {
                            v.as_str().map(|s| s.to_string())
                        }
                    })
                })
                .unwrap_or_else(|| "{}".to_string());
            let arguments = normalize_openai_tool_arguments(raw_arguments);

            pending.push_back(StreamEvent::ToolUseStart {
                id: call_id.clone(),
                name,
            });
            pending.push_back(StreamEvent::ToolInputDeltaFor {
                id: call_id.clone(),
                delta: arguments,
            });
            pending.push_back(StreamEvent::ToolUseEndFor { id: call_id });
            return pending.pop_front();
        }
        "image_generation_call" => {
            if let Some(event) = handle_openai_image_generation_item(&item, pending) {
                return Some(event);
            }
        }
        "web_search_call" => {
            // Hosted web search already ran on OpenAI's side. Keep the item
            // verbatim so it is replayed in later requests.
            return Some(StreamEvent::ProviderNative {
                provider: jcode_message_types::provider_native::PROVIDER_NATIVE_OPENAI.to_string(),
                item,
            });
        }
        "message" => return response_text.message(&item),
        "reasoning" => {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let mut summary = Vec::new();
            if let Some(summary_arr) = item.get("summary").and_then(|v| v.as_array()) {
                for summary_item in summary_arr {
                    if summary_item.get("type").and_then(|v| v.as_str()) == Some("summary_text")
                        && let Some(text) = summary_item.get("text").and_then(|v| v.as_str())
                    {
                        summary.push(text.to_string());
                    }
                }
            }
            let encrypted_content = item
                .get("encrypted_content")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string());
            let status = item
                .get("status")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string());

            if !id.is_empty() && (encrypted_content.is_some() || !summary.is_empty()) {
                pending.push_back(StreamEvent::OpenAIReasoning {
                    id,
                    summary: summary.clone(),
                    encrypted_content,
                    status,
                });
            }

            // Only replay the full summary when it was NOT already streamed
            // live via `response.reasoning_summary_text.delta`; otherwise the
            // thinking text renders twice (once streamed, once from item.done).
            if !summary.is_empty() && !*saw_thinking_delta {
                pending.push_back(StreamEvent::ThinkingStart);
                pending.push_back(StreamEvent::ThinkingDelta(summary.join("\n")));
                pending.push_back(StreamEvent::ThinkingEnd);
                return pending.pop_front();
            }
            return pending.pop_front();
        }
        _ => {}
    }

    None
}

fn handle_openai_image_generation_item(
    item: &Value,
    pending: &mut VecDeque<StreamEvent>,
) -> Option<StreamEvent> {
    let result_b64 = item.get("result")?.as_str()?;
    if result_b64.is_empty() {
        return None;
    }

    let image_bytes = match BASE64_STANDARD.decode(result_b64) {
        Ok(bytes) => bytes,
        Err(err) => {
            jcode_logging::warn(&format!(
                "OpenAI image_generation_call returned invalid base64: {}",
                err
            ));
            return Some(StreamEvent::TextDelta(
                "\n[Generated image received, but Jcode could not decode it.]\n".to_string(),
            ));
        }
    };

    let output_format = item
        .get("output_format")
        .and_then(|v| v.as_str())
        .unwrap_or("png");
    let extension = match output_format {
        "jpeg" | "jpg" => "jpg",
        "webp" => "webp",
        _ => "png",
    };
    let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("image");
    let safe_id: String = item_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-')
        .take(80)
        .collect();
    let safe_id = if safe_id.is_empty() {
        "image".to_string()
    } else {
        safe_id
    };
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let dir = std::env::current_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(".jcode")
        .join("generated-images");
    if let Err(err) = std::fs::create_dir_all(&dir) {
        jcode_logging::warn(&format!(
            "Failed to create OpenAI generated image directory: {}",
            err
        ));
        return Some(StreamEvent::TextDelta(format!(
            "\n[Generated image received ({} bytes), but Jcode could not save it.]\n",
            image_bytes.len()
        )));
    }

    let filename = format!("{}-{}.{}", timestamp_ms, safe_id, extension);
    let path = dir.join(filename);
    if let Err(err) = std::fs::write(&path, image_bytes) {
        jcode_logging::warn(&format!("Failed to save OpenAI generated image: {}", err));
        return Some(StreamEvent::TextDelta(
            "\n[Generated image received, but Jcode could not save it.]\n".to_string(),
        ));
    }

    let metadata_path = path.with_extension("json");
    let mut response_item = item.clone();
    if let Some(object) = response_item.as_object_mut() {
        object.remove("result");
    }
    let revised_prompt = item
        .get("revised_prompt")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let metadata = serde_json::json!({
        "schema_version": 1,
        "provider": "openai",
        "native_tool": "image_generation",
        "id": item_id,
        "status": item.get("status").and_then(|v| v.as_str()),
        "created_at_unix_ms": timestamp_ms,
        "image_path": path.display().to_string(),
        "output_format": output_format,
        "byte_count": std::fs::metadata(&path).map(|m| m.len()).unwrap_or_default(),
        "revised_prompt": revised_prompt,
        "response_item": response_item,
    });
    let metadata_path_string = match serde_json::to_vec_pretty(&metadata).ok().and_then(|bytes| {
        std::fs::write(&metadata_path, bytes)
            .ok()
            .map(|_| metadata_path.clone())
    }) {
        Some(path) => Some(path.display().to_string()),
        None => {
            jcode_logging::warn("Failed to save OpenAI generated image metadata");
            None
        }
    };

    let mut markdown = format!(
        "\n![Generated image]({})\n\nGenerated image saved to `{}`.",
        path.display(),
        path.display()
    );
    if let Some(metadata_path) = metadata_path_string.as_deref() {
        markdown.push_str(&format!("\nMetadata saved to `{}`.", metadata_path));
    }
    markdown.push('\n');

    pending.push_back(StreamEvent::TextDelta(markdown));

    Some(StreamEvent::GeneratedImage {
        id: item_id.to_string(),
        path: path.display().to_string(),
        metadata_path: metadata_path_string,
        output_format: output_format.to_string(),
        revised_prompt,
    })
}

pub struct OpenAIResponsesStream {
    metadata: EventMetadata,
    last_transport_activity: std::time::Instant,
    transport_bytes: u64,
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    buffer: String,
    /// Carries incomplete multi-byte UTF-8 sequences across chunk boundaries
    /// so split CJK characters are not dropped (#609).
    utf8: jcode_core::util::Utf8StreamDecoder,
    pending: VecDeque<StreamEvent>,
    resolved_model: Option<String>,
    response_text: ResponseText,
    saw_thinking_delta: bool,
    streaming_tool_calls: HashMap<String, StreamingToolCallState>,
    completed_tool_items: HashSet<String>,
}

impl OpenAIResponsesStream {
    pub fn new(stream: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static) -> Self {
        Self {
            metadata: EventMetadata::default(),
            last_transport_activity: std::time::Instant::now(),
            transport_bytes: 0,
            inner: Box::pin(futures::StreamExt::fuse(stream)),
            buffer: String::new(),
            utf8: jcode_core::util::Utf8StreamDecoder::new(),
            pending: VecDeque::new(),
            resolved_model: None,
            response_text: ResponseText::default(),
            saw_thinking_delta: false,
            streaming_tool_calls: HashMap::new(),
            completed_tool_items: HashSet::new(),
        }
    }

    /// Only native Persistent Responses support replay of hosted clock state.
    pub fn with_persistent_reasoning(mut self, persistent: bool) -> Self {
        self.metadata.persistent = persistent;
        self
    }

    pub fn capture_output(&mut self) {
        self.metadata.output = Some(Vec::new());
    }

    /// A truncated response or bare [DONE] is not authorization to execute a call.
    pub fn take_completed_output(&mut self) -> Option<Vec<Value>> {
        self.metadata
            .output
            .take()
            .filter(|_| self.metadata.completed)
    }

    /// Includes SSE comments and status events that do not produce agent events.
    pub fn transport_idle_for(&self) -> std::time::Duration {
        self.last_transport_activity.elapsed()
    }

    pub fn transport_bytes(&self) -> u64 {
        self.transport_bytes
    }

    fn parse_next_event(&mut self) -> Option<StreamEvent> {
        if let Some(event) = self.pending.pop_front() {
            return Some(event);
        }

        while let Some((end, next)) = find_event_boundary(&self.buffer) {
            let event_str = self.buffer[..end].to_string();
            self.buffer = self.buffer[next..].to_string();
            if let Some(event) = self.parse_event_block(&event_str) {
                return Some(event);
            }
        }

        None
    }

    /// Parse whatever is left when the stream ends as a final event. Servers
    /// and proxies may close right after the last `data:` line, without the
    /// blank line that normally terminates an event (#2913).
    fn flush_trailing_event(&mut self) -> Option<StreamEvent> {
        if let Some(event) = self.pending.pop_front() {
            return Some(event);
        }
        let trailing = std::mem::take(&mut self.buffer);
        self.parse_event_block(&trailing)
    }

    fn parse_event_block(&mut self, event_str: &str) -> Option<StreamEvent> {
        let mut data_lines = Vec::new();
        for line in sse_event_lines(event_str) {
            if let Some(data) = jcode_core::util::sse_data_line(line) {
                data_lines.push(data);
            }
        }

        if data_lines.is_empty() {
            return None;
        }

        let data = data_lines.join("\n");
        parse_event(
            &data,
            &mut self.response_text,
            &mut self.saw_thinking_delta,
            &mut self.streaming_tool_calls,
            &mut self.completed_tool_items,
            &mut self.pending,
            &mut self.metadata,
        )
    }
}

/// Split an SSE event block into lines. Accepts LF, CRLF and bare CR line
/// terminators, all of which the SSE specification allows (#2911).
fn sse_event_lines(event: &str) -> impl Iterator<Item = &str> {
    event.split(['\r', '\n']).filter(|line| !line.is_empty())
}

/// Locate the next complete SSE event in `buffer`, accepting LF, CRLF and bare
/// CR blank lines as event terminators. Returns `(event_end, next_start)` byte
/// offsets, or `None` while no complete event has arrived yet (#2911).
fn find_event_boundary(buffer: &str) -> Option<(usize, usize)> {
    let bytes = buffer.as_bytes();
    let mut index = 0;
    let mut line_start = 0;
    let mut previous_line_end = 0;
    while index < bytes.len() {
        let terminator_len = match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => 2,
            b'\r' | b'\n' => 1,
            _ => {
                index += 1;
                continue;
            }
        };
        if index == line_start {
            // A blank line ends the event; its content stops where the last
            // non-empty line stopped.
            return Some((previous_line_end, index + terminator_len));
        }
        previous_line_end = index;
        index += terminator_len;
        line_start = index;
    }
    None
}

#[path = "stream_usage.rs"]
mod usage;
use usage::extract_input_token_detail;
pub use usage::extract_usage_from_response;

impl Stream for OpenAIResponsesStream {
    type Item = Result<StreamEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(event) = self.parse_next_event() {
                if let StreamEvent::ResolvedModel { model } = &event {
                    if self.resolved_model.as_ref() == Some(model) {
                        continue;
                    }
                    self.resolved_model = Some(model.clone());
                }
                return Poll::Ready(Some(Ok(event)));
            }

            match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    if !bytes.is_empty() {
                        self.last_transport_activity = std::time::Instant::now();
                        self.transport_bytes += bytes.len() as u64;
                    }
                    let text = self.utf8.decode(&bytes);
                    self.buffer.push_str(&text);
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(anyhow::Error::new(e).context("Stream error"))));
                }
                Poll::Ready(None) => {
                    if let Some(event) = self.flush_trailing_event() {
                        return Poll::Ready(Some(Ok(event)));
                    }
                    let this = &mut *self;
                    this.response_text.finish(None, &mut this.pending);
                    return Poll::Ready(this.pending.pop_front().map(Ok));
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "stream_benchmarks.rs"]
mod benchmarks;

#[cfg(test)]
#[path = "resolved_model_tests.rs"]
mod resolved_model_tests;

#[cfg(test)]
#[path = "stream_tool_tests.rs"]
mod stream_tool_tests;

#[cfg(test)]
#[path = "stream_citation_tests.rs"]
mod stream_citation_tests;

#[cfg(test)]
#[path = "text_framing_tests.rs"]
mod text_framing_tests;
