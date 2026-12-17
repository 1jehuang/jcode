//! Native Persistent reasoning and its client-side fallback for Codex and
//! compacted API conversations.
use super::*;
use jcode_message_types::{ContentBlock, Role};
use serde_json::json;

pub(super) fn supported(model: &str, effort: Option<&str>) -> bool {
    effort == Some("persistent")
        && jcode_provider_core::reasoning::supports_openai_persistent(model)
}

fn client_budget(start: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    // Legacy transcripts can lack timestamps. A wall-clock fallback changes
    // the prefix (and extends the budget) on every retry or tool callback.
    let deadline = start
        .and_then(|ts| ts.checked_add_signed(chrono::Duration::hours(24)))
        .map(|ts| ts.to_rfc3339())
        .unwrap_or_else(|| "24 hours after the start of this task".to_owned());
    json!({"role":"developer", "content":format!(
        "<persistent_mode>\nKeep working on the requested task until complete. Verify the result and follow through on useful in-scope next steps. Respect user boundaries. The task deadline is {deadline}. Use the clock if available to check time. Finish promptly once done, without waiting out the budget.\n</persistent_mode>"
    )})
}

fn is_context(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("<system-reminder>")
        || text.starts_with("[System reminder:")
        || jcode_base::todo::is_auto_poke_message(text)
        || jcode_base::message::is_background_task_notification_content(text)
        || is_swarm_delivery(text)
        || (text.starts_with("Agent ")
            && text.split_once("\n\n").is_some_and(|(_, body)| {
                body.starts_with("Lane plan:\n") || body.starts_with("Final response:\n")
            }))
}

// Matches `scope from sender: body` emitted by client_comm_message. A
// Markdown heading such as "# Notes from today: ..." isn't a channel.
fn is_swarm_delivery(text: &str) -> bool {
    let Some((scope, sender)) = text
        .split_once(": ")
        .and_then(|(header, _)| header.split_once(" from "))
    else {
        return false;
    };
    !sender.is_empty()
        && !sender.contains('\n')
        && (matches!(scope, "DM" | "Cross-swarm DM" | "broadcast")
            || (scope.starts_with('#') && scope.len() > 1 && !scope.contains(char::is_whitespace)))
}

fn starts_task(message: &ChatMessage) -> bool {
    !message.content.iter().any(|block| match block {
        ContentBlock::ToolResult { .. } | ContentBlock::OpenAICompaction { .. } => true,
        ContentBlock::Text { text, .. } => {
            // Provider-facing messages lack display roles. Strip only a
            // timestamp that Jcode attached to this particular message.
            let unstamped = message
                .timestamp
                .filter(|_| text.starts_with('['))
                .and_then(|ts| {
                    text.strip_prefix(&format!("[{}] ", ChatMessage::format_timestamp(&ts)))
                });
            is_context(unstamped.unwrap_or(text))
        }
        _ => false,
    })
}

// Match build_responses_input_with_media: each text/media run emits one
// user item. A rejected compaction emits its own user placeholder, which
// must not consume the next real prompt's timestamp.
fn user_item_sources(message: &ChatMessage) -> impl Iterator<Item = &ChatMessage> {
    let mut in_content = false;
    message.content.iter().filter_map(move |block| match block {
        ContentBlock::Text { .. } | ContentBlock::Image { .. } | ContentBlock::Video { .. }
            if !in_content =>
        {
            in_content = true;
            Some(message)
        }
        ContentBlock::ToolResult { .. } => {
            in_content = false;
            None
        }
        ContentBlock::OpenAICompaction { encrypted_content } => {
            in_content = false;
            (!jcode_provider_openai::openai_encrypted_content_is_sendable(encrypted_content))
                .then_some(message)
        }
        _ => None,
    })
}

/// Never move an already-sent developer message to the newest user-role
/// item. That invalidates the WebSocket cursor even on an append-only turn.
pub(super) fn insert_client_budgets(input: &mut Vec<Value>, messages: &[ChatMessage]) {
    let mut sources = messages
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(user_item_sources);
    let mut out = Vec::with_capacity(input.len() + 1);
    let mut needs_budget = true;
    for item in input.drain(..) {
        if item["type"] == "compaction" {
            needs_budget = true;
        } else if item["role"] == "user"
            && let Some(source) = sources.next()
            && starts_task(source)
        {
            out.push(client_budget(source.timestamp));
            needs_budget = false;
        } else if needs_budget && item["type"] == "function_call" {
            // A native compaction can hide the prompt but retain a tool
            // round. Keep the original relative budget, never restart it at
            // the timestamp of the next notification or split a call pair.
            out.push(client_budget(None));
            needs_budget = false;
        }
        out.push(item);
    }
    *input = out;
}

/// A compaction starts a new replay window. The first deadline in that
/// window marks where Persistent was activated, not a new tool result.
pub(super) fn configure(input: &mut Vec<Value>, tools: &mut Vec<Value>) -> Option<Value> {
    let start = input
        .iter()
        .rposition(|item| item["type"] == "compaction")
        .map_or(0, |i| i + 1);
    let window = &input[start..];
    let boundary = window
        .iter()
        .position(|item| item["type"] == "reasoning_deadline")
        .unwrap_or(window.len());
    let prior_output = window[..boundary].iter().any(|item| {
        item["role"] == "assistant"
            || matches!(
                item["type"].as_str(),
                Some(
                    "reasoning"
                        | "function_call"
                        | "function_call_output"
                        | "custom_tool_call"
                        | "web_search_call"
                )
            )
    });
    if prior_output && start != 0 {
        // The envelope cannot enable Persistent after output, and adding
        // the clock via configuration_update requires unabridged tool history.
        // Keep the encrypted context and completed calls, not a doomed retry.
        // The caller supplies the same client deadline as on the Codex route.
        strip_timing(input);
        return Some(openai_stream_runtime::reasoning_payload("max"));
    }

    let reasoning = json!({"experimental":{"persistent":{"deadline":"24h"}}});
    let clock = json!({"type":"clock"});
    tools.retain(|tool| tool["type"] != "function" || tool["name"] != "clock");
    if prior_output {
        // With store=false restore the original switch just before its
        // recorded deadline on follow-ups. This branch has no compaction.
        input.insert(
            boundary,
            json!({
                "type":"configuration_update", "reasoning":reasoning,
                "tools":{"add":[{"definition":clock}]}
            }),
        );
        None
    } else {
        tools.push(clock);
        Some(reasoning)
    }
}

fn is_update(item: &Value) -> bool {
    item["type"] == "configuration_update"
        && item.pointer("/reasoning/experimental/persistent").is_some()
}

pub(super) fn enabled(request: &Value) -> bool {
    request
        .pointer("/reasoning/experimental/persistent")
        .is_some()
        || (request.get("reasoning").is_none()
            && request["input"]
                .as_array()
                .is_some_and(|input| input.iter().any(is_update)))
}

/// A compatible endpoint that rejects the hosted clock cannot accept any of
/// its historical state either. Never mutate the actual session or preference.
pub(super) fn without_clock(request: &Value) -> Value {
    let mut fallback = request.clone();
    if let Some(tools) = fallback["tools"].as_array_mut() {
        tools.retain(|tool| tool["type"] != "clock");
    }
    if let Some(input) = fallback["input"].as_array_mut() {
        strip_timing(input);
    }
    fallback["reasoning"] = openai_stream_runtime::reasoning_payload("max");
    fallback
}

fn strip_timing(input: &mut Vec<Value>) {
    input.retain(|item| {
        !is_update(item) && !jcode_message_types::provider_native::is_openai_timing_item(item)
    });
    for item in input {
        if item["role"] == "assistant"
            && let Some(message) = item.as_object_mut()
        {
            message.remove("phase");
        }
    }
}
