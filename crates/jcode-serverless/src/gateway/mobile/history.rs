//! Project only displayable native messages. Provider context, thinking blocks,
//! checkpoint data, and credentials never become fields of a history reply.

use super::valid_media;
use crate::gateway::turns::{StoredTranscript, StoredTurn};
use jcode_harness_api::{
    ApiEvent, HistoryMessage, HistoryTool, RenderedImage, RenderedImageAnchor, RenderedImageSource,
    transcript::user_prompt_text,
};
use jcode_message_types::ContentBlock;
use serde_json::Value;
use std::collections::HashMap;

// The transport caps the entire JSON envelope at 32 MiB.
const HISTORY_BYTES: usize = 30 * 1024 * 1024;
const SUMMARY_PREFIX: &str = "## Previous Conversation Summary\n\n";

pub(super) fn visible_prompt(text: &str) -> Option<&str> {
    user_prompt_text(text).filter(|text| !text.starts_with(SUMMARY_PREFIX))
}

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

fn native_rows(history: Vec<Value>, tool_metrics: bool) -> (Vec<Row>, bool) {
    let mut rows = Vec::new();
    let mut calls = HashMap::new();
    let mut compacted = false;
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
        // Skip unknown provider blocks individually. Never render a whole
        // native message or a tool-use block's private signature as text.
        let mut known = Vec::new();
        for block in blocks.drain(..) {
            if let Ok(block) = serde_json::from_value::<ContentBlock>(block) {
                known.push(block);
            }
        }
        let text = jcode_message_types::provider_native::visible_text_parts(&known).join("\n");
        let mut media = Vec::new();
        let mut result = None;
        for block in known {
            match block {
                ContentBlock::OpenAICompaction { .. } => compacted = true,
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
                    is_error,
                } if user => {
                    result = Some(rows.len());
                    if let Some(tool) = calls.remove(&tool_use_id) {
                        // Legacy clients only understand "tool". Keep it distinct
                        // from an active preview, which never carries a result.
                        let role = if tool_metrics && is_error == Some(true) {
                            "tool_error"
                        } else {
                            "tool"
                        };
                        rows.push(Row::new(role, content, Some(tool)));
                    }
                }
                ContentBlock::Image { media_type, data }
                | ContentBlock::Video { media_type, data }
                    if user =>
                {
                    if let Some(index) = result {
                        if let Some(row) = rows.get_mut(index) {
                            row.media.push((media_type, data));
                        }
                    } else {
                        media.push((media_type, data));
                    }
                }
                _ => {}
            }
        }
        if result.is_some() {
            continue;
        }
        if user {
            compacted |= text.starts_with(SUMMARY_PREFIX);
            let Some(text) = visible_prompt(&text) else {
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
    (rows, compacted)
}

/// Align from the newest turn, not the first occurrence of a repeated prompt.
/// Only the oldest retained turn can be missing its input. Its final answer
/// must still match, even when the cut leaves tools and progress text first.
fn compacted_prefix(mut turns: &[StoredTurn], mut tail: &[Row]) -> Option<(usize, Option<String>)> {
    let end = tail.len();
    while let Some(last) = tail.last() {
        let (turn, earlier) = turns.split_last()?;
        let reply_matches =
            last.message.role == "assistant" && last.message.content == turn.response;
        let Some(start) = tail.iter().rposition(|row| row.message.role == "user") else {
            return reply_matches.then(|| {
                (
                    earlier.len(),
                    visible_prompt(&turn.prompt).map(str::to_owned),
                )
            });
        };
        // A continuity read can append the active input before live rows.
        let pending = turn.response.is_empty() && start + 1 == end;
        if !(reply_matches || pending)
            || visible_prompt(&turn.prompt) != Some(tail[start].message.content.as_str())
        {
            return None;
        }
        tail = &tail[..start];
        turns = earlier;
    }
    Some((turns.len(), None))
}

fn display_rows(saved: StoredTranscript, tool_metrics: bool) -> Vec<Row> {
    let native = saved
        .context
        .map(|c| c.history)
        .filter(|h| !h.is_empty())
        .or(saved.relay_history.filter(|h| !h.is_empty()));
    let legacy = native.is_none();
    let (tail, compacted) = native.map_or_else(
        || (Vec::new(), false),
        |history| native_rows(history, tool_metrics),
    );
    if !legacy && !compacted {
        return tail;
    }
    let Some((prefix, missing_prompt)) = compacted_prefix(&saved.turns, &tail) else {
        return tail;
    };
    if prefix == 0 && missing_prompt.is_none() {
        return tail;
    }
    let mut rows = Vec::new();
    for turn in saved.turns.into_iter().take(prefix) {
        if let Some(prompt) = visible_prompt(&turn.prompt).filter(|s| !s.trim().is_empty()) {
            rows.push(Row::new("user", prompt.to_owned(), None));
        }
        if !turn.response.trim().is_empty() {
            rows.push(Row::new("assistant", turn.response, None));
        }
    }
    if let Some(prompt) = missing_prompt.filter(|s| !s.trim().is_empty()) {
        rows.push(Row::new("user", prompt, None));
    }
    rows.extend(tail);
    rows
}

fn window(rows: &mut Vec<Row>, limit: usize, mut budget: usize) {
    // Bill the actual escaped JSON for text and tool arguments. Only decode
    // media inside the visible window, preferring the most recent prompts.
    let mut first = rows.len();
    let mut remaining_images = 128;
    for row in rows.iter_mut().rev().take(limit) {
        let Ok(message) = serde_json::to_vec(&row.message) else {
            break;
        };
        if message.len() >= budget {
            break;
        }
        budget -= message.len() + 1;
        first -= 1;
        // Base64 is JSON-safe. Allow for the image fields and worst-case
        // escaping of a repeated tool name and call ID on each image.
        let overhead = 512
            + row
                .message
                .tool
                .as_ref()
                .map_or(0, |t| 6 * (t.name.len() + t.id.len()));
        row.media.retain(|(kind, data)| {
            let bytes = overhead + data.len();
            if remaining_images == 0 || bytes > budget || !valid_media(kind, data) {
                return false;
            }
            remaining_images -= 1;
            budget -= bytes;
            true
        });
    }
    rows.drain(..first);
}

pub(in crate::gateway) fn event(
    session_id: String,
    saved: StoredTranscript,
    limit: usize,
) -> ApiEvent {
    event_with_live(session_id, saved, limit, Vec::new(), false)
}

/// Live display rows are not provider history. Include them in the same
/// bounded window as stored messages, without synthesizing tool receipts.
pub(in crate::gateway) fn event_with_live(
    session_id: String,
    saved: StoredTranscript,
    limit: usize,
    live: Vec<HistoryMessage>,
    tool_metrics: bool,
) -> ApiEvent {
    let mut rows = display_rows(saved, tool_metrics);
    rows.extend(live.into_iter().map(|message| Row {
        message,
        media: Vec::new(),
    }));
    // Apply the window before assigning zero-based prompt ordinals and tool
    // boundaries so a peek cannot attach a photo to a different message.
    window(&mut rows, limit, HISTORY_BYTES);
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

#[test]
fn history_budget_counts_escaped_json_and_keeps_newest_media() {
    let mut latest = Row::new("user", "tail".into(), None);
    latest.media.push(("image/png".into(), "AQID".into()));
    let mut rows = vec![Row::new("assistant", "\0".repeat(128), None), latest];
    window(&mut rows, 10, 800);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].media.len(), 1);
    window(&mut rows, 10, 100);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].media.is_empty());
}
