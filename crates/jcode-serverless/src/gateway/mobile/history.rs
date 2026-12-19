//! Project only displayable native messages. Provider context, thinking blocks,
//! checkpoint data, and credentials never become fields of a history reply.

use super::valid_media;
use crate::gateway::turns::StoredTranscript;
use jcode_harness_api::{
    ApiEvent, HistoryMessage, HistoryTool, RenderedImage, RenderedImageAnchor, RenderedImageSource,
    transcript::user_prompt_text,
};
use jcode_message_types::ContentBlock;
use serde_json::Value;
use std::collections::HashMap;

struct Row {
    message: HistoryMessage,
    media: Vec<(String, String)>,
}

impl Row {
    fn new(role: &str, content: String, tool: Option<HistoryTool>) -> Self {
        Self {
            message: HistoryMessage {
                role: role.into(),
                content,
                tool,
                response_stats: None,
            },
            media: Vec::new(),
        }
    }
}

fn native_rows(history: Vec<Value>) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut calls = HashMap::new();
    for mut message in history {
        let user = match message["role"].as_str() {
            Some("user") => true,
            Some("assistant") => false,
            _ => continue,
        };
        if let Some(role) = message["display_role"].as_str()
            && !matches!(role, "user" | "jarvis_user" | "assistant" | "tool")
        {
            continue;
        }
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        let mut text = Vec::new();
        let mut media = Vec::new();
        let mut result = false;
        for block in blocks.drain(..) {
            // Skip unknown provider blocks individually. Never render a whole
            // native message or a tool-use block's private signature as text.
            let Ok(block) = serde_json::from_value::<ContentBlock>(block) else {
                continue;
            };
            match block {
                ContentBlock::Text { text: part, .. } if !result => text.push(part),
                ContentBlock::ToolUse {
                    id,
                    name,
                    mut input,
                    ..
                } if !user => {
                    crate::gateway::session_index::redact_replay(&mut input);
                    calls.insert(id.clone(), HistoryTool { id, name, input });
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if user => {
                    result = true;
                    if let Some(tool) = calls.remove(&tool_use_id) {
                        rows.push(Row::new("tool", content, Some(tool)));
                    }
                }
                ContentBlock::Image { media_type, data }
                | ContentBlock::Video { media_type, data }
                    if user && valid_media(&media_type, &data) =>
                {
                    if result {
                        if let Some(row) = rows.last_mut().filter(|r| r.message.tool.is_some()) {
                            row.media.push((media_type, data));
                        }
                    } else {
                        media.push((media_type, data));
                    }
                }
                _ => {}
            }
        }
        if result {
            continue;
        }
        let text = text.join("\n");
        if user {
            let Some(text) = user_prompt_text(&text) else {
                continue;
            };
            if text
                .trim()
                .starts_with("[Attached image associated with the preceding tool result:")
            {
                if let Some(row) = rows.last_mut().filter(|r| r.message.tool.is_some()) {
                    row.media.extend(media);
                }
                continue;
            }
            if text.trim().is_empty() && media.is_empty() {
                continue;
            }
            // Empty rows are discarded by the mobile reducer, including their images.
            let prompt = if text.trim().is_empty() {
                "[Attachment]"
            } else {
                text
            };
            let mut row = Row::new("user", prompt.to_owned(), None);
            row.media = media;
            rows.push(row);
        } else if !text.trim().is_empty() {
            rows.push(Row::new("assistant", text, None));
        }
    }
    rows
}

pub(super) fn event(session_id: String, saved: StoredTranscript, limit: usize) -> ApiEvent {
    let native = saved
        .context
        .map(|c| c.history)
        .filter(|h| !h.is_empty())
        .or(saved.relay_history.filter(|h| !h.is_empty()));
    let mut rows = if let Some(history) = native {
        native_rows(history)
    } else {
        // Older gateway clients stored just the prompt/reply pairs.
        let mut rows = Vec::new();
        for turn in saved.turns {
            if let Some(prompt) = user_prompt_text(&turn.prompt).filter(|s| !s.trim().is_empty()) {
                rows.push(Row::new("user", prompt.to_owned(), None));
            }
            if !turn.response.trim().is_empty() {
                rows.push(Row::new("assistant", turn.response, None));
            }
        }
        rows
    };
    // Apply the window before assigning zero-based prompt ordinals and tool
    // boundaries so a peek cannot attach a photo to a different message.
    rows.drain(..rows.len().saturating_sub(limit));
    let mut messages = Vec::with_capacity(rows.len());
    let mut images = Vec::new();
    let mut ordinal = 0;
    for Row { message, media } in rows {
        for (media_type, data) in media {
            let (source, anchor, history_message_index) = if let Some(tool) = &message.tool {
                (
                    RenderedImageSource::ToolResult {
                        tool_name: tool.name.clone(),
                    },
                    RenderedImageAnchor::ToolCall {
                        id: tool.id.clone(),
                    },
                    Some(messages.len() + 1),
                )
            } else {
                (
                    RenderedImageSource::UserInput,
                    RenderedImageAnchor::UserPrompt { ordinal },
                    None,
                )
            };
            images.push(RenderedImage {
                media_type,
                data,
                label: None,
                source,
                anchor: Some(anchor),
                history_message_index,
            });
        }
        ordinal += usize::from(message.role == "user");
        messages.push(message);
    }
    ApiEvent::History {
        session_id,
        messages,
        images,
    }
}
