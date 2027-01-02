//! Provider-native (server-side) tool items.
//!
//! Some providers run tools on their own side, for example Anthropic's
//! `web_search` server tool or the OpenAI Responses `web_search` tool. Their
//! output comes back as opaque, provider-specific blocks (`server_tool_use`,
//! `web_search_tool_result`, `web_search_call`) that often carry encrypted
//! payloads which must be replayed **unmodified** on later turns.
//!
//! jcode stores these verbatim as [`crate::ContentBlock::ProviderNative`] and
//! only the provider that produced them replays them. This module turns the raw
//! items into a small, provider-agnostic description for transcript display.

use serde_json::Value;
use std::borrow::Cow;

/// Provider tag used for Anthropic Messages API server tool blocks.
pub const PROVIDER_NATIVE_ANTHROPIC: &str = "anthropic";
/// Provider tag used for OpenAI Responses API hosted tool items.
pub const PROVIDER_NATIVE_OPENAI: &str = "openai";
/// History-only marker for the phase of the preceding assistant text. Never
/// send this marker itself as a Responses input item.
pub const OPENAI_MESSAGE_PHASE: &str = "message_phase";

/// Only these completed outputs carry Persistent timing state. They do not
/// request a local tool invocation and have no external side effects.
pub fn is_openai_timing_item(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some("reasoning_deadline" | "current_time_reminder" | "clock_call" | "clock_call_output")
    )
}

/// Display name for provider-native web search calls.
pub const PROVIDER_NATIVE_WEB_SEARCH_TOOL: &str = "web_search";

/// Name of jcode's built-in local search tool, which provider-native search
/// replaces.
pub const LOCAL_WEBSEARCH_TOOL: &str = "websearch";
/// Description of jcode's built-in local search tool. Provider-native search
/// only replaces the built-in: an SDK custom tool that reuses the `websearch`
/// name (to route search through the app's own callback) keeps its definition
/// and is never swapped for hosted search.
pub const LOCAL_WEBSEARCH_DESCRIPTION: &str = "Search the web.";

/// True when `tool` is jcode's built-in local `websearch` tool, as opposed to
/// an SDK custom tool with the same name.
pub fn is_builtin_local_websearch(tool: &crate::ToolDefinition) -> bool {
    tool.name == LOCAL_WEBSEARCH_TOOL && tool.description == LOCAL_WEBSEARCH_DESCRIPTION
}

/// Anthropic content block types that belong to server tools and must be
/// stored and replayed verbatim.
pub const ANTHROPIC_SERVER_TOOL_BLOCK_TYPES: &[&str] =
    &["server_tool_use", "web_search_tool_result"];

/// Maximum number of search results listed in a transcript summary.
const MAX_DISPLAY_RESULTS: usize = 10;

/// Provider-agnostic view of a provider-native tool item.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderNativeDisplay {
    /// Tool call id shared by the call and its result.
    pub id: String,
    /// Display tool name, e.g. `web_search`.
    pub name: String,
    /// Tool input when this item starts a call.
    pub input: Option<Value>,
    /// Human-readable result when this item completes a call.
    pub output: Option<String>,
    /// True when the provider reported a failed call.
    pub is_error: bool,
}

/// True when `block_type` is an Anthropic server tool block jcode must keep.
pub fn is_anthropic_server_tool_block(block_type: &str) -> bool {
    ANTHROPIC_SERVER_TOOL_BLOCK_TYPES.contains(&block_type)
}

/// True when a tool call id belongs to a provider-executed tool (Anthropic
/// `srvtoolu_*`, OpenAI `ws_*`). Such rows are streamed mid-response, so a
/// retry rollback must discard them along with the attempt's text.
pub fn is_provider_native_tool_id(id: &str) -> bool {
    id.starts_with("srvtoolu_") || id.starts_with("ws_")
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn search_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    str_field(value, key)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Only project displayable arguments. In particular, a timing-only snapshot
/// has no input, and the provider's sources and opaque state are not arguments.
fn openai_search_input(item: &Value) -> Option<Value> {
    let action = &item["action"];
    let mut input = Value::Null;
    let queries: Vec<_> = action["queries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let url = search_field(action, "url");
    let pattern = search_field(action, "pattern");
    // Keep the single query summary for clients that only read that field.
    if let Some(query) = search_field(action, "query") {
        input["query"] = query.into();
    } else if !queries.is_empty() {
        input["query"] = queries.join(", ").into();
    } else if let Some(page) = url.or(pattern) {
        input["query"] = page.into();
    }
    if !queries.is_empty() {
        input["queries"] = queries.into();
    }
    if let Some(url) = url {
        input["url"] = url.into();
    }
    if let Some(pattern) = pattern {
        input["pattern"] = pattern.into();
    }
    if let Some(intent) = search_field(action, "intent")
        .or_else(|| search_field(&item["input"], "intent"))
        .or_else(|| search_field(item, "intent"))
    {
        input["intent"] = intent.into();
    }
    (!input.is_null()).then_some(input)
}

/// Describe a provider-native item for display. Returns `None` for items that
/// have nothing user-visible.
pub fn provider_native_display(provider: &str, item: &Value) -> Option<ProviderNativeDisplay> {
    match (provider, str_field(item, "type")?) {
        (PROVIDER_NATIVE_ANTHROPIC, "server_tool_use") => Some(ProviderNativeDisplay {
            id: str_field(item, "id")?.to_string(),
            name: str_field(item, "name")
                .unwrap_or(PROVIDER_NATIVE_WEB_SEARCH_TOOL)
                .to_string(),
            input: Some(item.get("input").cloned().unwrap_or(Value::Null)),
            output: None,
            is_error: false,
        }),
        (PROVIDER_NATIVE_ANTHROPIC, "web_search_tool_result") => {
            let id = str_field(item, "tool_use_id")?.to_string();
            let content = item.get("content").unwrap_or(&Value::Null);
            let (output, is_error) = match content {
                Value::Array(results) => (format_results(results.iter()), false),
                other => {
                    let code = str_field(other, "error_code").unwrap_or("unknown_error");
                    (format!("Web search failed: {code}"), true)
                }
            };
            Some(ProviderNativeDisplay {
                id,
                name: PROVIDER_NATIVE_WEB_SEARCH_TOOL.to_string(),
                input: None,
                output: Some(output),
                is_error,
            })
        }
        (PROVIDER_NATIVE_OPENAI, "web_search_call") => {
            let action = item.get("action").unwrap_or(&Value::Null);
            let input = openai_search_input(item);
            let query = input
                .as_ref()
                .and_then(|input| str_field(input, "query"))
                .unwrap_or_default();
            let status = str_field(item, "status").unwrap_or("completed");
            let is_error = status == "failed";
            let mut output = if is_error {
                "Web search failed".to_string()
            } else {
                match str_field(action, "type") {
                    Some("open_page") => format!("Opened page: {query}"),
                    Some("find_in_page") | Some("find") => format!("Searched page: {query}"),
                    _ => format!("Searched: {query}"),
                }
            };
            if let Some(sources) = action.get("sources").and_then(Value::as_array)
                && !sources.is_empty()
            {
                output.push_str("\n\n");
                output.push_str(&format_results(sources.iter()));
            }
            Some(ProviderNativeDisplay {
                id: str_field(item, "id").unwrap_or_default().to_string(),
                name: PROVIDER_NATIVE_WEB_SEARCH_TOOL.to_string(),
                input,
                output: (!matches!(status, "in_progress" | "searching")).then_some(output),
                is_error,
            })
        }
        _ => None,
    }
}

/// Plain-text stand-in for a provider-native item, used when the item cannot be
/// replayed natively (different provider, or the server tool is no longer
/// attached to the request). Keeps what the model learned without sending
/// provider-specific blocks another backend would reject. Returns `None` for
/// items that carry nothing worth keeping (e.g. a bare call start).
/// `call_input` is the input of the matching call start, for result items
/// that do not repeat the query themselves.
pub fn provider_native_text_fallback(
    provider: &str,
    item: &Value,
    call_input: Option<&Value>,
) -> Option<String> {
    let display = provider_native_display(provider, item)?;
    provider_native_display_text_fallback(&display, call_input)
}

/// Render an already decoded native display without decoding its raw item again.
pub fn provider_native_display_text_fallback(
    display: &ProviderNativeDisplay,
    call_input: Option<&Value>,
) -> Option<String> {
    let output = display.output.as_ref()?;
    let query = display
        .input
        .as_ref()
        .or(call_input)
        .and_then(|input| str_field(input, "query"))
        .filter(|query| !query.is_empty());
    // Only titles/URLs survive; say so, or the model may mistake the list for
    // the full results it originally read and "correct" its earlier answer.
    const NOTE: &str =
        "(summary of an earlier provider-side search; page contents are no longer available)";
    Some(match query {
        Some(query) => format!("[{} for \"{query}\"] {NOTE}\n{output}", display.name),
        None => format!("[{} results] {NOTE}\n{output}", display.name),
    })
}

/// A provider-native tool call as seen by display consumers.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderNativeToolEvent {
    /// The provider started running a tool.
    Started {
        id: String,
        name: String,
        input: Value,
    },
    /// The provider finished running a tool. `input` is filled from the
    /// matching start when the result item does not carry it.
    Completed {
        id: String,
        name: String,
        input: Value,
        output: String,
        is_error: bool,
    },
}

/// Pairs provider-native call starts with their results so consumers can
/// render one tool row per call, the same way they render local tools.
#[derive(Debug, Default)]
pub struct ProviderNativeTracker {
    started: std::collections::HashMap<String, (String, Option<Value>)>,
}

impl ProviderNativeTracker {
    /// Observe one item and describe what happened, if anything.
    pub fn observe(&mut self, provider: &str, item: &Value) -> Option<ProviderNativeToolEvent> {
        let display = self.track_display(provider_native_display(provider, item)?);
        let input = display.input.unwrap_or(Value::Null);
        Some(match display.output {
            None => ProviderNativeToolEvent::Started {
                id: display.id,
                name: display.name,
                input,
            },
            Some(output) => ProviderNativeToolEvent::Completed {
                id: display.id,
                name: display.name,
                input,
                output,
                is_error: display.is_error,
            },
        })
    }

    /// Resolve an already decoded snapshot against its own in-flight call.
    pub fn track_display(&mut self, mut display: ProviderNativeDisplay) -> ProviderNativeDisplay {
        if let Some((name, prior)) = self.started.remove(&display.id) {
            display.name = name;
            // The final action wins, but it may not repeat a supplied intent.
            // Never let an empty timing snapshot erase earlier metadata.
            display.input = match (prior, display.input) {
                (prior, None) => prior,
                (Some(Value::Object(mut prior)), Some(Value::Object(next))) => {
                    if next.contains_key("query") {
                        prior.retain(|key, _| key == "intent");
                    }
                    prior.extend(next);
                    Some(Value::Object(prior))
                }
                (_, next) => next,
            };
        }
        if display.output.is_none() {
            self.started.insert(
                display.id.clone(),
                (display.name.clone(), display.input.clone()),
            );
        }
        display
    }

    /// True when `id` was started but has not completed yet.
    pub fn is_started(&self, id: &str) -> bool {
        self.started.contains_key(id)
    }

    /// Forget all in-flight calls (for stream retry rollbacks).
    pub fn clear(&mut self) {
        self.started.clear();
    }
}

/// Visible parts of a reply. A thinking block splits the stored text for
/// replay, not the live answer. Rejoin only those splits, leaving callers'
/// normal separators between distinct text blocks and across tool calls.
pub fn visible_text_parts(blocks: &[crate::ContentBlock]) -> Vec<Cow<'_, str>> {
    use crate::ContentBlock::{AnthropicThinking, ReasoningTrace, Text};
    let mut parts: Vec<Cow<'_, str>> = Vec::new();
    let mut start = 0;
    for (index, block) in blocks.iter().enumerate() {
        let Text { text, .. } = block else { continue };
        let gap = &blocks[start..index];
        if !gap.is_empty()
            && gap
                .iter()
                .all(|b| matches!(b, AnthropicThinking { .. } | ReasoningTrace { .. }))
            && let Some(previous) = parts.last_mut()
        {
            previous.to_mut().push_str(text);
        } else {
            parts.push(Cow::Borrowed(text));
        }
        start = index + 1;
    }
    parts
}

/// Collects provider-native items streamed during one assistant response,
/// remembering where each landed in the streamed text. Interleaving them back in
/// arrival order matters: Anthropic requires a paused (`pause_turn`) turn to be
/// resent exactly as produced, and citations reference text after the results.
#[derive(Debug, Default, Clone)]
pub struct ProviderNativeItems {
    /// (byte offset into the response text at arrival, replayable block)
    items: Vec<(usize, crate::ContentBlock)>,
}

impl ProviderNativeItems {
    /// Record an item that arrived after `text_len` bytes of response text.
    pub fn push(&mut self, text_len: usize, provider: String, item: Value) {
        // OpenAI's added snapshot is a live timing signal, not a replayable
        // output item. Only persist the authoritative completed snapshot.
        if provider == PROVIDER_NATIVE_OPENAI
            && str_field(&item, "type") == Some("web_search_call")
            && matches!(
                str_field(&item, "status"),
                Some("in_progress" | "searching")
            )
        {
            return;
        }
        self.items.push((
            text_len,
            crate::ContentBlock::ProviderNative { provider, item },
        ));
    }

    /// Anthropic signs each thinking block against everything preceding it.
    /// Keep it at its position relative to both text and native tool results.
    pub fn push_anthropic_thinking(&mut self, text_len: usize, thinking: &str, signature: String) {
        let block = if !signature.is_empty() {
            crate::ContentBlock::AnthropicThinking {
                thinking: thinking.to_owned(),
                signature,
            }
        } else if !thinking.is_empty() {
            // Never replay unsigned text or join it to the next signed summary.
            crate::ContentBlock::ReasoningTrace {
                text: thinking.to_owned(),
            }
        } else {
            return;
        };
        self.items.push((text_len, block));
    }

    /// Reasoning can occur on either side of a hosted clock call. Appending
    /// all reasoning at the end instead changes the stateless replay order.
    pub fn push_openai_reasoning(
        &mut self,
        text_len: usize,
        id: String,
        summary: Vec<String>,
        encrypted_content: Option<String>,
        status: Option<String>,
    ) {
        self.items.push((
            text_len,
            crate::ContentBlock::OpenAIReasoning {
                id,
                summary,
                encrypted_content,
                status,
            },
        ));
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Correct trailing text without moving native items to stale byte offsets.
    /// A native item inside the replaced message is an ambiguous boundary, so
    /// leave that unexpected snapshot untouched rather than reorder replay.
    pub fn replace_text_suffix(&mut self, text: &mut String, old: &str, new: &str) -> bool {
        let Some(start) = text.len().checked_sub(old.len()) else {
            return false;
        };
        let end = text.len();
        if self
            .items
            .iter()
            .any(|(offset, _)| *offset > start && *offset < end)
        {
            return false;
        }
        if crate::replace_text_suffix(text, old, new).is_none() {
            return false;
        }
        for (offset, _) in &mut self.items {
            if *offset >= end {
                *offset = text.len();
            }
        }
        true
    }

    /// Input of the recorded call start with this id, for rendering its result.
    #[inline]
    pub fn call_input(&self, id: &str) -> Value {
        if self.items.is_empty() {
            return Value::Null;
        }
        // Match call starts on borrowed fields before cloning the selected input.
        // Completed items can have expensive display summaries we never consume.
        self.items
            .iter()
            .find_map(|(_, block)| {
                let crate::ContentBlock::ProviderNative { provider, item } = block else {
                    return None;
                };
                match (provider.as_str(), str_field(item, "type")) {
                    (PROVIDER_NATIVE_ANTHROPIC, Some("server_tool_use"))
                        if str_field(item, "id") == Some(id) =>
                    {
                        Some(item.get("input").cloned().unwrap_or(Value::Null))
                    }
                    (PROVIDER_NATIVE_OPENAI, Some("web_search_call"))
                        if str_field(item, "id").unwrap_or("") == id
                            && matches!(
                                str_field(item, "status"),
                                Some("in_progress" | "searching")
                            ) =>
                    {
                        Some(openai_search_input(item).unwrap_or(Value::Null))
                    }
                    _ => None,
                }
            })
            .unwrap_or(Value::Null)
    }

    /// Build the content blocks for `text` with the recorded items spliced in
    /// at their arrival offsets. Offsets past the end (or not on a char
    /// boundary) clamp to the nearest valid position. Empty text segments are
    /// skipped. With no items this is just the single text block (if any).
    pub fn interleave(&self, text: &str) -> Vec<crate::ContentBlock> {
        let mut blocks = Vec::new();
        let mut cursor = 0usize;
        // A split can isolate whitespace that was part of the visible text
        // and the signed prefix. Do not lose it when recording the split.
        let split_by_thinking = self.items.iter().any(|(at, block)| {
            *at > 0
                && *at < text.len()
                && matches!(
                    block,
                    crate::ContentBlock::AnthropicThinking { .. }
                        | crate::ContentBlock::ReasoningTrace { .. }
                )
        }) && !text.trim().is_empty();
        let push_text = |blocks: &mut Vec<crate::ContentBlock>, segment: &str| {
            if !segment.is_empty() && (split_by_thinking || !segment.trim().is_empty()) {
                blocks.push(crate::ContentBlock::Text {
                    text: segment.to_string(),
                    cache_control: None,
                });
            }
        };
        for (offset, block) in &self.items {
            let mut at = (*offset).clamp(cursor, text.len());
            while !text.is_char_boundary(at) {
                at += 1;
            }
            push_text(&mut blocks, &text[cursor..at]);
            cursor = at;
            blocks.push(block.clone());
        }
        push_text(&mut blocks, &text[cursor..]);
        blocks
    }
}

fn format_results<'a>(results: impl Iterator<Item = &'a Value>) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut total = 0usize;
    for result in results {
        total += 1;
        if count >= MAX_DISPLAY_RESULTS {
            continue;
        }
        let Some(url) = str_field(result, "url") else {
            continue;
        };
        count += 1;
        let title = str_field(result, "title").filter(|title| !title.trim().is_empty());
        match title {
            Some(title) => out.push_str(&format!("{count}. {title}\n   {url}\n")),
            None => out.push_str(&format!("{count}. {url}\n")),
        }
    }
    if count == 0 {
        return "No results".to_string();
    }
    if total > count {
        out.push_str(&format!("... and {} more\n", total - count));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
#[path = "provider_native_lookup_tests.rs"]
mod lookup_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_correction_keeps_native_item_end_offsets_in_sync() {
        let mut items = ProviderNativeItems::default();
        let mut text = "Earlier.raw".to_string();
        items.push(
            "Earlier.".len(),
            "openai".into(),
            serde_json::json!({"id":"before"}),
        );
        items.push(
            text.len(),
            "openai".into(),
            serde_json::json!({"id":"after"}),
        );
        assert!(items.replace_text_suffix(&mut text, "raw", "longer source link"));
        let blocks = items.interleave(&text);
        assert!(matches!(&blocks[..], [
            crate::ContentBlock::Text { text: a, .. }, crate::ContentBlock::ProviderNative { .. },
            crate::ContentBlock::Text { text: b, .. }, crate::ContentBlock::ProviderNative { .. },
        ] if a == "Earlier." && b == "longer source link"));
        assert!(!items.replace_text_suffix(&mut text, "raw", "stale"));
    }

    #[test]
    fn suffix_correction_rejects_ambiguous_native_item_inside_message() {
        let mut items = ProviderNativeItems::default();
        let mut text = "Earlier.raw".to_string();
        items.push(
            text.len() - 1,
            "openai".into(),
            serde_json::json!({"id":"inside"}),
        );
        assert!(!items.replace_text_suffix(&mut text, "raw", "source"));
        assert_eq!(text, "Earlier.raw");
    }
    use serde_json::json;

    #[test]
    fn anthropic_server_tool_use_is_a_call_start() {
        let item = json!({
            "type": "server_tool_use",
            "id": "srvtoolu_1",
            "name": "web_search",
            "input": {"query": "rust 2024 edition"}
        });
        let display = provider_native_display("anthropic", &item).unwrap();
        assert_eq!(display.id, "srvtoolu_1");
        assert_eq!(display.name, "web_search");
        assert_eq!(display.input, Some(json!({"query": "rust 2024 edition"})));
        assert!(display.output.is_none());
    }

    #[test]
    fn anthropic_result_lists_titles_and_urls() {
        let item = json!({
            "type": "web_search_tool_result",
            "tool_use_id": "srvtoolu_1",
            "content": [
                {"type": "web_search_result", "url": "https://a.example", "title": "A", "encrypted_content": "x"},
                {"type": "web_search_result", "url": "https://b.example", "title": "", "encrypted_content": "y"}
            ]
        });
        let display = provider_native_display("anthropic", &item).unwrap();
        assert_eq!(display.id, "srvtoolu_1");
        assert!(!display.is_error);
        assert_eq!(
            display.output.as_deref(),
            Some("1. A\n   https://a.example\n2. https://b.example")
        );
    }

    #[test]
    fn anthropic_result_error_is_flagged() {
        let item = json!({
            "type": "web_search_tool_result",
            "tool_use_id": "srvtoolu_1",
            "content": {"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"}
        });
        let display = provider_native_display("anthropic", &item).unwrap();
        assert!(display.is_error);
        assert_eq!(
            display.output.as_deref(),
            Some("Web search failed: max_uses_exceeded")
        );
    }

    #[test]
    fn openai_web_search_call_is_call_and_result() {
        let item = json!({
            "type": "web_search_call",
            "id": "ws_1",
            "status": "completed",
            "action": {"type": "search", "query": "jcode"}
        });
        let display = provider_native_display("openai", &item).unwrap();
        assert_eq!(display.id, "ws_1");
        assert_eq!(display.input, Some(json!({"query": "jcode"})));
        assert_eq!(display.output.as_deref(), Some("Searched: jcode"));
    }

    #[test]
    fn hosted_search_projects_only_real_arguments_and_explicit_intent() {
        for (item, expected) in [
            (json!({"status":"in_progress"}), None),
            (
                json!({"status":"failed", "action":{"query":"  ", "queries":[], "intent":" "}}),
                None,
            ),
            (
                json!({"action":{"query":" ", "queries":["one", "", 7, "two"],
                    "intent":" Check releases ", "sources":[{"url":"https://a.test"}]}}),
                Some(
                    json!({"query":"one, two", "queries":["one","two"], "intent":"Check releases"}),
                ),
            ),
            (
                json!({"action":{"type":"open_page", "url":"https://a.test"}, "intent":"Read docs"}),
                Some(
                    json!({"query":"https://a.test", "url":"https://a.test", "intent":"Read docs"}),
                ),
            ),
            (
                json!({"action":{"type":"find_in_page", "url":"https://a.test", "pattern":"versions"}}),
                Some(
                    json!({"query":"https://a.test", "url":"https://a.test", "pattern":"versions"}),
                ),
            ),
            (
                json!({"action":{"type":"find", "pattern":"versions"}, "input":{"intent":"Check dates"}}),
                Some(json!({"query":"versions", "pattern":"versions", "intent":"Check dates"})),
            ),
        ] {
            let mut item = item;
            item["type"] = "web_search_call".into();
            item["id"] = "ws_test".into();
            let display = provider_native_display("openai", &item).unwrap();
            assert_eq!(display.input, expected, "{item}");
        }
    }

    #[test]
    fn openai_search_lifecycle_handles_concurrent_failure_and_rollback() {
        let mut tracker = ProviderNativeTracker::default();
        let mut items = ProviderNativeItems::default();
        for (id, status) in [("ws_a", "in_progress"), ("ws_b", "searching")] {
            let item = json!({"type":"web_search_call", "id":id, "status":status});
            assert!(matches!(tracker.observe("openai", &item),
                Some(ProviderNativeToolEvent::Started { id: got, .. }) if got == id));
            assert!(provider_native_text_fallback("openai", &item, None).is_none());
            items.push(0, "openai".into(), item);
        }
        assert!(items.is_empty());
        let failed = json!({"type":"web_search_call", "id":"ws_b", "status":"failed"});
        assert!(matches!(tracker.observe("openai", &failed),
            Some(ProviderNativeToolEvent::Completed { id, is_error: true, output, .. })
            if id == "ws_b" && output == "Web search failed"));
        assert!(tracker.is_started("ws_a"));
        assert!(!tracker.is_started("ws_b"));
        items.push(0, "openai".into(), failed.clone());
        assert!(matches!(items.interleave("").as_slice(),
            [crate::ContentBlock::ProviderNative { item, .. }] if item == &failed));
        tracker.clear();
        assert!(!tracker.is_started("ws_a"));
    }

    #[test]
    fn openai_completed_only_search_still_finishes_with_query_and_sources() {
        for status in [Some("completed"), None] {
            let mut item = json!({"type":"web_search_call", "id":"ws_legacy",
                "action":{"type":"search", "queries":["one", "two"],
                    "sources":[{"title":"Source", "url":"https://example.test"}]}});
            if let Some(status) = status {
                item["status"] = status.into();
            }
            let mut tracker = ProviderNativeTracker::default();
            assert!(matches!(tracker.observe("openai", &item),
                Some(ProviderNativeToolEvent::Completed { input, output, is_error: false, .. })
                if input["query"] == "one, two" && output.contains("https://example.test")));
            let mut items = ProviderNativeItems::default();
            items.push(0, "openai".into(), item.clone());
            assert!(matches!(items.interleave("").as_slice(),
                [crate::ContentBlock::ProviderNative { item: saved, .. }] if saved == &item));
        }
    }

    #[test]
    fn tracker_pairs_start_with_result() {
        let mut tracker = ProviderNativeTracker::default();
        let start = json!({
            "type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search",
            "input": {"query": "q"}
        });
        let result = json!({
            "type": "web_search_tool_result", "tool_use_id": "srvtoolu_1",
            "content": [{"type": "web_search_result", "url": "https://a.example", "title": "A"}]
        });
        assert!(matches!(
            tracker.observe("anthropic", &start),
            Some(ProviderNativeToolEvent::Started { .. })
        ));
        assert!(tracker.is_started("srvtoolu_1"));
        match tracker.observe("anthropic", &result) {
            Some(ProviderNativeToolEvent::Completed { id, input, .. }) => {
                assert_eq!(id, "srvtoolu_1");
                assert_eq!(input, json!({"query": "q"}));
            }
            other => panic!("expected completion, got {other:?}"),
        }
        assert!(!tracker.is_started("srvtoolu_1"));
    }

    #[test]
    fn text_fallback_keeps_query_and_results() {
        let item = json!({
            "type": "web_search_call", "id": "ws_1", "status": "completed",
            "action": {"type": "search", "query": "jcode"}
        });
        assert_eq!(
            provider_native_text_fallback("openai", &item, None).as_deref(),
            Some(
                "[web_search for \"jcode\"] (summary of an earlier provider-side search; page contents are no longer available)\nSearched: jcode"
            )
        );
        let start =
            json!({"type": "server_tool_use", "id": "s", "name": "web_search", "input": {}});
        assert!(provider_native_text_fallback("anthropic", &start, None).is_none());
        let result = json!({"type": "web_search_tool_result", "tool_use_id": "s", "content": []});
        assert_eq!(
            provider_native_text_fallback("anthropic", &result, Some(&json!({"query": "q"})))
                .as_deref(),
            Some(
                "[web_search for \"q\"] (summary of an earlier provider-side search; page contents are no longer available)\nNo results"
            )
        );
    }

    #[test]
    fn interleave_places_items_at_arrival_offsets() {
        let mut items = ProviderNativeItems::default();
        let start =
            json!({"type": "server_tool_use", "id": "s", "name": "web_search", "input": {}});
        let result = json!({"type": "web_search_tool_result", "tool_use_id": "s", "content": []});
        items.push(9, "anthropic".into(), start.clone());
        items.push(9, "anthropic".into(), result.clone());
        let blocks = items.interleave("Searching. Found it.");
        let kinds: Vec<String> = blocks
            .iter()
            .map(|block| match block {
                crate::ContentBlock::Text { text, .. } => format!("text:{text}"),
                crate::ContentBlock::ProviderNative { item, .. } => {
                    item["type"].as_str().unwrap().to_string()
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "text:Searching",
                "server_tool_use",
                "web_search_tool_result",
                "text:. Found it."
            ]
        );
    }

    #[test]
    fn thinking_splits_preserve_visible_text_but_tool_and_paragraph_boundaries_remain() {
        let mut items = ProviderNativeItems::default();
        items.push_anthropic_thinking(0, "hidden", "first".into());
        items.push_anthropic_thinking(2, "hidden", String::new());
        items.push_anthropic_thinking(2, "", "second".into());
        items.push(4, "anthropic".into(), json!({"type":"server_tool_use"}));
        items.push_anthropic_thinking(4, "hidden", "third".into());
        let mut reply = items.interleave("é  a");
        reply.push(crate::ContentBlock::Text {
            text: "next".into(),
            cache_control: None,
        });
        assert_eq!(visible_text_parts(&reply).join("\n"), "é  \na\nnext");
    }

    #[test]
    fn interleave_without_items_is_plain_text() {
        let blocks = ProviderNativeItems::default().interleave("hello");
        assert_eq!(blocks.len(), 1);
        assert!(ProviderNativeItems::default().interleave("  ").is_empty());
        let mut items = ProviderNativeItems::default();
        items.push(99, "openai".into(), json!({"type": "web_search_call"}));
        assert_eq!(items.interleave("é").len(), 2);
    }

    #[test]
    fn unknown_items_have_no_display() {
        assert!(provider_native_display("anthropic", &json!({"type": "text"})).is_none());
        assert!(provider_native_display("gemini", &json!({"type": "server_tool_use"})).is_none());
    }
}
