//! Project only displayable native messages. Provider context, thinking blocks,
//! checkpoint data, and credentials never become fields of a history reply.

use super::valid_media;
use crate::gateway::turns::{StoredTranscript, StoredTurn};
use jcode_harness_api::{
    ApiEvent, HistoryMessage, HistoryTool, RenderedImage, RenderedImageAnchor, RenderedImageSource,
    transcript::user_prompt_text,
};
use jcode_message_types::ContentBlock;
use jcode_message_types::provider_native::{
    PROVIDER_NATIVE_WEB_SEARCH_TOOL, ProviderNativeToolEvent, ProviderNativeTracker,
    visible_text_parts,
};
use serde_json::Value;
use std::collections::HashMap;

// The transport caps the entire JSON envelope at 32 MiB.
const HISTORY_BYTES: usize = 30 * 1024 * 1024;
const SUMMARY_PREFIX: &str = "## Previous Conversation Summary\n\n";

pub(super) fn visible_prompt(text: &str) -> Option<&str> {
    user_prompt_text(text).filter(|text| !text.starts_with(SUMMARY_PREFIX))
}

pub(in crate::gateway) fn display_intent(text: &str) -> Option<String> {
    const CHARS: usize = 200;
    let mut intent = crate::gateway::session_usage::preview(text, 4 * (CHARS + 1))?;
    if let Some((end, _)) = intent.char_indices().nth(CHARS) {
        intent.truncate(end);
        intent.push('…');
    }
    Some(intent)
}

pub(in crate::gateway) fn search_subject(query: &str) -> Option<String> {
    // A provider's open-page action uses the page URL as its query. Keep
    // credentials, signed parameters and fragments out of the phone label.
    if let Ok(mut page) = reqwest::Url::parse(query.trim())
        && matches!(page.scheme(), "http" | "https")
    {
        if page.set_username("").is_err() || page.set_password(None).is_err() {
            return None;
        }
        page.set_query(None);
        page.set_fragment(None);
        return display_intent(page.as_str());
    }
    display_intent(query)
}

struct Row {
    message: HistoryMessage,
    media: Vec<(String, String)>,
    // StoredTurn.response is the whole assistant message, not just the
    // last bit of prose after a provider-side search.
    unsplit_reply: Option<String>,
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
            unsplit_reply: None,
        }
    }
}

fn assistant_rows(
    rows: &mut Vec<Row>,
    blocks: &[ContentBlock],
    tracker: &mut ProviderNativeTracker,
    tool_metrics: bool,
) {
    let text = |rows: &mut Vec<Row>, blocks: &[ContentBlock]| {
        let content = visible_text_parts(blocks).join("\n");
        if !content.trim().is_empty() {
            rows.push(Row::new("assistant", content, None));
        }
    };
    let mut start = 0;
    for (index, block) in blocks.iter().enumerate() {
        let ContentBlock::ProviderNative { provider, item } = block else {
            continue;
        };
        let Some(ProviderNativeToolEvent::Completed {
            id,
            name,
            input,
            output,
            is_error,
        }) = tracker.observe(provider, item)
        else {
            continue;
        };
        if name != PROVIDER_NATIVE_WEB_SEARCH_TOOL || id.is_empty() {
            continue;
        }
        // Keep only a display label and the standard public search summary,
        // not the original provider item, arguments or opaque replay data.
        let label = input["intent"]
            .as_str()
            .and_then(display_intent)
            .or_else(|| input["query"].as_str().and_then(search_subject));
        let input = label.map_or(Value::Null, |intent| serde_json::json!({"intent":intent}));
        let tool = HistoryTool { id, name, input };
        let role = if tool_metrics && is_error {
            "tool_error"
        } else {
            "tool"
        };
        text(rows, &blocks[start..index]);
        let content = jcode_provider_metadata::redact_key_tokens(&output).into_owned();
        rows.push(Row::new(role, content, Some(tool)));
        start = index + 1;
    }
    text(rows, &blocks[start..]);
    if start > 0
        && let Some(last) = rows.last_mut()
    {
        last.unsplit_reply = Some(visible_text_parts(blocks).join("\n"));
    }
}

fn native_rows(history: Vec<Value>, tool_metrics: bool) -> (Vec<Row>, bool) {
    let mut rows = Vec::new();
    let mut calls = HashMap::new();
    let mut native = ProviderNativeTracker::default();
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
        let text = if user {
            visible_text_parts(&known).join("\n")
        } else {
            assistant_rows(&mut rows, &known, &mut native, tool_metrics);
            String::new()
        };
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
        let reply_matches = match &last.unsplit_reply {
            Some(reply) => !reply.trim().is_empty() && reply == &turn.response,
            None => last.message.role == "assistant" && last.message.content == turn.response,
        };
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
        unsplit_reply: None,
    }));
    // Apply the window before assigning zero-based prompt ordinals and tool
    // boundaries so a peek cannot attach a photo to a different message.
    window(&mut rows, limit, HISTORY_BYTES);
    let mut messages = Vec::with_capacity(rows.len());
    let mut images = Vec::new();
    let mut ordinal = 0;
    for Row { message, media, .. } in rows {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_web_search_preserves_prose_and_compacted_prompts_without_private_blocks() {
        use serde_json::json;
        let stored = json!({"turns":[{"prompt":"Earlier", "response":"Old"},
        {"prompt":"Look it up", "response":"Checking.\nDone."}],
        "context":{"history":[
            {"role":"user","content":[{"type":"open_a_i_compaction","encrypted_content":"private"}]},
            {"role":"assistant","content":[
                {"type":"text","text":"Checking."},
                {"type":"provider_native","provider":"anthropic","item":{"type":"server_tool_use",
                    "id":"srvtoolu_1", "name":"web_search", "input":{"query":"private", "intent":"Read the timetable"}}},
                {"type":"provider_native","provider":"anthropic","item":{"type":"web_search_tool_result",
                    "tool_use_id":"srvtoolu_1", "content":[{"url":"https://example.org", "encrypted_content":"private"}]}},
                {"type":"provider_native","provider":"openai","item":{"type":"web_search_call",
                    "id":"ws_a", "status":"failed", "action":{"query":"ferry schedule"}}},
                {"type":"text","text":"Done."}
            ]}
        ]}});
        let event = event_with_live(
            "test".into(),
            serde_json::from_value(stored).unwrap(),
            20,
            vec![],
            true,
        );
        let value = serde_json::to_value(event).unwrap();
        assert!(!value.to_string().contains("private"));
        let rows = value["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 7);
        assert_eq!(rows[2]["content"], "Look it up");
        assert_eq!(rows[3]["content"], "Checking.");
        assert_eq!(
            rows[4]["tool"]["input"],
            json!({"intent":"Read the timetable"})
        );
        assert_eq!(rows[5]["role"], "tool_error");
        assert_eq!(rows[5]["tool"]["input"], json!({"intent":"ferry schedule"}));
        assert_eq!(rows[6]["content"], "Done.");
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
}
