#![deny(unsafe_code)]
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

pub mod repo_ranking;

pub type ImportCoreResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Truncate a string at a valid UTF-8 character boundary.
///
/// Returns a slice of at most `max_bytes` bytes, ending at a valid char
/// boundary so it never panics on multibyte input. This mirrors
/// `jcode_core::util::truncate_str`, duplicated here to keep this leaf crate
/// free of the heavier `jcode-core` dependency.
fn truncate_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Entry in the Claude Code sessions-index.json file.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionIndexEntry {
    pub session_id: String,
    pub full_path: String,
    #[serde(default)]
    pub file_mtime: Option<u64>,
    #[serde(default)]
    pub first_prompt: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub message_count: Option<u32>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub modified: Option<String>,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub is_sidechain: Option<bool>,
}

/// Claude Code sessions-index.json format.
#[derive(Debug, Deserialize)]
pub struct SessionsIndex {
    pub version: u32,
    pub entries: Vec<SessionIndexEntry>,
}

/// Info about a Claude Code session for listing.
#[derive(Debug, Clone)]
pub struct ClaudeCodeSessionInfo {
    pub session_id: String,
    pub first_prompt: String,
    pub summary: Option<String>,
    pub message_count: u32,
    pub created: Option<DateTime<Utc>>,
    pub modified: Option<DateTime<Utc>>,
    pub project_path: Option<String>,
    pub full_path: String,
}

/// Entry in a Claude Code JSONL session file.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeEntry {
    #[serde(rename = "type")]
    pub entry_type: String,
    pub uuid: Option<String>,
    pub parent_uuid: Option<String>,
    #[serde(rename = "sessionId")]
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub message: Option<ClaudeCodeMessage>,
    pub timestamp: Option<String>,
    #[serde(default)]
    pub is_sidechain: bool,
}

/// Message content in Claude Code format.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeMessage {
    pub role: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub content: ClaudeCodeContent,
}

/// Content can be either a plain string or array of blocks.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(untagged)]
pub enum ClaudeCodeContent {
    #[default]
    Empty,
    Text(String),
    Blocks(Vec<ClaudeCodeContentBlock>),
}

/// Individual content block in Claude Code format.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClaudeCodeContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        #[serde(default)]
        #[serde(rename = "signature")]
        _signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        // Claude Code (notably newer/macOS builds, observed on CLI v2.1.x)
        // sometimes writes `tool_result.content` as an array of content blocks
        // (e.g. `[{"type":"text","text":"..."}]` or `[{"type":"image",...}]`)
        // rather than a plain string. The previous `content: String` shape made
        // the *entire* JSONL entry fail to deserialize on the untagged
        // `ClaudeCodeContent` enum, so such messages were silently dropped on
        // import (real data loss). Accept string, null, and array forms.
        #[serde(default, deserialize_with = "deserialize_tool_result_content")]
        content: String,
        #[serde(default)]
        is_error: Option<bool>,
    },
    #[serde(other)]
    Unknown,
}

/// Deserialize a Claude Code `tool_result` content value that may be a plain
/// string, `null`, or an array of content blocks. The whole entry must keep
/// parsing (never get dropped) regardless of shape.
///
/// Array forms are flattened to their textual content. Crucially, `image`
/// blocks are reduced to a compact `[image]` placeholder rather than their
/// base64 payload: real sessions can carry hundreds of KiB of inline image
/// data per tool result, which would otherwise bloat the imported transcript
/// (and any downstream context) with unreadable base64 text.
fn deserialize_tool_result_content<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(tool_result_content_to_text(&value))
}

/// Convert a `tool_result` content value (string / null / array of blocks) to
/// plain text, replacing `image` blocks with a `[image]` placeholder.
fn tool_result_content_to_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => String::new(),
        serde_json::Value::Array(items) => {
            let mut parts: Vec<String> = Vec::new();
            for item in items {
                match item {
                    serde_json::Value::String(text) if !text.trim().is_empty() => {
                        parts.push(text.trim().to_string());
                    }
                    serde_json::Value::Object(map) => {
                        let block_type =
                            map.get("type").and_then(|v| v.as_str()).unwrap_or_default();
                        if block_type == "image" {
                            parts.push("[image]".to_string());
                        } else if let Some(text) = map.get("text").and_then(|v| v.as_str()) {
                            if !text.trim().is_empty() {
                                parts.push(text.trim().to_string());
                            }
                        } else if let Some(content) = map.get("content").and_then(|v| v.as_str())
                            && !content.trim().is_empty()
                        {
                            parts.push(content.trim().to_string());
                        }
                    }
                    _ => {}
                }
            }
            parts.join("\n")
        }
        // Defensive: an unexpected scalar/object shape still yields readable
        // text instead of dropping the message.
        other => extract_external_text_from_json(other, true),
    }
}

pub fn parse_rfc3339_string(value: Option<&str>) -> Option<DateTime<Utc>> {
    value
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn clean_optional_text(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

pub fn resolve_claude_session_path(
    project_dir: &Path,
    entry: &SessionIndexEntry,
) -> Option<PathBuf> {
    let indexed_path = PathBuf::from(&entry.full_path);
    let fallback_path = project_dir.join(format!("{}.jsonl", entry.session_id));
    if indexed_path.exists() {
        Some(indexed_path)
    } else if fallback_path.exists() {
        Some(fallback_path)
    } else {
        None
    }
}

pub fn claude_code_session_info_from_index(
    path: &Path,
    entry: &SessionIndexEntry,
) -> Option<ClaudeCodeSessionInfo> {
    let message_count = entry.message_count.filter(|count| *count > 0)?;
    let summary = clean_optional_text(entry.summary.clone());
    let first_prompt =
        clean_optional_text(entry.first_prompt.clone()).or_else(|| summary.clone())?;

    Some(ClaudeCodeSessionInfo {
        session_id: entry.session_id.clone(),
        first_prompt,
        summary,
        message_count,
        created: parse_rfc3339_string(entry.created.as_deref()),
        modified: parse_rfc3339_string(entry.modified.as_deref()),
        project_path: clean_optional_text(entry.project_path.clone()),
        full_path: path.to_string_lossy().to_string(),
    })
}

pub fn claude_text_from_content(content: &ClaudeCodeContent) -> Option<String> {
    match content {
        ClaudeCodeContent::Empty => None,
        ClaudeCodeContent::Text(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        }
        ClaudeCodeContent::Blocks(blocks) => {
            let text = blocks
                .iter()
                .filter_map(|block| match block {
                    ClaudeCodeContentBlock::Text { text } => Some(text.trim()),
                    ClaudeCodeContentBlock::Thinking { thinking, .. } => Some(thinking.trim()),
                    ClaudeCodeContentBlock::ToolResult { content, .. } => Some(content.trim()),
                    _ => None,
                })
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() { None } else { Some(text) }
        }
    }
}

pub fn ordered_claude_code_message_entries(entries: &[ClaudeCodeEntry]) -> Vec<&ClaudeCodeEntry> {
    let message_entries: Vec<&ClaudeCodeEntry> = entries
        .iter()
        .filter(|e| {
            (e.entry_type == "user" || e.entry_type == "assistant")
                && e.message.is_some()
                && !e.is_sidechain
        })
        .collect();

    let mut uuid_to_entry: HashMap<String, &ClaudeCodeEntry> = HashMap::new();
    for entry in &message_entries {
        if let Some(ref uuid) = entry.uuid {
            uuid_to_entry.insert(uuid.clone(), entry);
        }
    }

    let mut ordered_entries: Vec<&ClaudeCodeEntry> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();

    let mut roots: Vec<&ClaudeCodeEntry> = message_entries
        .iter()
        .filter(|e| {
            e.parent_uuid.is_none()
                || !uuid_to_entry.contains_key(e.parent_uuid.as_deref().unwrap_or_default())
        })
        .copied()
        .collect();

    // Multiple roots occur when a session's parent chain is broken (e.g. a
    // resumed/forked transcript whose first assistant entry references a
    // parent that lives in another file). Without a tiebreak the roots would
    // be walked in raw file order, which can place a later reply before the
    // prompt it answers (observed on real data: an "assistant" error emitted
    // before its "user" prompt). Order roots by timestamp so the reconstructed
    // transcript stays chronological; entries without a timestamp keep their
    // relative file order behind timestamped ones.
    roots.sort_by(|a, b| {
        let a_ts = parse_rfc3339_string(a.timestamp.as_deref());
        let b_ts = parse_rfc3339_string(b.timestamp.as_deref());
        match (a_ts, b_ts) {
            (Some(a_ts), Some(b_ts)) => a_ts.cmp(&b_ts),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });

    for root in roots {
        let mut current = root;
        loop {
            if let Some(ref uuid) = current.uuid {
                if visited.contains(uuid) {
                    break;
                }
                visited.insert(uuid.clone());
            }
            ordered_entries.push(current);

            let next = message_entries.iter().find(|e| {
                e.parent_uuid.as_ref() == current.uuid.as_ref()
                    && e.uuid
                        .as_ref()
                        .map(|u| !visited.contains(u))
                        .unwrap_or(true)
            });

            match next {
                Some(n) => current = n,
                None => break,
            }
        }
    }

    for entry in message_entries {
        if entry
            .uuid
            .as_ref()
            .map(|uuid| visited.contains(uuid))
            .unwrap_or(false)
        {
            continue;
        }
        ordered_entries.push(entry);
    }

    ordered_entries
}

pub fn collect_files_recursive(root: &Path, extension: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, extension, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case(extension))
                .unwrap_or(false)
            {
                out.push(path);
            }
        }
    }

    let mut files = Vec::new();
    walk(root, extension, &mut files);
    files.sort();
    files
}

pub fn collect_recent_files_recursive(root: &Path, extension: &str, limit: usize) -> Vec<PathBuf> {
    fn modified_sort_key(path: &Path) -> u64 {
        path.metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    }

    fn walk(
        dir: &Path,
        extension: &str,
        limit: usize,
        out: &mut BinaryHeap<Reverse<(u64, PathBuf)>>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, extension, limit, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case(extension))
                .unwrap_or(false)
            {
                let key = (modified_sort_key(&path), path);
                if out.len() < limit {
                    out.push(Reverse(key));
                } else if out.peek().map(|smallest| key > smallest.0).unwrap_or(true) {
                    out.pop();
                    out.push(Reverse(key));
                }
            }
        }
    }

    if limit == 0 {
        return Vec::new();
    }

    let mut heap: BinaryHeap<Reverse<(u64, PathBuf)>> = BinaryHeap::new();
    walk(root, extension, limit, &mut heap);
    let mut files: Vec<(u64, PathBuf)> = heap.into_iter().map(|entry| entry.0).collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    files.into_iter().map(|(_, path)| path).collect()
}

pub fn parse_rfc3339_json(value: Option<&serde_json::Value>) -> Option<DateTime<Utc>> {
    value
        .and_then(|v| v.as_str())
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn extract_external_text_from_json(value: &serde_json::Value, include_tools: bool) -> String {
    fn visit(value: &serde_json::Value, include_tools: bool, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) if !text.trim().is_empty() => {
                out.push(text.trim().to_string());
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    visit(item, include_tools, out);
                }
            }
            serde_json::Value::Object(map) => {
                let block_type = map.get("type").and_then(|v| v.as_str()).unwrap_or_default();
                if !include_tools
                    && matches!(block_type, "tool_use" | "tool_result" | "function_call")
                {
                    return;
                }
                if let Some(text) = map.get("text").and_then(|v| v.as_str()) {
                    if !text.trim().is_empty() {
                        out.push(text.trim().to_string());
                    }
                } else if include_tools
                    && let Some(content) = map.get("content").and_then(|v| v.as_str())
                    && !content.trim().is_empty()
                {
                    out.push(content.trim().to_string());
                }
                for (key, nested) in map {
                    if matches!(key.as_str(), "type" | "text" | "content") {
                        continue;
                    }
                    visit(nested, include_tools, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    visit(value, include_tools, &mut out);
    out.join("\n")
}

/// Extract the textual body of an OpenCode message from its part files.
///
/// Modern OpenCode (Go storage, v1.x) stores message bodies in
/// `storage/part/<messageID>/*.json` rather than inline on the message JSON.
/// Each part has a `type` (`text`, `reasoning`, `tool`, `step-start`,
/// `step-finish`, ...). Plain `text` parts are always included; reasoning and
/// tool input/output are included only when `include_tools` is set.
pub fn extract_opencode_part_text(
    parts_base: &Path,
    message_id: &str,
    include_tools: bool,
) -> String {
    let message_parts = parts_base.join(message_id);
    if !message_parts.exists() {
        return String::new();
    }
    let mut out: Vec<String> = Vec::new();
    for part_path in collect_files_recursive(&message_parts, "json") {
        let Ok(file) = File::open(&part_path) else {
            continue;
        };
        let Ok(part) = serde_json::from_reader::<_, serde_json::Value>(file) else {
            continue;
        };
        let part_type = part
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        match part_type {
            "text" => {
                if let Some(text) = part.get("text").and_then(|v| v.as_str())
                    && !text.trim().is_empty()
                {
                    out.push(text.trim().to_string());
                }
            }
            "reasoning" if include_tools => {
                if let Some(text) = part.get("text").and_then(|v| v.as_str())
                    && !text.trim().is_empty()
                {
                    out.push(text.trim().to_string());
                }
            }
            "tool" if include_tools => {
                if let Some(state) = part.get("state") {
                    if let Some(input) = state.get("input") {
                        let input_text = extract_external_text_from_json(input, include_tools);
                        if !input_text.trim().is_empty() {
                            out.push(input_text.trim().to_string());
                        }
                    }
                    if let Some(output) = state.get("output").and_then(|v| v.as_str())
                        && !output.trim().is_empty()
                    {
                        out.push(output.trim().to_string());
                    }
                }
            }
            _ => {}
        }
    }
    out.join("\n")
}

pub fn file_modified_datetime(path: &Path) -> Option<DateTime<Utc>> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .map(DateTime::<Utc>::from)
}

#[derive(Debug, Clone)]
pub struct ExternalMessageRecord {
    pub role: String,
    pub text: String,
    pub timestamp: Option<DateTime<Utc>>,
    pub id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExternalSessionRecord {
    pub source: &'static str,
    pub session_id: String,
    pub short_name: Option<String>,
    pub title: Option<String>,
    pub working_dir: Option<String>,
    pub provider_key: Option<String>,
    pub model: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub path: PathBuf,
    pub messages: Vec<ExternalMessageRecord>,
}

pub fn load_claude_external_messages(
    path: &Path,
    include_tools: bool,
) -> Vec<ExternalMessageRecord> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(|line| line.ok())
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .filter_map(|value| {
            let entry_type = value
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if entry_type != "user" && entry_type != "assistant" {
                return None;
            }
            let message = value.get("message")?;
            let role = message
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or(entry_type)
                .to_string();
            let text = extract_external_text_from_json(
                message.get("content").unwrap_or(&serde_json::Value::Null),
                include_tools,
            );
            if text.trim().is_empty() {
                return None;
            }
            Some(ExternalMessageRecord {
                role,
                text,
                timestamp: parse_rfc3339_json(value.get("timestamp")),
                id: value
                    .get("uuid")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            })
        })
        .collect()
}

pub fn load_codex_external_session(
    path: &Path,
    include_tools: bool,
) -> ImportCoreResult<Option<ExternalSessionRecord>> {
    let file = File::open(path)?;
    let mut lines = BufReader::new(file).lines();
    let Some(first_line) = lines.next() else {
        return Ok(None);
    };
    let header: serde_json::Value = serde_json::from_str(&first_line?)?;
    let meta = if header.get("type").and_then(|v| v.as_str()) == Some("session_meta") {
        header.get("payload").unwrap_or(&header)
    } else {
        &header
    };
    let session_id = meta.get("id").and_then(|v| v.as_str()).unwrap_or_default();
    if session_id.is_empty() {
        return Ok(None);
    }
    let created_at = parse_rfc3339_json(meta.get("timestamp"))
        .or_else(|| parse_rfc3339_json(header.get("timestamp")))
        .unwrap_or_else(Utc::now);
    let mut updated_at = file_modified_datetime(path).unwrap_or(created_at);
    let working_dir = meta.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
    let mut messages = Vec::new();
    for line in lines.map_while(|line| line.ok()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        let line_type = value
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let (role, content_value) = if line_type == "message" {
            let Some(role) = value.get("role").and_then(|v| v.as_str()) else {
                continue;
            };
            (
                role,
                value.get("content").unwrap_or(&serde_json::Value::Null),
            )
        } else if line_type == "response_item" {
            let Some(payload) = value.get("payload") else {
                continue;
            };
            if payload.get("type").and_then(|v| v.as_str()) != Some("message") {
                continue;
            }
            let Some(role) = payload.get("role").and_then(|v| v.as_str()) else {
                continue;
            };
            (
                role,
                payload.get("content").unwrap_or(&serde_json::Value::Null),
            )
        } else {
            continue;
        };
        if role != "user" && role != "assistant" {
            continue;
        }
        let text = extract_external_text_from_json(content_value, include_tools);
        if text.trim().is_empty() {
            continue;
        }
        let timestamp = parse_rfc3339_json(value.get("timestamp"));
        if let Some(ts) = timestamp {
            updated_at = updated_at.max(ts);
        }
        messages.push(ExternalMessageRecord {
            role: role.to_string(),
            text,
            timestamp,
            id: value.get("id").and_then(|v| v.as_str()).map(str::to_string),
        });
    }
    Ok(Some(ExternalSessionRecord {
        source: "codex",
        session_id: session_id.to_string(),
        short_name: Some(format!("codex {}", truncate_str(session_id, 8))),
        title: Some(format!("Codex session {}", truncate_str(session_id, 8))),
        working_dir,
        provider_key: Some("openai-codex".to_string()),
        model: None,
        created_at,
        updated_at,
        path: path.to_path_buf(),
        messages,
    }))
}

pub fn load_pi_external_session(
    path: &Path,
    include_tools: bool,
) -> ImportCoreResult<Option<ExternalSessionRecord>> {
    let file = File::open(path)?;
    let mut lines = BufReader::new(file).lines();
    let Some(first_line) = lines.next() else {
        return Ok(None);
    };
    let header: serde_json::Value = serde_json::from_str(&first_line?)?;
    if header.get("type").and_then(|v| v.as_str()) != Some("session") {
        return Ok(None);
    }
    let session_id = header
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if session_id.is_empty() {
        return Ok(None);
    }
    let created_at = parse_rfc3339_json(header.get("timestamp")).unwrap_or_else(Utc::now);
    let mut updated_at = file_modified_datetime(path).unwrap_or(created_at);
    let working_dir = header
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let mut provider_key = Some("pi".to_string());
    let mut model = None;
    let mut messages = Vec::new();
    for line in lines.map_while(|line| line.ok()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if let Some(ts) = parse_rfc3339_json(value.get("timestamp")) {
            updated_at = updated_at.max(ts);
        }
        match value.get("type").and_then(|v| v.as_str()) {
            Some("model_change") => {
                provider_key = value
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or(provider_key);
                model = value
                    .get("modelId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or(model);
            }
            Some("message") => {
                let Some(message) = value.get("message") else {
                    continue;
                };
                let role = message
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if role != "user" && role != "assistant" {
                    continue;
                }
                let text = extract_external_text_from_json(
                    message.get("content").unwrap_or(&serde_json::Value::Null),
                    include_tools,
                );
                if text.trim().is_empty() {
                    continue;
                }
                messages.push(ExternalMessageRecord {
                    role: role.to_string(),
                    text,
                    timestamp: parse_rfc3339_json(value.get("timestamp")),
                    id: value.get("id").and_then(|v| v.as_str()).map(str::to_string),
                });
            }
            _ => {}
        }
    }
    Ok(Some(ExternalSessionRecord {
        source: "pi",
        session_id: session_id.to_string(),
        short_name: Some(format!("pi {}", truncate_str(session_id, 8))),
        title: Some(format!("Pi session {}", truncate_str(session_id, 8))),
        working_dir,
        provider_key,
        model,
        created_at,
        updated_at,
        path: path.to_path_buf(),
        messages,
    }))
}

pub fn load_opencode_external_session(
    path: &Path,
    messages_base: &Path,
    parts_base: &Path,
    include_tools: bool,
    max_scan_sessions: usize,
) -> ImportCoreResult<Option<ExternalSessionRecord>> {
    let value: serde_json::Value = serde_json::from_reader(File::open(path)?)?;
    let session_id = value.get("id").and_then(|v| v.as_str()).unwrap_or_default();
    if session_id.is_empty() {
        return Ok(None);
    }
    let created_at = value
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(|v| v.as_i64())
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now);
    let updated_at = value
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(|v| v.as_i64())
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .or_else(|| file_modified_datetime(path))
        .unwrap_or(created_at);
    let working_dir = value
        .get("directory")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(|title| truncate_title_text(title, 72))
        .unwrap_or_else(|| format!("OpenCode session {}", truncate_str(session_id, 8)));
    let mut provider_key = Some("opencode".to_string());
    let mut model = None;
    let mut messages = Vec::new();
    let messages_root = messages_base.join(session_id);
    if messages_root.exists() {
        for msg_path in collect_recent_files_recursive(&messages_root, "json", max_scan_sessions) {
            let Ok(msg_value) =
                serde_json::from_reader::<_, serde_json::Value>(File::open(&msg_path)?)
            else {
                continue;
            };
            let role = msg_value
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if role != "user" && role != "assistant" {
                continue;
            }
            if model.is_none() {
                model = msg_value
                    .get("modelID")
                    .or_else(|| msg_value.get("model").and_then(|m| m.get("modelID")))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
            }
            provider_key = msg_value
                .get("providerID")
                .or_else(|| msg_value.get("model").and_then(|m| m.get("providerID")))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or(provider_key);
            let message_id = msg_value
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            // Modern OpenCode stores body text in part files keyed by message id.
            // Fall back to legacy inline content/summary for older stores.
            let mut text = message_id
                .as_deref()
                .map(|id| extract_opencode_part_text(parts_base, id, include_tools))
                .unwrap_or_default();
            if text.trim().is_empty() {
                text = msg_value
                    .get("content")
                    .or_else(|| msg_value.get("summary"))
                    .map(|value| extract_external_text_from_json(value, include_tools))
                    .unwrap_or_default();
            }
            if text.trim().is_empty() {
                continue;
            }
            messages.push(ExternalMessageRecord {
                role: role.to_string(),
                text,
                timestamp: None,
                id: message_id,
            });
        }
    }
    Ok(Some(ExternalSessionRecord {
        source: "opencode",
        session_id: session_id.to_string(),
        short_name: Some(format!("opencode {}", truncate_str(session_id, 8))),
        title: Some(title),
        working_dir,
        provider_key,
        model,
        created_at,
        updated_at,
        path: path.to_path_buf(),
        messages,
    }))
}

/// Decode a Cursor transcript file's session id.
///
/// Cursor agent stores transcripts at
/// `~/.cursor/projects/<project>/agent-transcripts/<session-id>/<session-id>.jsonl`,
/// so the file stem is the session UUID. Fall back to a hash of the path when the
/// stem is not a UUID (e.g. unexpected layouts).
pub fn cursor_session_id_from_path(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    if looks_like_uuid(&stem) {
        return stem;
    }
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

fn looks_like_uuid(s: &str) -> bool {
    let groups = [8usize, 4, 4, 4, 12];
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != groups.len() {
        return false;
    }
    parts
        .iter()
        .zip(groups.iter())
        .all(|(part, &len)| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether a Cursor transcript path is a *subagent* transcript rather than a
/// top-level session. Cursor nests subagent runs at
/// `.../agent-transcripts/<parent>/subagents/<child>.jsonl`; these are not
/// independently resumable sessions, so the resume picker skips them (they would
/// otherwise appear as duplicate/stray rows alongside the parent session).
pub fn is_cursor_subagent_transcript(path: &Path) -> bool {
    path.parent()
        .and_then(|dir| dir.file_name())
        .and_then(|name| name.to_str())
        .map(|name| name == "subagents")
        .unwrap_or(false)
}

/// Best-effort decode of a Cursor project directory name back into an absolute
/// path. Cursor encodes the working directory by replacing `/` with `-`, e.g.
/// `/Users/alex/Repo` -> `Users-alex-Repo`. Because real path segments can also
/// contain hyphens, we greedily walk segment boundaries and prefer prefixes that
/// exist on disk, always returning a decoded absolute path even when the final
/// directory no longer exists.
pub fn cursor_cwd_from_project_dir(project_name: &str) -> Option<String> {
    if project_name.is_empty() || project_name == "projects" || project_name == "empty-window" {
        return None;
    }
    let segments: Vec<&str> = project_name.split('-').collect();
    if segments.is_empty() {
        return None;
    }
    let mut resolved_prefix = String::new();
    let mut current = segments[0].to_string();
    let mut i = 1;
    while i < segments.len() {
        let candidate = format!("{resolved_prefix}/{current}");
        if Path::new(&candidate).is_dir() {
            resolved_prefix = candidate;
            current = segments[i].to_string();
        } else {
            current = format!("{current}-{}", segments[i]);
        }
        i += 1;
    }
    let best_effort = format!("{resolved_prefix}/{current}");
    Some(best_effort)
}

/// Infer the Cursor working directory from a transcript path by walking up to the
/// `<project>/agent-transcripts/` boundary and decoding the project dir name.
pub fn cursor_cwd_from_transcript_path(path: &Path) -> Option<String> {
    let mut components: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    let idx = components.iter().position(|c| c == "agent-transcripts")?;
    if idx == 0 {
        return None;
    }
    let project = std::mem::take(&mut components[idx - 1]);
    cursor_cwd_from_project_dir(&project)
}

/// Load a Cursor agent transcript into an [`ExternalSessionRecord`].
///
/// Cursor transcripts are JSONL with one object per line; each line has `role`
/// at the top level and an Anthropic-style `message.content[]` array of blocks
/// (`text`, `thinking`, `tool_use`, `tool_result`). There are no per-line
/// timestamps or model hints in the transcript, so created/updated fall back to
/// the file mtime and the working dir is inferred from the project dir name.
pub fn load_cursor_external_session(
    path: &Path,
    include_tools: bool,
) -> ImportCoreResult<Option<ExternalSessionRecord>> {
    // Skip Cursor subagent transcripts: they are nested runs of a parent session,
    // not independently resumable/searchable top-level sessions.
    if is_cursor_subagent_transcript(path) {
        return Ok(None);
    }
    let file = File::open(path)?;
    let mut messages = Vec::new();
    for line in BufReader::new(file).lines().map_while(|line| line.ok()) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let role = match value
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
        {
            "user" | "human" => "user",
            "assistant" | "model" => "assistant",
            _ => continue,
        };
        let content = value
            .get("message")
            .and_then(|message| message.get("content"))
            .or_else(|| value.get("content"))
            .unwrap_or(&serde_json::Value::Null);
        let text = extract_external_text_from_json(content, include_tools);
        if text.trim().is_empty() {
            continue;
        }
        messages.push(ExternalMessageRecord {
            role: role.to_string(),
            text,
            timestamp: None,
            id: None,
        });
    }
    if messages.is_empty() {
        return Ok(None);
    }
    let session_id = cursor_session_id_from_path(path);
    let created_at = file_modified_datetime(path).unwrap_or_else(Utc::now);
    let updated_at = created_at;
    let working_dir = cursor_cwd_from_transcript_path(path);
    let title = messages
        .iter()
        .find(|message| message.role == "user")
        .map(|message| truncate_title_text(&message.text, 72))
        .unwrap_or_else(|| format!("Cursor session {}", truncate_str(&session_id, 8)));
    Ok(Some(ExternalSessionRecord {
        source: "cursor",
        session_id: session_id.clone(),
        short_name: Some(format!("cursor {}", truncate_str(&session_id, 8))),
        title: Some(title),
        working_dir,
        provider_key: Some("cursor".to_string()),
        model: None,
        created_at,
        updated_at,
        path: path.to_path_buf(),
        messages,
    }))
}

pub fn truncate_title_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        format!(
            "{}…",
            trimmed
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    }
}

pub fn extract_text_from_json_value(value: &serde_json::Value) -> String {
    fn visit(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) if !text.trim().is_empty() => {
                out.push(text.trim().to_string());
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    visit(item, out);
                }
            }
            serde_json::Value::Object(map) => {
                if let Some(text) = map.get("text").and_then(|v| v.as_str()) {
                    if !text.trim().is_empty() {
                        out.push(text.trim().to_string());
                    }
                    return;
                }
                if let Some(text) = map.get("title").and_then(|v| v.as_str())
                    && !text.trim().is_empty()
                {
                    out.push(text.trim().to_string());
                }
                for (key, nested) in map {
                    if key == "type" || key == "title" {
                        continue;
                    }
                    visit(nested, out);
                }
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    visit(value, &mut out);
    out.join(" ")
}

pub fn truncate_title(s: &str) -> String {
    let trimmed = s.lines().next().unwrap_or_default().trim();
    const MAX_CHARS: usize = 80;
    if trimmed.chars().count() <= MAX_CHARS {
        trimmed.to_string()
    } else {
        let mut out = trimmed
            .chars()
            .take(MAX_CHARS.saturating_sub(3))
            .collect::<String>();
        out.push_str("...");
        out
    }
}

pub fn codex_title_candidate(text: &str) -> Option<String> {
    let cleaned = text.replace("<environment_context>", "");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.starts_with("# AGENTS.md instructions")
        || cleaned.starts_with("<permissions instructions>")
        || cleaned.contains("\n<INSTRUCTIONS>")
    {
        return None;
    }
    Some(truncate_title(cleaned))
}

/// Decide whether a Claude Code user message makes a good session title.
///
/// Claude Code injects synthetic "user" messages for slash commands, command
/// output, and local-command caveats (wrapped in tags like
/// `<local-command-caveat>`, `<command-name>`, `<local-command-stdout>`). Using
/// the raw first user message as the title surfaces this noise (observed on
/// real data: a session titled `<local-command-caveat>Caveat: ...`). Skip those
/// wrapper messages so the first *real* prompt becomes the title instead.
pub fn claude_title_candidate(text: &str) -> Option<String> {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return None;
    }
    const WRAPPER_PREFIXES: [&str; 6] = [
        "<local-command-caveat>",
        "<local-command-stdout>",
        "<local-command-stderr>",
        "<command-name>",
        "<command-message>",
        "<command-args>",
    ];
    if WRAPPER_PREFIXES
        .iter()
        .any(|prefix| cleaned.starts_with(prefix))
    {
        return None;
    }
    // Caveat blocks sometimes lead with stray whitespace/newlines before the
    // tag; catch those too without being so broad we drop legitimate prompts
    // that merely mention a command.
    if cleaned.contains("<local-command-caveat>")
        && cleaned.starts_with("Caveat: The messages below were generated")
    {
        return None;
    }
    Some(truncate_title(cleaned))
}

pub fn imported_claude_code_session_id(session_id: &str) -> String {
    format!("imported_cc_{}", session_id)
}

pub fn imported_codex_session_id(session_id: &str) -> String {
    format!("imported_codex_{}", session_id)
}

pub fn imported_opencode_session_id(session_id: &str) -> String {
    format!("imported_opencode_{}", session_id)
}

pub fn imported_pi_session_id(session_path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_path.as_bytes());
    let digest = hasher.finalize();
    format!("imported_pi_{}", hex::encode(&digest[..8]))
}

pub fn imported_cursor_session_id(session_id: &str) -> String {
    format!("imported_cursor_{}", session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_optional_text_trims_and_drops_empty() {
        assert_eq!(
            clean_optional_text(Some("  hello  ".into())),
            Some("hello".into())
        );
        assert_eq!(clean_optional_text(Some("   ".into())), None);
        assert_eq!(clean_optional_text(None), None);
    }

    #[test]
    fn cursor_session_id_from_path_uses_uuid_stem() {
        let path = Path::new(
            "/home/u/.cursor/projects/demo/agent-transcripts/\
11111111-2222-3333-4444-555555555555/11111111-2222-3333-4444-555555555555.jsonl",
        );
        assert_eq!(
            cursor_session_id_from_path(path),
            "11111111-2222-3333-4444-555555555555"
        );
        // Non-UUID stems fall back to a stable hash (hex, 16 chars).
        let other = Path::new("/tmp/not-a-uuid.jsonl");
        let id = cursor_session_id_from_path(other);
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn cursor_cwd_decodes_project_dir_with_hyphenated_segment() {
        // The greedy decoder commits prefixes that exist on disk and rejoins the
        // rest with literal hyphens. With no real dirs it returns the all-slash
        // best-effort decode of the first segment plus a hyphen-joined tail.
        let decoded = cursor_cwd_from_project_dir("tmp-cursor-demo").unwrap();
        assert!(
            decoded.starts_with('/'),
            "decoded path must be absolute: {decoded}"
        );
        assert!(decoded.contains("tmp"));
        assert_eq!(cursor_cwd_from_project_dir("projects"), None);
        assert_eq!(cursor_cwd_from_project_dir("empty-window"), None);
    }

    #[test]
    fn cursor_cwd_from_transcript_path_walks_to_project_dir() {
        let path =
            Path::new("/home/u/.cursor/projects/Users-alex-Repo/agent-transcripts/abc/abc.jsonl");
        let cwd = cursor_cwd_from_transcript_path(path).unwrap();
        assert!(cwd.starts_with('/'));
        assert!(cwd.contains("Users"));
    }

    #[test]
    fn cursor_subagent_transcripts_are_detected() {
        let subagent = Path::new(
            "/home/u/.cursor/projects/demo/agent-transcripts/parent/subagents/child.jsonl",
        );
        assert!(is_cursor_subagent_transcript(subagent));
        let top_level =
            Path::new("/home/u/.cursor/projects/demo/agent-transcripts/parent/parent.jsonl");
        assert!(!is_cursor_subagent_transcript(top_level));
    }

    #[test]
    fn load_cursor_external_session_skips_subagent_transcripts() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!(
            "jcode-cursor-subagent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sub_dir = dir.join("projects/demo/agent-transcripts/parent/subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let path = sub_dir.join("child.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(
            file,
            "{{\"role\":\"user\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"subagent work\"}}]}}}}"
        )
        .unwrap();
        drop(file);
        assert!(
            load_cursor_external_session(&path, false)
                .unwrap()
                .is_none(),
            "subagent transcripts should be skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_cursor_external_session_parses_content_blocks() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!(
            "jcode-cursor-loader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let session_dir = dir.join("projects/demo/agent-transcripts/abc");
        std::fs::create_dir_all(&session_dir).unwrap();
        let path = session_dir.join("abc.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(
            file,
            "{{\"role\":\"user\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hello cursor\"}}]}}}}"
        )
        .unwrap();
        writeln!(
            file,
            "{{\"role\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hi there\"}}]}}}}"
        )
        .unwrap();
        drop(file);

        let record = load_cursor_external_session(&path, false)
            .unwrap()
            .expect("cursor record");
        assert_eq!(record.source, "cursor");
        assert_eq!(record.provider_key.as_deref(), Some("cursor"));
        assert_eq!(record.messages.len(), 2);
        assert_eq!(record.messages[0].role, "user");
        assert!(record.messages[0].text.contains("hello cursor"));
        assert_eq!(record.title.as_deref(), Some("hello cursor"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_text_from_blocks_joins_textual_content() {
        let content = ClaudeCodeContent::Blocks(vec![
            ClaudeCodeContentBlock::Text {
                text: " hello ".into(),
            },
            ClaudeCodeContentBlock::Thinking {
                thinking: " thought ".into(),
                _signature: None,
            },
            ClaudeCodeContentBlock::ToolResult {
                tool_use_id: "tool".into(),
                content: " result ".into(),
                is_error: None,
            },
            ClaudeCodeContentBlock::Unknown,
        ]);
        assert_eq!(
            claude_text_from_content(&content),
            Some("hello\nthought\nresult".into())
        );
    }

    #[test]
    fn ordered_claude_entries_follow_parent_chain() {
        let jsonl = [
            r#"{"type":"assistant","uuid":"b","parentUuid":"a","message":{"role":"assistant","content":"there"}}"#,
            r#"{"type":"user","uuid":"a","message":{"role":"user","content":"hi"}}"#,
        ];
        let entries = jsonl
            .iter()
            .map(|line| serde_json::from_str::<ClaudeCodeEntry>(line).unwrap())
            .collect::<Vec<_>>();
        let ordered = ordered_claude_code_message_entries(&entries);
        assert_eq!(
            ordered
                .iter()
                .map(|entry| entry.uuid.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("a"), Some("b")]
        );
    }

    #[test]
    fn tool_result_content_accepts_array_blocks() {
        // Newer/macOS Claude Code writes tool_result.content as an array of
        // content blocks. The entry must still parse (not be dropped) and the
        // array must flatten to its textual content.
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"hello world"}]}]}}"#;
        let entry = serde_json::from_str::<ClaudeCodeEntry>(line)
            .expect("entry with array tool_result content should parse");
        let ClaudeCodeContent::Blocks(blocks) = entry.message.unwrap().content else {
            panic!("expected block content");
        };
        match &blocks[0] {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "hello world");
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_content_accepts_string() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"plain"}]}}"#;
        let entry = serde_json::from_str::<ClaudeCodeEntry>(line).unwrap();
        let ClaudeCodeContent::Blocks(blocks) = entry.message.unwrap().content else {
            panic!("expected block content");
        };
        match &blocks[0] {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, "plain"),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn ordered_claude_entries_sort_broken_chain_roots_by_timestamp() {
        // Real-data shape (session b18f57b9): the assistant reply has a
        // parentUuid that is NOT present in the file, so both entries are
        // "roots". The user prompt has an earlier timestamp than the assistant
        // reply, so it must come first even though it appears second in the
        // file.
        let jsonl = [
            r#"{"type":"assistant","uuid":"b","parentUuid":"missing","timestamp":"2026-06-25T23:37:31.001Z","message":{"role":"assistant","content":"Not logged in"}}"#,
            r#"{"type":"user","uuid":"a","timestamp":"2026-06-25T23:37:30.839Z","message":{"role":"user","content":"hi"}}"#,
        ];
        let entries = jsonl
            .iter()
            .map(|line| serde_json::from_str::<ClaudeCodeEntry>(line).unwrap())
            .collect::<Vec<_>>();
        let ordered = ordered_claude_code_message_entries(&entries);
        assert_eq!(
            ordered
                .iter()
                .map(|entry| entry.uuid.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("a"), Some("b")],
            "earlier-timestamped user prompt should precede the assistant reply"
        );
    }

    #[test]
    fn claude_title_candidate_skips_command_wrappers() {
        assert_eq!(
            claude_title_candidate("<local-command-caveat>Caveat: The messages below..."),
            None
        );
        assert_eq!(
            claude_title_candidate("<command-name>/model</command-name>"),
            None
        );
        assert_eq!(
            claude_title_candidate(
                "<local-command-stdout>Set model to Opus</local-command-stdout>"
            ),
            None
        );
        assert_eq!(claude_title_candidate("   "), None);
        assert_eq!(
            claude_title_candidate("can you fix my jcode server version?"),
            Some("can you fix my jcode server version?".into())
        );
    }

    #[test]
    fn imported_pi_id_is_stable_and_prefixed() {
        assert_eq!(
            imported_pi_session_id("/tmp/session"),
            imported_pi_session_id("/tmp/session")
        );
        assert!(imported_pi_session_id("/tmp/session").starts_with("imported_pi_"));
    }

    #[test]
    fn collect_recent_files_returns_empty_for_zero_limit() {
        assert!(collect_recent_files_recursive(Path::new("."), "rs", 0).is_empty());
    }

    #[test]
    fn extract_external_text_respects_include_tools() {
        let value = serde_json::json!([
            {"type": "text", "text": " hello "},
            {"type": "tool_result", "content": " tool output "}
        ]);
        assert_eq!(extract_external_text_from_json(&value, false), "hello");
        assert_eq!(
            extract_external_text_from_json(&value, true),
            "hello\ntool output"
        );
    }

    #[test]
    fn extract_text_from_json_collects_nested_text() {
        let value = serde_json::json!({
            "type": "message",
            "content": [
                {"type": "text", "text": " hello "},
                {"title": "ignored title", "other": " world "}
            ]
        });
        assert_eq!(
            extract_text_from_json_value(&value),
            "hello ignored title world"
        );
    }

    #[test]
    fn codex_title_candidate_filters_environment_noise() {
        assert_eq!(
            codex_title_candidate("<environment_context> Build feature"),
            Some("Build feature".into())
        );
        assert_eq!(
            codex_title_candidate(
                "# AGENTS.md instructions
Do x"
            ),
            None
        );
    }

    fn tool_result_block(line: &str) -> ClaudeCodeContentBlock {
        let entry = serde_json::from_str::<ClaudeCodeEntry>(line)
            .expect("entry should parse regardless of tool_result content shape");
        let ClaudeCodeContent::Blocks(blocks) = entry.message.unwrap().content else {
            panic!("expected block content");
        };
        blocks.into_iter().next().expect("at least one block")
    }

    #[test]
    fn tool_result_content_accepts_plain_string() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"plain"}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, "plain"),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_content_accepts_array_text_blocks() {
        // Newer/macOS Claude Code writes tool_result.content as an array of
        // content blocks. The entry must still parse and flatten to text.
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"hello"},{"type":"text","text":"world"}]}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "hello\nworld");
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_image_block_becomes_placeholder_not_base64() {
        // Image tool_result content must not leak its base64 payload into the
        // imported transcript; it collapses to a compact `[image]` placeholder.
        let blob = "Q".repeat(120_000);
        let line = format!(
            r#"{{"type":"user","uuid":"u1","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":[{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{blob}"}}}}]}}]}}}}"#
        );
        match tool_result_block(&line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "[image]");
                assert!(
                    !content.contains('Q'),
                    "base64 image data leaked into tool_result text"
                );
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_mixed_text_and_image_blocks() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"see this"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "see this\n[image]");
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_null_content_keeps_entry_alive() {
        // A null/missing content must not drop the whole JSONL entry.
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":null}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, ""),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_missing_content_defaults_to_empty() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, ""),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }
}
