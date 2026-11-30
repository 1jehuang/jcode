//! Purpose: Map daemon text and tool events to ACP content updates.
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
}
impl EventMapper {
    pub(super) fn new(session_id: String, profile: AcpProfile) -> Self {
        Self {
            session_id,
            profile,
            current_tool_id: None,
            tool_inputs: HashMap::new(),
        }
    }
    pub(super) fn map_event(&mut self, event: ServerEvent) -> Vec<Value> {
        match super::super::commands::unwrap_turn_event(event) {
            ServerEvent::TextDelta { text } | ServerEvent::TextReplace { text } => {
                vec![agent_message_chunk(text)]
            }
            ServerEvent::TextSuffixReplace { new_text, .. } => {
                vec![agent_message_chunk(format!("\n{new_text}"))]
            }
            ServerEvent::ToolStart { id, name } => {
                self.current_tool_id = Some(id.clone());
                self.tool_inputs.entry(id.clone()).or_default();
                vec![
                    json!({"sessionUpdate":"tool_call","toolCallId":id,"title":tool_title(&name),"kind":tool_kind(&name),"status":"pending"}),
                ]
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
                let mut update = json!({"sessionUpdate":"tool_call_update","toolCallId":id,"title":tool_title(&name),"kind":tool_kind(&name),"status":"in_progress"});
                if let Some(input) = self
                    .tool_inputs
                    .get(update["toolCallId"].as_str().unwrap_or_default())
                    .and_then(|s| parse_json_object(s))
                {
                    update
                        .as_object_mut()
                        .unwrap()
                        .insert("rawInput".into(), input);
                }
                vec![update]
            }
            ServerEvent::ToolDone {
                id,
                name,
                output,
                error,
            } => vec![
                json!({"sessionUpdate":"tool_call_update","toolCallId":id,"title":tool_title(&name),"kind":tool_kind(&name),"status":if error.is_some(){"failed"}else{"completed"},"content":[{"type":"content","content":{"type":"text","text":output}}],"rawOutput":{"output":output,"error":error}}),
            ],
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
fn tool_title(name: &str) -> String {
    match name {
        "bash" => "Running shell command".into(),
        "read" => "Reading file".into(),
        "write" | "edit" | "multiedit" | "patch" | "apply_patch" | "replace" => {
            "Editing files".into()
        }
        "agentgrep" | "grep" | "glob" | "ls" => "Searching workspace".into(),
        "webfetch" | "websearch" => "Fetching web content".into(),
        "todo" => "Updating plan".into(),
        "bg" => "Managing background tasks".into(),
        "skill_manage" => "Loading skill".into(),
        "swarm" => "Coordinating agents".into(),
        "codemode" => "Running script".into(),
        other => other.replace('_', " "),
    }
}
pub(crate) fn tool_kind(name: &str) -> &'static str {
    match name {
        "read" => "read",
        "write" | "edit" | "multiedit" | "patch" | "apply_patch" | "replace" => "edit",
        "bash" | "bg" | "selfdev" | "codemode" => "execute",
        "agentgrep" | "grep" | "glob" | "ls" | "session_search" | "conversation_search" => "search",
        "webfetch" | "websearch" | "codesearch" | "browser" => "fetch",
        "skill_manage" => "read",
        "todo" => "think",
        _ => "other",
    }
}
