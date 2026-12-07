use jcode_message_types::{ContentBlock, Message, Role, TOOL_OUTPUT_MISSING_TEXT};
use std::collections::HashSet;

/// Converse requires every assistant tool request to be answered in the next
/// user turn. Internal history may split parallel results across user messages,
/// or contain interrupted calls and late results after a provider switch.
/// Repair only the outgoing copy, never the persisted transcript.
pub(super) fn normalize(messages: &[Message]) -> Vec<Message> {
    let mut turns: Vec<Message> = Vec::new();
    for message in messages {
        let mut message = message.clone();
        // These are the only block kinds the Bedrock adapter sends. Drop empty
        // turns before merging so hidden reasoning cannot separate results.
        message.content.retain(|block| match block {
            ContentBlock::Text { text, .. } => !text.trim().is_empty(),
            ContentBlock::Image { .. }
            | ContentBlock::ToolUse { .. }
            | ContentBlock::ToolResult { .. } => true,
            _ => false,
        });
        if message.content.is_empty() {
            continue;
        }
        if let Some(previous) = turns.last_mut()
            && previous.role == message.role
        {
            previous.content.extend(message.content);
        } else {
            turns.push(message);
        }
    }

    let mut output = Vec::with_capacity(turns.len() + 1);
    let mut pending: Vec<String> = Vec::new();
    for mut turn in turns {
        if turn.role == Role::Assistant {
            let mut seen = HashSet::new();
            turn.content.retain(|block| match block {
                ContentBlock::ToolUse { id, .. } => seen.insert(id.clone()),
                _ => true,
            });
            pending = turn
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect();
        } else {
            let expected: HashSet<_> = pending.iter().cloned().collect();
            let mut answered = HashSet::new();
            let mut results = Vec::new();
            let mut other = Vec::new();
            for block in turn.content {
                match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        mut content,
                        is_error,
                    } if expected.contains(&tool_use_id) => {
                        // Retries can persist the same result twice.
                        if answered.insert(tool_use_id.clone()) {
                            if content.trim().is_empty() {
                                content = "Tool completed without output.".to_string();
                            }
                            results.push(ContentBlock::ToolResult {
                                tool_use_id,
                                content,
                                is_error,
                            });
                        }
                    }
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => other.push(ContentBlock::Text {
                        text: format!("Recovered tool output ({tool_use_id}):\n{content}"),
                        cache_control: None,
                    }),
                    block => other.push(block),
                }
            }
            for id in pending.drain(..) {
                if !answered.contains(&id) {
                    results.push(missing_result(id));
                }
            }
            // Results must precede ordinary text in the answering turn.
            results.extend(other);
            turn.content = results.into();
        }
        output.push(turn);
    }
    if !pending.is_empty() {
        output.push(Message {
            role: Role::User,
            content: pending.into_iter().map(missing_result).collect(),
            timestamp: None,
            tool_duration_ms: None,
        });
    }
    output
}

fn missing_result(tool_use_id: String) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id,
        content: TOOL_OUTPUT_MISSING_TEXT.to_string(),
        is_error: Some(true),
    }
}
