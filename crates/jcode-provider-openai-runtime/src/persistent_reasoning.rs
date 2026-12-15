//! Persistent reasoning on the stateless Responses API (not Codex OAuth).
use super::*;
use serde_json::json;

pub(super) fn supported(model: &str, effort: Option<&str>) -> bool {
    effort == Some("persistent")
        && jcode_provider_core::reasoning::supports_openai_persistent(model)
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
