//! Purpose: Map daemon text, reasoning, todo and tool events to ACP session updates.
//! Invariants: Tool input buffers remain keyed by call ID and incomplete JSON is never emitted.
//! Outbound module/file tree:
//! src/cli/acp/event_mapper.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/commands.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/event_mapper.rs
//! └── src/cli/acp.rs
use super::*;
pub(super) struct EventMapper {
    session_id: String,
    profile: AcpProfile,
    current_tool_id: Option<String>,
    tool_inputs: HashMap<String, String>,
    /// ACP `messageId` of the model response being streamed; see `observe_boundary`.
    message_id: Option<String>,
}
impl EventMapper {
    pub(super) fn new(session_id: String, profile: AcpProfile) -> Self {
        Self {
            session_id,
            profile,
            current_tool_id: None,
            tool_inputs: HashMap::new(),
            message_id: None,
        }
    }
    /// A model response ends at a tool call, a new provider call, a retry, an
    /// injected steer or the end of a turn. The next text or thought then gets
    /// a new ACP `messageId`, so clients start a new message instead of
    /// running the reply on from the last one. Thought and text of one
    /// response share the id; T3 keeps a segment per kind and id.
    pub(super) fn observe_boundary(&mut self, event: &ServerEvent) {
        if matches!(
            event,
            ServerEvent::ToolStart { .. }
                | ServerEvent::KvCacheRequest { .. }
                | ServerEvent::RetryRollback { .. }
                | ServerEvent::MessageEnd { .. }
                | ServerEvent::SoftInterruptInjected { .. }
                | ServerEvent::Done { .. }
                | ServerEvent::Error { .. }
                | ServerEvent::TurnStopped { .. }
                | ServerEvent::Interrupted
        ) {
            self.message_id = None;
        }
    }
    fn with_message_id(&mut self, mut chunk: Value) -> Value {
        let id = self
            .message_id
            .get_or_insert_with(|| crate::id::new_id("msg"));
        chunk["messageId"] = json!(id);
        chunk
    }
    pub(super) fn map_event(&mut self, event: ServerEvent) -> Vec<Value> {
        let event = super::super::commands::unwrap_turn_event(event);
        self.observe_boundary(&event);
        match event {
            ServerEvent::TextDelta { text } | ServerEvent::TextReplace { text } => {
                vec![self.with_message_id(agent_message_chunk(text))]
            }
            ServerEvent::TextSuffixReplace { new_text, .. } => {
                vec![self.with_message_id(agent_message_chunk(format!("\n{new_text}")))]
            }
            ServerEvent::ReasoningDelta { text } if !text.is_empty() => {
                vec![self.with_message_id(
                    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":text}}),
                )]
            }
            ServerEvent::Todos { payload, .. } => serde_json::from_str::<Value>(&payload)
                .ok()
                .and_then(|snapshot| plan_update(&snapshot))
                .into_iter()
                .collect(),
            ServerEvent::ToolStart { id, name } => {
                self.current_tool_id = Some(id.clone());
                self.tool_inputs.entry(id.clone()).or_default();
                let mut update = tool_update("tool_call", &id, &name);
                update["status"] = "pending".into();
                vec![update]
            }
            ServerEvent::ToolInput { id, delta } => {
                let Some(id) = id.or_else(|| self.current_tool_id.clone()) else {
                    return vec![];
                };
                let buffer = self.tool_inputs.entry(id.clone()).or_default();
                buffer.push_str(&delta);
                let Some(input) = parse_json_object(buffer) else {
                    return vec![];
                };
                vec![json!({"sessionUpdate":"tool_call_update","toolCallId":id,"rawInput":input})]
            }
            ServerEvent::ToolExec { id, name } => {
                self.current_tool_id = Some(id.clone());
                let mut update = tool_update("tool_call_update", &id, &name);
                update["status"] = "in_progress".into();
                let Some(input) = self.tool_inputs.get(&id).and_then(|s| parse_json_object(s))
                else {
                    return vec![update];
                };
                let kind = tool_kind(&name);
                if let Some(locations) = tool_locations(kind, &input) {
                    update["locations"] = locations;
                }
                let diffs = edit_diffs(kind, &input);
                if !diffs.is_empty() {
                    update["content"] = diffs.into();
                }
                // Claude Code's TodoWrite carries the whole list; jcode's own todo tool
                // reaches the plan through the daemon's todo snapshot instead.
                let plan = name
                    .eq_ignore_ascii_case("todowrite")
                    .then(|| plan_update(&input))
                    .flatten();
                update["rawInput"] = input;
                std::iter::once(update).chain(plan).collect()
            }
            ServerEvent::ToolDone {
                id,
                name,
                output,
                error,
            } => {
                let kind = tool_kind(&name);
                let input = self
                    .tool_inputs
                    .remove(&id)
                    .and_then(|s| parse_json_object(&s));
                let mut update = tool_update("tool_call_update", &id, &name);
                update["status"] = if error.is_some() {
                    "failed"
                } else {
                    "completed"
                }
                .into();
                // A completed update replaces the content list, so an edit keeps its diff here.
                let mut content = match (&input, &error) {
                    (Some(input), None) => edit_diffs(kind, input),
                    _ => Vec::new(),
                };
                content.push(json!({"type":"content","content":{"type":"text","text":output}}));
                update["content"] = content.into();
                if let Some(locations) = input.as_ref().and_then(|i| tool_locations(kind, i)) {
                    update["locations"] = locations;
                }
                update["rawOutput"] = json!({"output":output,"error":error});
                vec![update]
            }
            ServerEvent::GeneratedImage {
                id,
                path,
                output_format,
                revised_prompt,
                ..
            } => vec![
                json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed","content":[{"type":"content","content":{"type":"text","text":format!("Generated image: {path} ({output_format}){}",revised_prompt.map(|p|format!("\nRevised prompt: {p}")).unwrap_or_default())}}]}),
            ],
            ServerEvent::Compaction { trigger, .. } if self.profile.is_extended() => {
                vec![agent_message_chunk(format!(
                    "\n[Jcode compacted context: {trigger}]\n"
                ))]
            }
            ServerEvent::SessionRenamed { display_title, .. } => {
                vec![json!({"sessionUpdate":"session_info_update","title":display_title})]
            }
            ServerEvent::McpStatus { servers } if self.profile.is_extended() => {
                vec![agent_message_chunk(format!(
                    "\n[Jcode MCP status: {}]\n",
                    servers.join(", ")
                ))]
            }
            _ => {
                let _ = &self.session_id;
                vec![]
            }
        }
    }
}
fn parse_json_object(input: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(input).ok()?;
    value.as_object()?;
    Some(value)
}
/// `mcp__<server>__<tool>`, the name Claude Code and jcode give MCP tools.
fn mcp_parts(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("mcp__")?
        .split_once("__")
        .filter(|(server, tool)| !server.is_empty() && !tool.is_empty())
}
/// Fields every tool update repeats. ACP has no typed MCP calls, so an MCP tool
/// also names itself in `_meta.toolName`, which T3 reads to show it as one.
fn tool_update(session_update: &str, id: &str, name: &str) -> Value {
    let mut update = json!({"sessionUpdate":session_update,"toolCallId":id,"title":tool_title(name),"kind":tool_kind(name)});
    if mcp_parts(name).is_some() {
        update["_meta"] = json!({"toolName":name});
    }
    update
}
fn tool_title(name: &str) -> String {
    if let Some((server, tool)) = mcp_parts(name) {
        return format!("{server}: {tool}");
    }
    match name.to_ascii_lowercase().as_str() {
        "bash" => "Running shell command".into(),
        "read" => "Reading file".into(),
        "write" | "edit" | "multiedit" | "notebookedit" | "patch" | "apply_patch" | "replace" => {
            "Editing files".into()
        }
        "agentgrep" | "grep" | "glob" | "ls" => "Searching workspace".into(),
        "webfetch" | "websearch" => "Fetching web content".into(),
        "todo" | "todowrite" => "Updating plan".into(),
        "task" | "agent" | "subagent" => "Running subagent".into(),
        "toolsearch" => "Loading tools".into(),
        "bg" => "Managing background tasks".into(),
        "skill_manage" => "Loading skill".into(),
        "swarm" => "Coordinating agents".into(),
        "codemode" => "Running script".into(),
        _ => name.replace('_', " "),
    }
}
/// ACP tool kind. Matching ignores case: Claude Code names its tools `Bash`, `Read`, ...
pub(crate) fn tool_kind(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "read" => "read",
        "write" | "edit" | "multiedit" | "notebookedit" | "patch" | "apply_patch" | "replace" => {
            "edit"
        }
        "bash" | "bg" | "selfdev" | "codemode" => "execute",
        "agentgrep" | "grep" | "glob" | "ls" | "session_search" | "conversation_search" => "search",
        "webfetch" | "websearch" | "codesearch" | "browser" => "fetch",
        "skill_manage" => "read",
        "todo" | "todowrite" => "think",
        _ => "other",
    }
}
/// The file a read or edit tool touches, as ACP `locations`.
fn tool_locations(kind: &str, input: &Value) -> Option<Value> {
    if !matches!(kind, "read" | "edit") {
        return None;
    }
    let path = ["file_path", "notebook_path", "path"]
        .iter()
        .find_map(|key| input.get(*key)?.as_str())?;
    let mut location = json!({"path":path});
    // jcode's read takes `start_line`, Claude Code's Read an `offset` line.
    if let Some(line) = ["start_line", "offset"]
        .iter()
        .find_map(|key| input.get(*key)?.as_u64())
    {
        location["line"] = line.into();
    }
    Some(json!([location]))
}
/// ACP `diff` content for edit tools whose input holds the text: `edits` arrays
/// (jcode `edit`, Claude Code `MultiEdit`), a single `old_string`/`new_string`
/// (Claude Code `Edit`), or a whole-file `content` (`write`/`Write`). Patches and
/// notebook edits carry no old/new text pair and get none.
fn edit_diffs(kind: &str, input: &Value) -> Vec<Value> {
    let Some(path) = input
        .get("file_path")
        .and_then(Value::as_str)
        .filter(|_| kind == "edit")
    else {
        return Vec::new();
    };
    if let Some(content) = input.get("content").and_then(Value::as_str) {
        // shortcut: the overwritten text is unknown, so a rewrite shows as a new file.
        return vec![json!({"type":"diff","path":path,"newText":content})];
    }
    let edits = match input.get("edits").and_then(Value::as_array) {
        Some(edits) => edits.iter().collect(),
        None => vec![input],
    };
    edits
        .into_iter()
        .filter_map(|edit| {
            let old = edit.get("old_string")?.as_str()?;
            let new = edit.get("new_string")?.as_str()?;
            Some(json!({"type":"diff","path":path,"oldText":old,"newText":new}))
        })
        .collect()
}
/// ACP `plan` from a `todos` list: jcode's todo snapshot or Claude Code's TodoWrite input.
fn plan_update(value: &Value) -> Option<Value> {
    let entries: Vec<Value> = value
        .get("todos")?
        .as_array()?
        .iter()
        .filter_map(|todo| {
            let content = todo.get("content")?.as_str()?;
            // ACP has three states; a cancelled todo is no longer pending work.
            let status = match todo.get("status").and_then(Value::as_str) {
                Some("in_progress") => "in_progress",
                Some("completed" | "cancelled") => "completed",
                _ => "pending",
            };
            let priority = todo
                .get("priority")
                .and_then(Value::as_str)
                .filter(|priority| matches!(*priority, "high" | "low"))
                .unwrap_or("medium");
            Some(json!({"content":content,"priority":priority,"status":status}))
        })
        .collect();
    Some(json!({"sessionUpdate":"plan","entries":entries}))
}
