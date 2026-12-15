//! Persistent reasoning on the stateless Responses API (not Codex OAuth).
use super::*;
use serde_json::json;

pub(super) fn supported(model: &str, effort: Option<&str>) -> bool {
    effort == Some("persistent")
        && jcode_provider_core::reasoning::supports_openai_persistent(model)
}

/// Only a conversation that *started* with Persistent can put the hosted
/// clock and deadline in the request envelope. For an existing history they
/// must move together into one configuration_update after the new input.
/// With store=false, reconstruct that update immediately before its recorded
/// deadline on subsequent requests, never after each new tool result.
pub(super) fn configure(request: &mut Value) {
    let reasoning = json!({"experimental":{"persistent":{"deadline":"24h"}}});
    let clock = json!({"type":"clock"});
    let tools = request["tools"].as_array_mut().expect("Responses tools");
    tools.retain(|tool| tool["type"] != "function" || tool["name"] != "clock");
    let input = request["input"].as_array_mut().expect("Responses input");
    let boundary = input
        .iter()
        .position(|item| item["type"] == "reasoning_deadline")
        .unwrap_or(input.len());
    let prior_output = input[..boundary].iter().any(|item| {
        item["role"] == "assistant"
            || matches!(
                item["type"].as_str(),
                Some(
                    "reasoning"
                        | "function_call"
                        | "function_call_output"
                        | "custom_tool_call"
                        | "web_search_call"
                        | "compaction"
                )
            )
    });
    if prior_output {
        input.insert(
            boundary,
            json!({
                "type":"configuration_update", "reasoning":reasoning,
                "tools":{"add":[{"definition":clock}]}
            }),
        );
    } else {
        request["tools"]
            .as_array_mut()
            .expect("Responses tools")
            .push(clock);
        request["reasoning"] = reasoning;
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
    fallback["reasoning"] = openai_stream_runtime::reasoning_payload("max");
    fallback
}
