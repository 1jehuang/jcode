use jcode_message_types::{
    ContentBlock, Message as ChatMessage, Role, TOOL_OUTPUT_MISSING_TEXT, ToolDefinition,
    sanitize_tool_id,
};
use jcode_provider_core::openai_schema::{
    openai_compatible_schema, schema_supports_strict, strict_normalize_schema,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

static REWRITTEN_ORPHAN_TOOL_OUTPUTS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiRequestLogLevel {
    Info,
    Warn,
}

/// OpenAI rejects `input[*].encrypted_content` strings above this size.
pub const OPENAI_ENCRYPTED_CONTENT_PROVIDER_MAX_CHARS: usize = 10_485_760;

/// Stay below the provider hard limit so JSON escaping/near-boundary changes do
/// not brick a session on the next replay.
pub const OPENAI_ENCRYPTED_CONTENT_SAFE_MAX_CHARS: usize = 9_500_000;

pub fn openai_encrypted_content_is_sendable(encrypted_content: &str) -> bool {
    encrypted_content.len() <= OPENAI_ENCRYPTED_CONTENT_SAFE_MAX_CHARS
}

pub fn openai_encrypted_content_fallback_summary(encrypted_content_len: usize) -> String {
    format!(
        "OpenAI native compaction state was discarded because its encrypted payload was {} chars, above Jcode's safe replay limit of {} chars (provider hard limit: {} chars). Earlier compacted details may be unavailable; use the recent visible messages and session search/tools if exact prior details are needed.",
        encrypted_content_len,
        OPENAI_ENCRYPTED_CONTENT_SAFE_MAX_CHARS,
        OPENAI_ENCRYPTED_CONTENT_PROVIDER_MAX_CHARS,
    )
}

pub fn is_openai_encrypted_content_too_large_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("encrypted_content")
        && (lower.contains("string_above_max_length")
            || lower.contains("string too long")
            || lower.contains("maximum length")
            || lower.contains("large_string_param")
            || lower.contains("largestringparam"))
}

pub fn build_tools(tools: &[ToolDefinition]) -> Vec<Value> {
    tools
        .iter()
        .filter(|t| !t.defer_loading)
        .map(build_tool)
        .collect()
}

/// Build the Responses API function definition for one tool.
pub fn build_tool(t: &ToolDefinition) -> Value {
    let compatible_schema = openai_compatible_schema(&t.input_schema);
    let supports_strict = schema_supports_strict(&compatible_schema);
    let parameters = if supports_strict {
        strict_normalize_schema(&compatible_schema)
    } else {
        compatible_schema
    };
    serde_json::json!({
        "type": "function",
        "name": t.name,
        // Prompt-visible. Approximate token cost for this field:
        // t.description_token_estimate().
        "description": t.description,
        "strict": supports_strict,
        "parameters": parameters,
    })
}

/// Insert Responses `additional_tools` items for `ContentBlock::ToolReference`
/// blocks.
///
/// Deferred definitions are omitted from the top-level `tools` array (which
/// is part of the cached prefix). Each referenced deferred tool is instead
/// loaded at the point in the conversation where it was referenced, right
/// after the matching `function_call_output`, so earlier input items and the
/// cached prefix are unchanged. References to tools not in `tools` (for
/// example a server that has since disconnected) are dropped.
pub fn insert_additional_tools(
    input: &mut Vec<Value>,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
) {
    let deferred: HashMap<&str, &ToolDefinition> = tools
        .iter()
        .filter(|t| t.defer_loading)
        .map(|t| (t.name.as_str(), t))
        .collect();
    if deferred.is_empty() {
        return;
    }
    let mut by_call: Vec<(String, Vec<&ToolDefinition>)> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for msg in messages {
        for block in &msg.content {
            let ContentBlock::ToolReference {
                tool_use_id,
                tool_name,
            } = block
            else {
                continue;
            };
            let Some(def) = deferred.get(tool_name.as_str()) else {
                continue;
            };
            if !seen.insert(def.name.as_str()) {
                continue;
            }
            let call_id = sanitize_tool_id(tool_use_id);
            match by_call.iter_mut().find(|(id, _)| *id == call_id) {
                Some((_, defs)) => defs.push(def),
                None => by_call.push((call_id, vec![def])),
            }
        }
    }
    for (call_id, defs) in by_call {
        let Some(pos) = input.iter().position(|item| {
            item.get("type").and_then(|v| v.as_str()) == Some("function_call_output")
                && item.get("call_id").and_then(|v| v.as_str()) == Some(call_id.as_str())
        }) else {
            continue;
        };
        input.insert(
            pos + 1,
            serde_json::json!({
                "type": "additional_tools",
                "role": "developer",
                "tools": defs.into_iter().map(build_tool).collect::<Vec<_>>(),
            }),
        );
    }
}

fn orphan_tool_output_to_user_message(item: &Value, missing_output: &str) -> Option<Value> {
    let output_value = item.get("output")?;
    let output = if let Some(text) = output_value.as_str() {
        text.trim().to_string()
    } else {
        output_value.to_string()
    };
    if output.is_empty() || output == missing_output {
        return None;
    }

    let call_id = item
        .get("call_id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown_call");

    Some(serde_json::json!({
        "type": "message",
        "role": "user",
        "content": [{
            "type": "input_text",
            "text": format!("[Recovered orphaned tool output: {}]\n{}", call_id, output)
        }]
    }))
}

pub fn build_responses_input(messages: &[ChatMessage]) -> Vec<Value> {
    build_responses_input_with_logger(messages, |_, _| {})
}

/// Replace stored hosted-search `web_search_call` items with their labelled
/// text summary. Used when the request does not declare the hosted
/// `web_search` tool (native search off, Codex model, custom gateway, Copilot,
/// compaction), so the request never carries hosted-tool history it does not
/// declare.
pub fn downgrade_web_search_calls(input: &mut [Value]) {
    use jcode_message_types::provider_native::{
        PROVIDER_NATIVE_OPENAI, provider_native_text_fallback,
    };
    for item in input.iter_mut() {
        if item.get("type").and_then(Value::as_str) != Some("web_search_call") {
            continue;
        }
        let text = provider_native_text_fallback(PROVIDER_NATIVE_OPENAI, item, None)
            .unwrap_or_else(|| "[web_search] (earlier provider-side search)".to_string());
        *item = serde_json::json!({
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": text }]
        });
    }
}

pub fn build_responses_input_with_logger(
    messages: &[ChatMessage],
    logger: impl FnMut(OpenAiRequestLogLevel, &str),
) -> Vec<Value> {
    build_responses_input_for_route(messages, false, logger)
}

/// Keep captured timing only on a native Persistent route. Never pass arbitrary
/// native items (in particular configuration changes) through from history.
pub fn build_responses_input_for_route(
    messages: &[ChatMessage],
    persistent: bool,
    logger: impl FnMut(OpenAiRequestLogLevel, &str),
) -> Vec<Value> {
    build_responses_input_with_media(messages, persistent, false, logger)
}

/// Keep cache keys stable across replay but distinct when a clip is replaced.
/// No path, MIME or file content belongs in a client video reference.
pub fn video_id(data: &str) -> String {
    format!(
        "clip_{:016x}",
        jcode_provider_core::fingerprint::stable_hash_str(data)
    )
}

pub fn build_responses_input_with_media(
    messages: &[ChatMessage],
    persistent: bool,
    video: bool,
    mut logger: impl FnMut(OpenAiRequestLogLevel, &str),
) -> Vec<Value> {
    let missing_output = format!("[Error] {}", TOOL_OUTPUT_MISSING_TEXT);

    let mut tool_result_last_pos: HashMap<String, usize> = HashMap::new();
    for (idx, msg) in messages.iter().enumerate() {
        if let Role::User = msg.role {
            for block in &msg.content {
                if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                    tool_result_last_pos.insert(tool_use_id.clone(), idx);
                }
            }
        }
    }

    let mut items = Vec::new();
    let mut open_calls: HashSet<String> = HashSet::new();
    let mut pending_outputs: HashMap<String, String> = HashMap::new();
    let mut used_outputs: HashSet<String> = HashSet::new();
    let mut skipped_results = 0usize;
    let mut delayed_results = 0usize;
    let mut injected_missing = 0usize;

    for (idx, msg) in messages.iter().enumerate() {
        match msg.role {
            Role::User => {
                let mut content_parts: Vec<serde_json::Value> = Vec::new();
                for block in &msg.content {
                    match block {
                        ContentBlock::Video { data, .. } => {
                            content_parts.push(if video {
                                serde_json::json!({
                                    "type": "input_video_reference", "execution": "client",
                                    "video_id": video_id(data)
                                })
                            } else {
                                serde_json::json!({"type": "input_text", "text": "[Video attachment omitted]"})
                            });
                        }
                        ContentBlock::Image { media_type, data } => {
                            content_parts.push(serde_json::json!({
                                "type": "input_image",
                                "image_url": format!("data:{};base64,{}", media_type, data)
                            }));
                        }
                        ContentBlock::Text { text, .. } => {
                            content_parts.push(serde_json::json!({
                                "type": "input_text",
                                "text": text
                            }));
                        }
                        ContentBlock::OpenAICompaction { encrypted_content } => {
                            if !content_parts.is_empty() {
                                items.push(serde_json::json!({
                                    "type": "message",
                                    "role": "user",
                                    "content": std::mem::take(&mut content_parts)
                                }));
                            }
                            if openai_encrypted_content_is_sendable(encrypted_content) {
                                items.push(serde_json::json!({
                                    "type": "compaction",
                                    "encrypted_content": encrypted_content,
                                }));
                            } else {
                                logger(
                                    OpenAiRequestLogLevel::Warn,
                                    &format!(
                                        "[openai] Dropping oversized native compaction payload before request build ({} chars > safe limit {} chars)",
                                        encrypted_content.len(),
                                        OPENAI_ENCRYPTED_CONTENT_SAFE_MAX_CHARS,
                                    ),
                                );
                                items.push(serde_json::json!({
                                    "type": "message",
                                    "role": "user",
                                    "content": [{
                                        "type": "input_text",
                                        "text": openai_encrypted_content_fallback_summary(encrypted_content.len()),
                                    }]
                                }));
                            }
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            if !content_parts.is_empty() {
                                items.push(serde_json::json!({
                                    "type": "message",
                                    "role": "user",
                                    "content": std::mem::take(&mut content_parts)
                                }));
                            }
                            if used_outputs.contains(tool_use_id.as_str()) {
                                skipped_results += 1;
                                continue;
                            }
                            let output = if is_error == &Some(true) {
                                format!("[Error] {}", content)
                            } else {
                                content.clone()
                            };
                            if open_calls.contains(tool_use_id.as_str()) {
                                items.push(serde_json::json!({
                                    "type": "function_call_output",
                                    "call_id": sanitize_tool_id(tool_use_id),
                                    "output": output
                                }));
                                open_calls.remove(tool_use_id.as_str());
                                used_outputs.insert(tool_use_id.clone());
                            } else if pending_outputs.contains_key(tool_use_id.as_str()) {
                                skipped_results += 1;
                            } else {
                                pending_outputs.insert(tool_use_id.clone(), output);
                                delayed_results += 1;
                            }
                        }
                        _ => {}
                    }
                }
                if !content_parts.is_empty() {
                    items.push(serde_json::json!({
                        "type": "message",
                        "role": "user",
                        "content": content_parts
                    }));
                }
            }
            Role::Assistant => {
                let start = items.len();
                for block in &msg.content {
                    match block {
                        ContentBlock::ProviderNative { provider, item } => {
                            use jcode_message_types::provider_native;
                            let openai = provider == provider_native::PROVIDER_NATIVE_OPENAI;
                            if openai
                                && (item["type"] == "web_search_call"
                                    || (persistent && provider_native::is_openai_timing_item(item)))
                            {
                                items.push(item.clone());
                            } else if openai
                                && persistent
                                && item["type"] == provider_native::OPENAI_MESSAGE_PHASE
                            {
                                // The marker follows the text at output_item.done. Do
                                // not let an empty message change an earlier answer.
                                if let Some(last) = items[start..].last_mut()
                                    && last["role"] == "assistant"
                                    && last.get("phase").is_none()
                                    && matches!(
                                        item["phase"].as_str(),
                                        Some("commentary" | "final_answer")
                                    )
                                {
                                    last["phase"] = item["phase"].clone();
                                }
                            } else if let Some(text) =
                                provider_native::provider_native_text_fallback(provider, item, None)
                            {
                                items.push(serde_json::json!({
                                    "type": "message",
                                    "role": "assistant",
                                    "content": [{ "type": "output_text", "text": text }]
                                }));
                            }
                        }
                        ContentBlock::Text { text, .. } => {
                            items.push(serde_json::json!({
                                "type": "message",
                                "role": "assistant",
                                "content": [{ "type": "output_text", "text": text }]
                            }));
                        }
                        ContentBlock::OpenAIReasoning {
                            id,
                            summary,
                            encrypted_content,
                            ..
                        } => {
                            let mut item = serde_json::json!({
                                "type": "reasoning",
                                "id": id,
                                "summary": summary
                                    .iter()
                                    .map(|text| serde_json::json!({
                                        "type": "summary_text",
                                        "text": text,
                                    }))
                                    .collect::<Vec<_>>(),
                            });
                            if let Some(encrypted_content) = encrypted_content {
                                item["encrypted_content"] = serde_json::json!(encrypted_content);
                            }
                            items.push(item);
                        }
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } => {
                            let arguments = if input.is_object() {
                                serde_json::to_string(&input).unwrap_or_default()
                            } else {
                                "{}".to_string()
                            };
                            items.push(serde_json::json!({
                                "type": "function_call",
                                "name": name,
                                "arguments": arguments,
                                "call_id": sanitize_tool_id(id)
                            }));

                            if let Some(output) = pending_outputs.remove(id.as_str()) {
                                items.push(serde_json::json!({
                                    "type": "function_call_output",
                                    "call_id": sanitize_tool_id(id),
                                    "output": output
                                }));
                                used_outputs.insert(id.clone());
                            } else {
                                let has_future_output = tool_result_last_pos
                                    .get(id)
                                    .map(|pos| *pos > idx)
                                    .unwrap_or(false);
                                if has_future_output {
                                    open_calls.insert(id.clone());
                                } else {
                                    injected_missing += 1;
                                    items.push(serde_json::json!({
                                        "type": "function_call_output",
                                        "call_id": sanitize_tool_id(id),
                                        "output": missing_output
                                    }));
                                    used_outputs.insert(id.clone());
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    for call_id in open_calls {
        if used_outputs.contains(&call_id) {
            continue;
        }
        if let Some(output) = pending_outputs.remove(&call_id) {
            items.push(serde_json::json!({
                "type": "function_call_output",
                "call_id": sanitize_tool_id(&call_id),
                "output": output
            }));
        } else {
            injected_missing += 1;
            items.push(serde_json::json!({
                "type": "function_call_output",
                "call_id": sanitize_tool_id(&call_id),
                "output": missing_output
            }));
        }
    }

    if delayed_results > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Delayed {} tool output(s) to preserve call ordering",
                delayed_results
            ),
        );
    }

    let mut rewritten_pending_orphans = 0usize;
    if !pending_outputs.is_empty() {
        let mut pending_entries: Vec<(String, String)> =
            std::mem::take(&mut pending_outputs).into_iter().collect();
        pending_entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (call_id, output) in pending_entries {
            let orphan_item = serde_json::json!({
                "type": "function_call_output",
                "call_id": sanitize_tool_id(&call_id),
                "output": output,
            });
            if let Some(message_item) =
                orphan_tool_output_to_user_message(&orphan_item, &missing_output)
            {
                items.push(message_item);
                rewritten_pending_orphans += 1;
            } else {
                skipped_results += 1;
            }
        }
    }

    if injected_missing > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Injected {} synthetic tool output(s) to prevent API error",
                injected_missing
            ),
        );
    }
    if rewritten_pending_orphans > 0 {
        let total = REWRITTEN_ORPHAN_TOOL_OUTPUTS
            .fetch_add(rewritten_pending_orphans as u64, Ordering::Relaxed)
            + rewritten_pending_orphans as u64;
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Rewrote {} pending orphaned tool output(s) as user messages (total={})",
                rewritten_pending_orphans, total
            ),
        );
    }
    if skipped_results > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Filtered {} orphaned tool result(s) to prevent API error",
                skipped_results
            ),
        );
    }

    let mut output_ids: HashSet<String> = HashSet::new();
    for item in &items {
        if item.get("type").and_then(|v| v.as_str()) == Some("function_call_output")
            && let Some(call_id) = item.get("call_id").and_then(|v| v.as_str())
        {
            output_ids.insert(call_id.to_string());
        }
    }

    let mut normalized: Vec<Value> = Vec::with_capacity(items.len());
    let mut extra_injected = 0;
    for item in items {
        let is_call = matches!(
            item.get("type").and_then(|v| v.as_str()),
            Some("function_call") | Some("custom_tool_call")
        );
        let call_id = item
            .get("call_id")
            .and_then(|v| v.as_str())
            .map(|v| v.to_string());

        normalized.push(item);

        if is_call
            && let Some(call_id) = call_id
            && !output_ids.contains(&call_id)
        {
            extra_injected += 1;
            output_ids.insert(call_id.clone());
            normalized.push(serde_json::json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": missing_output
            }));
        }
    }

    if extra_injected > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Safety-injected {} missing tool output(s) at request build",
                extra_injected
            ),
        );
    }

    reorder_outputs(normalized, &missing_output, logger)
}

fn reorder_outputs<F: FnMut(OpenAiRequestLogLevel, &str)>(
    normalized: Vec<Value>,
    missing_output: &str,
    mut logger: F,
) -> Vec<Value> {
    let mut output_map: HashMap<String, usize> = HashMap::new();
    for (index, item) in normalized.iter().enumerate() {
        if item.get("type").and_then(|v| v.as_str()) == Some("function_call_output")
            && let Some(call_id) = item.get("call_id").and_then(|v| v.as_str())
        {
            let is_missing = item
                .get("output")
                .and_then(|v| v.as_str())
                .map(|v| v == missing_output)
                .unwrap_or(false);
            match output_map.get(call_id) {
                Some(existing) => {
                    let existing_missing = normalized[*existing]
                        .get("output")
                        .and_then(|v| v.as_str())
                        .map(|v| v == missing_output)
                        .unwrap_or(false);
                    if existing_missing && !is_missing {
                        output_map.insert(call_id.to_string(), index);
                    }
                }
                None => {
                    output_map.insert(call_id.to_string(), index);
                }
            }
        }
    }

    let mut ordered: Vec<Result<usize, Value>> = Vec::with_capacity(normalized.len());
    let mut used_outputs: HashSet<String> = HashSet::new();
    let mut relocated_outputs: HashSet<String> = HashSet::new();
    let mut injected_ordered = 0usize;
    let mut dropped_duplicate_outputs = 0usize;
    let mut rewritten_orphans = 0usize;
    let mut skipped_empty_orphans = 0usize;

    for (index, item) in normalized.iter().enumerate() {
        let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let is_call = matches!(kind, "function_call" | "custom_tool_call");
        if is_call {
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .map(|v| v.to_string());
            ordered.push(Ok(index));
            if let Some(call_id) = call_id {
                if let Some(output_item) = output_map.get(&call_id) {
                    ordered.push(Ok(*output_item));
                    if used_outputs.insert(call_id.clone()) {
                        relocated_outputs.insert(call_id);
                    }
                } else {
                    injected_ordered += 1;
                    ordered.push(Err(serde_json::json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": missing_output
                    })));
                    used_outputs.insert(call_id);
                }
            }
            continue;
        }

        if kind == "function_call_output" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str())
                && used_outputs.contains(call_id)
            {
                // The first original was already emitted next to its call.
                // Only additional originals are actual duplicate outputs.
                if !relocated_outputs.remove(call_id) {
                    dropped_duplicate_outputs += 1;
                }
                continue;
            }
            if let Some(message_item) = orphan_tool_output_to_user_message(item, missing_output) {
                ordered.push(Err(message_item));
                rewritten_orphans += 1;
            } else {
                skipped_empty_orphans += 1;
            }
            continue;
        }

        ordered.push(Ok(index));
    }

    if injected_ordered > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Inserted {} tool output(s) to enforce call ordering",
                injected_ordered
            ),
        );
    }
    if dropped_duplicate_outputs > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Dropped {} duplicate tool output(s) during re-ordering",
                dropped_duplicate_outputs
            ),
        );
    }
    if rewritten_orphans > 0 {
        let total = REWRITTEN_ORPHAN_TOOL_OUTPUTS
            .fetch_add(rewritten_orphans as u64, Ordering::Relaxed)
            + rewritten_orphans as u64;
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Rewrote {} orphaned tool output(s) as user messages (total={})",
                rewritten_orphans, total
            ),
        );
    }
    if skipped_empty_orphans > 0 {
        logger(
            OpenAiRequestLogLevel::Info,
            &format!(
                "[openai] Skipped {} empty orphaned tool output(s) during re-ordering",
                skipped_empty_orphans
            ),
        );
    }

    // Count actual wire emissions first. Only repeated calls sharing a selected
    // output require a clone. The final emission moves its entire Value subtree.
    let mut remaining = vec![0usize; normalized.len()];
    for index in ordered.iter().flatten() {
        remaining[*index] += 1;
    }
    let mut normalized = normalized;
    ordered
        .into_iter()
        .map(|entry| match entry {
            Err(item) => item,
            Ok(index) => {
                remaining[index] -= 1;
                if remaining[index] == 0 {
                    normalized[index].take()
                } else {
                    normalized[index].clone()
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_message_types::ToolDefinition;
    use serde_json::json;

    fn tool_call(id: &str) -> ChatMessage {
        ChatMessage {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "read".into(),
                input: json!({}),
                thought_signature: None,
            }]
            .into(),
            timestamp: None,
            tool_duration_ms: None,
        }
    }

    #[test]
    fn relocated_outputs_are_not_logged_as_duplicates() {
        for messages in [
            vec![tool_call("a"), ChatMessage::tool_result("a", "real", false)],
            vec![tool_call("a")],
            vec![ChatMessage::tool_result("a", "real", false), tool_call("a")],
            vec![
                tool_call("a"),
                tool_call("b"),
                ChatMessage::tool_result("b", "second", false),
                ChatMessage::tool_result("a", "first", false),
            ],
        ] {
            let mut logs = Vec::new();
            let items = build_responses_input_with_logger(&messages, |_, message| {
                logs.push(message.to_string());
            });
            assert!(
                !logs.iter().any(|log| log.contains("duplicate tool output")),
                "{logs:?}"
            );
            let calls = messages
                .iter()
                .filter(|msg| msg.role == Role::Assistant)
                .count();
            assert_eq!(items.len(), calls * 2);
            for pair in items.as_chunks::<2>().0 {
                assert_eq!(pair[0]["type"], "function_call");
                assert_eq!(pair[1]["type"], "function_call_output");
                assert_eq!(pair[0]["call_id"], pair[1]["call_id"]);
            }
        }
    }

    #[test]
    fn actual_duplicate_outputs_still_log_and_preserve_selected_output() {
        // Distinct persisted IDs can collide after OpenAI ID sanitization.
        let messages = vec![
            tool_call("a.b"),
            ChatMessage::tool_result("a.b", "first", false),
            tool_call("a_b"),
            ChatMessage::tool_result("a_b", "second", false),
        ];
        let mut logs = Vec::new();
        let items = build_responses_input_with_logger(&messages, |_, message| {
            logs.push(message.to_string());
        });
        assert!(
            logs.iter()
                .any(|log| log == "[openai] Dropped 1 duplicate tool output(s) during re-ordering"),
            "{logs:?}"
        );
        assert_eq!(
            items,
            vec![
                json!({"type":"function_call", "name":"read", "arguments":"{}", "call_id":"a_b"}),
                json!({"type":"function_call_output", "call_id":"a_b", "output":"first"}),
                json!({"type":"function_call", "name":"read", "arguments":"{}", "call_id":"a_b"}),
                json!({"type":"function_call_output", "call_id":"a_b", "output":"first"}),
            ]
        );
    }

    #[test]
    fn build_tools_flattens_allof_schema_for_openai() {
        let defs = vec![ToolDefinition {
            name: "read".to_string(),
            description: "Read params".to_string(),
            input_schema: json!({
                "allOf": [
                    {
                        "type": "object",
                        "properties": {
                            "file_path": { "type": "string" }
                        },
                        "required": ["file_path"]
                    },
                    {
                        "type": "object",
                        "properties": {
                            "start_line": { "type": "integer" }
                        }
                    }
                ]
            }),
            defer_loading: false,
        }];

        let api_tools = build_tools(&defs);
        let parameters = &api_tools[0]["parameters"];

        assert!(parameters.get("allOf").is_none());
        assert_eq!(parameters["type"], json!("object"));
        assert_eq!(
            parameters["properties"]["file_path"]["type"],
            json!("string")
        );
        assert_eq!(
            parameters["properties"]["start_line"]["type"],
            json!(["integer", "null"])
        );
    }

    #[test]
    fn build_responses_input_logs_oversized_native_compaction() {
        let oversized = "x".repeat(OPENAI_ENCRYPTED_CONTENT_SAFE_MAX_CHARS + 1);
        let messages = vec![ChatMessage {
            role: Role::User,
            content: vec![ContentBlock::OpenAICompaction {
                encrypted_content: oversized,
            }]
            .into(),
            timestamp: None,
            tool_duration_ms: None,
        }];
        let mut logs = Vec::new();

        let items = build_responses_input_with_logger(&messages, |level, message| {
            logs.push((level, message.to_string()));
        });

        assert!(items.iter().any(|item| {
            item.get("type").and_then(|v| v.as_str()) == Some("message")
                && item.get("role").and_then(|v| v.as_str()) == Some("user")
        }));
        assert!(logs.iter().any(|(level, message)| {
            *level == OpenAiRequestLogLevel::Warn
                && message.contains("Dropping oversized native compaction payload")
        }));
    }

    #[test]
    fn build_responses_input_replays_openai_reasoning_without_output_only_status() {
        let messages = vec![ChatMessage {
            role: Role::Assistant,
            content: vec![ContentBlock::OpenAIReasoning {
                id: "rs_123".to_string(),
                summary: vec!["Checked constraints.".to_string()],
                encrypted_content: Some("enc_reasoning".to_string()),
                status: Some("completed".to_string()),
            }]
            .into(),
            timestamp: None,
            tool_duration_ms: None,
        }];

        let items = build_responses_input(&messages);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["type"], json!("reasoning"));
        assert_eq!(items[0]["id"], json!("rs_123"));
        assert_eq!(items[0]["encrypted_content"], json!("enc_reasoning"));
        assert!(items[0].get("status").is_none());
        assert_eq!(
            items[0]["summary"],
            json!([{ "type": "summary_text", "text": "Checked constraints." }])
        );
    }

    #[test]
    fn build_responses_input_replays_web_search_calls_and_downgrades_foreign_items() {
        let web_search_call = json!({
            "type": "web_search_call", "id": "ws_1", "status": "completed",
            "action": {"type": "search", "query": "jcode"}
        });
        let messages = vec![ChatMessage {
            role: Role::Assistant,
            content: vec![
                ContentBlock::ProviderNative {
                    provider: "openai".to_string(),
                    item: web_search_call.clone(),
                },
                ContentBlock::ProviderNative {
                    provider: "anthropic".to_string(),
                    item: json!({"type": "web_search_tool_result", "tool_use_id": "s", "content": [
                        {"type": "web_search_result", "url": "https://a.example", "title": "A", "encrypted_content": "ENC"}
                    ]}),
                },
            ].into(),
            timestamp: None,
            tool_duration_ms: None,
        }];

        let items = build_responses_input(&messages);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0], web_search_call);
        assert_eq!(items[1]["type"], json!("message"));
        let text = items[1]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("https://a.example"), "{text}");
        assert!(!text.contains("ENC"));
    }

    /// Integration-level regression test for issue #687: the payload actually
    /// sent to OpenAI must not carry `uniqueItems`.
    ///
    /// The schema-level tests in `jcode-provider-core` cover normalization, but
    /// the bug was that this whole request got rejected, so the guarantee is
    /// worth asserting on the real tool payload, including after the strict
    /// pass runs on top.
    #[test]
    fn build_tools_strips_unique_items_from_the_request_payload() {
        // The reporter's MCP schema (@tubealfred/mcp youtube_*_batch).
        let defs = vec![ToolDefinition {
            name: "mcp__tubealfred__youtube_channels_batch".to_string(),
            description: "Batch fetch channels".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 50,
                        "uniqueItems": true
                    },
                    "fields": { "type": ["string", "null"] }
                },
                "required": ["ids"]
            }),
            defer_loading: false,
        }];

        let api_tools = build_tools(&defs);
        let payload = serde_json::to_string(&api_tools).expect("serialize tools");
        assert!(
            !payload.contains("uniqueItems"),
            "the serialized request must not contain a keyword OpenAI rejects: {payload}"
        );

        // The tool is still usable: the parameter and its supported
        // constraints survive, so stripping did not gut the schema.
        let parameters = &api_tools[0]["parameters"];
        assert_eq!(parameters["properties"]["ids"]["type"], json!("array"));
        assert_eq!(
            parameters["properties"]["ids"]["items"]["type"],
            json!("string")
        );
        assert_eq!(parameters["properties"]["ids"]["minItems"], json!(1));
        assert_eq!(parameters["properties"]["ids"]["maxItems"], json!(50));
        assert!(
            parameters["required"]
                .as_array()
                .expect("required array")
                .contains(&json!("ids")),
            "ids must stay required"
        );
    }

    fn deferred_def(name: &str) -> ToolDefinition {
        ToolDefinition::new(name, "d", json!({"type":"object","properties":{}})).deferred()
    }

    fn msg(role: Role, content: Vec<ContentBlock>) -> ChatMessage {
        ChatMessage {
            role,
            content: content.into(),
            timestamp: None,
            tool_duration_ms: None,
        }
    }

    #[test]
    fn build_tools_omits_deferred_definitions() {
        let defs = vec![
            ToolDefinition::new("bash", "b", json!({"type":"object","properties":{}})),
            deferred_def("mcp__weather__forecast"),
        ];
        let tools = build_tools(&defs);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], json!("bash"));
    }

    #[test]
    fn tool_reference_inserts_additional_tools_after_its_output() {
        let messages = vec![
            msg(
                Role::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "mcp_search".into(),
                    input: json!({"query": "weather"}),
                    thought_signature: None,
                }],
            ),
            msg(
                Role::User,
                vec![
                    ContentBlock::ToolResult {
                        tool_use_id: "call_1".into(),
                        content: "found".into(),
                        is_error: None,
                    },
                    ContentBlock::ToolReference {
                        tool_use_id: "call_1".into(),
                        tool_name: "mcp__weather__forecast".into(),
                    },
                    ContentBlock::ToolReference {
                        tool_use_id: "call_1".into(),
                        tool_name: "mcp__gone__tool".into(),
                    },
                ],
            ),
            msg(
                Role::User,
                vec![ContentBlock::Text {
                    text: "go".into(),
                    cache_control: None,
                }],
            ),
        ];
        let tools = vec![deferred_def("mcp__weather__forecast")];
        let mut input = build_responses_input(&messages);
        let before = input.clone();
        insert_additional_tools(&mut input, &messages, &tools);

        assert_eq!(input.len(), before.len() + 1);
        let pos = input
            .iter()
            .position(|item| item["type"] == json!("additional_tools"))
            .expect("additional_tools item");
        assert_eq!(input[pos - 1]["type"], json!("function_call_output"));
        assert_eq!(input[pos]["role"], json!("developer"));
        let loaded: Vec<&str> = input[pos]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(loaded, vec!["mcp__weather__forecast"]);
        // Everything before the insertion point is unchanged (cache prefix).
        assert_eq!(&input[..pos], &before[..pos]);
    }

    #[test]
    fn tool_reference_without_deferred_definition_is_ignored() {
        let messages = vec![msg(
            Role::User,
            vec![ContentBlock::ToolReference {
                tool_use_id: "call_1".into(),
                tool_name: "mcp__weather__forecast".into(),
            }],
        )];
        let mut input = build_responses_input(&messages);
        let before = input.clone();
        insert_additional_tools(&mut input, &messages, &[]);
        assert_eq!(input, before);
    }
}

#[cfg(test)]
#[path = "request_normalization_tests.rs"]
mod normalization_tests;
