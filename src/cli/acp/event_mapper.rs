use super::*;

impl EventMapper {
    pub(super) fn new(session_id: String, profile: AcpProfile, subagents_supported: bool) -> Self {
        Self {
            _session_id: session_id,
            profile,
            current_tool_id: None,
            tool_inputs: HashMap::new(),
            open_tools: Vec::new(),
            subagents_supported,
            announced_subagents: HashSet::new(),
            subagent_states: HashMap::new(),
        }
    }

    /// Set the profile and client capability on a mapper constructed before
    /// both were known (session construction happens before the first
    /// prompt). Tool-input bookkeeping stays; only capability-dependent
    /// behavior changes.
    pub(super) fn reconfigure(&mut self, profile: AcpProfile, subagents_supported: bool) {
        self.profile = profile;
        self.subagents_supported = subagents_supported;
    }

    /// Adopt the daemon-assigned session id on a mapper constructed for a
    /// probe session before subscribe/attach completed.
    pub(super) fn set_session_id(&mut self, session_id: String) {
        self._session_id = session_id;
    }

    pub(super) fn map_event(&mut self, event: ServerEvent) -> Vec<Value> {
        match super::super::commands::unwrap_turn_event(event) {
            ServerEvent::TextDelta { text } => vec![agent_message_chunk(text)],
            ServerEvent::ReasoningDelta { text } => vec![agent_thought_chunk(text)],
            ServerEvent::TextReplace { text } => vec![agent_message_chunk(text)],
            // ACP chunks cannot retract prior output. Surface the corrected
            // source links rather than silently discarding provider metadata.
            ServerEvent::TextSuffixReplace { new_text, .. } => {
                vec![agent_message_chunk(format!("\n{new_text}"))]
            }
            ServerEvent::ToolStart { id, name } => {
                self.current_tool_id = Some(id.clone());
                self.tool_inputs.entry(id.clone()).or_default();
                self.open_tools.retain(|open| open != &id);
                self.open_tools.push(id.clone());
                vec![json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": id,
                    "title": tool_title(&name),
                    "kind": tool_kind(&name),
                    "status": "pending",
                })]
            }
            ServerEvent::ToolInput { id, delta } => {
                // Older daemons omit the ID. Only those events should use the
                // most recently started tool, since keyed streams can overlap.
                let Some(tool_id) = id.or_else(|| self.current_tool_id.clone()) else {
                    return Vec::new();
                };
                let buffer = self.tool_inputs.entry(tool_id.clone()).or_default();
                buffer.push_str(&delta);
                let Some(raw_input) = parse_json_object(buffer) else {
                    return Vec::new();
                };
                vec![json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool_id,
                    "rawInput": raw_input,
                })]
            }
            ServerEvent::ToolExec { id, name } => {
                self.current_tool_id = Some(id.clone());
                let mut update = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": tool_title(&name),
                    "kind": tool_kind(&name),
                    "status": "in_progress",
                });
                if let Some(input) = self.tool_inputs.get(&id)
                    && let Some(raw_input) = parse_json_object(input)
                    && let Some(object) = update.as_object_mut()
                {
                    object.insert("rawInput".to_string(), raw_input);
                }
                vec![update]
            }
            ServerEvent::ToolDone {
                id,
                name,
                output,
                error,
            } => {
                // Long sessions would otherwise retain every tool input buffer.
                let input = self.tool_inputs.remove(&id);
                self.open_tools.retain(|open| open != &id);
                let mut update = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": tool_title(&name),
                    "kind": tool_kind(&name),
                    "status": if error.is_some() { "failed" } else { "completed" },
                    "content": [{
                        "type": "content",
                        "content": {
                            "type": "text",
                            "text": output,
                        }
                    }],
                    "rawOutput": {
                        "output": output,
                        "error": error,
                    }
                });
                if let Some(input) = input
                    && let Some(raw_input) = parse_json_object(&input)
                    && let Some(object) = update.as_object_mut()
                {
                    object.insert("rawInput".to_string(), raw_input);
                }
                vec![update]
            }
            ServerEvent::GeneratedImage {
                id,
                path,
                output_format,
                revised_prompt,
                ..
            } => vec![json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": "completed",
                "content": [{
                    "type": "content",
                    "content": {
                        "type": "text",
                        "text": format!("Generated image: {path} ({output_format}){}", revised_prompt.map_or_else(String::new, |prompt| format!("\nRevised prompt: {prompt}"))),
                    }
                }]
            })],
            ServerEvent::SwarmStatus { members } => self.map_swarm_status(&members),
            ServerEvent::Todos { payload, .. } => todos_plan_update(&payload),
            ServerEvent::Compaction { trigger, .. } if self.profile.is_extended() => vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {
                    "type": "text",
                    "text": format!("\n[Jcode compacted context: {trigger}]\n"),
                }
            })],
            ServerEvent::SessionRenamed { display_title, .. } => vec![json!({
                "sessionUpdate": "session_info_update",
                "title": display_title,
            })],
            ServerEvent::McpStatus { servers } if self.profile.is_extended() => vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {
                    "type": "text",
                    "text": format!("\n[Jcode MCP status: {}]\n", servers.join(", ")),
                }
            })],
            _ => Vec::new(),
        }
    }

    /// End-of-turn cleanup. V1 ToolCallStatus has no `cancelled`, so an
    /// abandoned tool needs a v1-terminal status or the client spinner stays
    /// `in_progress` forever. Client-initiated cancels are excluded because
    /// the client pre-marked those tools itself (v1 prompt-turn spec).
    pub(super) fn turn_ended(&mut self, close_open_tools: bool) -> Vec<Value> {
        self.current_tool_id = None;
        let mut updates = Vec::new();
        for id in std::mem::take(&mut self.open_tools) {
            self.tool_inputs.remove(&id);
            if close_open_tools {
                updates.push(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "status": "failed",
                }));
            }
        }
        updates
    }

    /// Map a daemon swarm snapshot to ACP `subagent_update` notifications for
    /// the members this session spawned. The ACP spec requires the client to
    /// advertise the `subagents` capability first, an announcing update before
    /// any state patch, and one state snapshot per lifecycle change rather
    /// than one per broadcast.
    fn map_swarm_status(&mut self, members: &[crate::protocol::SwarmMemberStatus]) -> Vec<Value> {
        if !self.subagents_supported {
            return Vec::new();
        }
        // Same ownership rule as the TUI inline gallery: only members whose
        // report-back chain reaches this session, excluding the session
        // itself. Nested workers report to their parent member, so resolve
        // the chain transitively from the snapshot; unrelated swarms stay
        // invisible. Previously announced members stay reachable: a terminal
        // parent ages out of broadcasts while its children still update.
        let session_id = self._session_id.clone();
        let mut ours: Vec<&crate::protocol::SwarmMemberStatus> = Vec::new();
        let mut reachable: Vec<String> = Vec::with_capacity(self.announced_subagents.len() + 1);
        reachable.push(session_id.clone());
        reachable.extend(self.announced_subagents.iter().cloned());
        // Fixed-point walk: a member becomes reachable once its parent is.
        let mut grew = true;
        while grew {
            grew = false;
            for member in members {
                if ours.iter().any(|m| m.session_id == member.session_id)
                    || member.session_id == session_id
                {
                    continue;
                }
                let parent = member
                    .report_back_to_session_id
                    .as_deref()
                    .unwrap_or_default();
                if reachable.iter().any(|id| id == parent) {
                    reachable.push(member.session_id.clone());
                    ours.push(member);
                    grew = true;
                }
            }
        }
        let mut updates = Vec::new();
        for member in ours {
            let state = subagent_state(&member.status);
            let snapshot = state_json(state, &member.status);
            let snapshot_key = snapshot.to_string();
            if self.announced_subagents.insert(member.session_id.clone()) {
                let mut update = json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": member.session_id,
                    "state": snapshot,
                });
                if let Some(object) = update.as_object_mut() {
                    let title = member
                        .task_label
                        .clone()
                        .or_else(|| member.friendly_name.clone());
                    if let Some(title) = title {
                        object.insert("title".to_string(), json!(title));
                    }
                    let description = member.detail.clone();
                    if let Some(description) = description {
                        object.insert("description".to_string(), json!(description));
                    }
                }
                self.subagent_states
                    .insert(member.session_id.clone(), snapshot_key.clone());
                updates.push(update);
                continue;
            }
            // Dedup on the full snapshot: state alone hides ready->stopped or
            // completed->failed transitions that share the same coarse state.
            if self.subagent_states.get(&member.session_id) != Some(&snapshot_key) {
                updates.push(json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": member.session_id,
                    "state": snapshot,
                }));
                self.subagent_states
                    .insert(member.session_id.clone(), snapshot_key);
            }
        }
        // Vanish rule: broadcasts are full snapshots; a non-empty snapshot
        // missing an announced member means the daemon GC'd it (empty
        // snapshots may precede spawn completion, so those never vanish).
        if !members.is_empty() {
            let vanished: Vec<String> = self
                .announced_subagents
                .iter()
                .filter(|id| !members.iter().any(|member| member.session_id == **id))
                .cloned()
                .collect();
            for id in vanished {
                self.announced_subagents.remove(&id);
                let Some(snapshot) = self.subagent_states.remove(&id) else {
                    continue;
                };
                // Already-terminal members GC'd out of retention need no
                // second stop reason; only stuck ones do.
                if snapshot.contains("stopReason") {
                    continue;
                }
                // Absence alone is not proof of failure: swarm stops
                // remove the member before the next broadcast, so a
                // vanished running worker reads as cancelled, matching a
                // deliberate stop rather than a crash the client cannot
                // distinguish anyway.
                let stop_reason = "cancelled";
                updates.push(json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": id,
                    "state": {
                        "state": "idle",
                        "stopReason": stop_reason,
                    },
                }));
            }
        }
        updates
    }
}

/// Map a daemon swarm member lifecycle status onto the ACP subagent state
/// vocabulary. Active statuses are `running`; terminal statuses report
/// `idle` with a stop reason; anything unrecognized stays `unknown` instead
/// of inventing activity.
fn subagent_state(status: &str) -> &'static str {
    match status {
        "running" | "streaming" | "thinking" | "queued" => "running",
        // Stale heartbeat: liveness is unknown, do not keep claiming running.
        "running_stale" => "unknown",
        "ready" | "completed" | "done" => "idle",
        "failed" | "crashed" => "idle",
        "stopped" => "idle",
        "closed" | "disconnected" => "idle",
        _ => "unknown",
    }
}

/// Build the ACP state snapshot for a subagent. Terminal states carry a stop
/// reason so clients can tell success (`end_turn`) from cancellation and
/// failure.
fn state_json(state: &'static str, status: &str) -> Value {
    match (state, status) {
        ("idle", "completed" | "done") => json!({
            "state": "idle",
            "stopReason": "end_turn",
        }),
        ("idle", "failed" | "crashed") => json!({
            "state": "idle",
            "stopReason": "error",
        }),
        ("idle", "stopped") => json!({
            "state": "idle",
            "stopReason": "cancelled",
        }),
        ("idle", "closed" | "disconnected") => json!({
            "state": "idle",
            "stopReason": "cancelled",
        }),
        ("idle", _) => json!({ "state": "idle" }),
        ("running", _) => json!({ "state": "running" }),
        _ => json!({ "state": "unknown" }),
    }
}

fn agent_thought_chunk(text: String) -> Value {
    json!({
        "sessionUpdate": "agent_thought_chunk",
        "content": {
            "type": "text",
            "text": text,
        }
    })
}

/// Map a daemon todo snapshot payload to an ACP `plan` update. The payload
/// carries `todos: [{content, status, priority, ...}]`; ACP plan entries
/// accept pending/in_progress/completed, so cancelled todos are dropped the
/// same way the TUI todo view drops them and any other status is clamped to
/// `pending` to stay inside the closed enum.
fn todos_plan_update(payload: &str) -> Vec<Value> {
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return Vec::new();
    };
    let Some(todos) = value.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    let entries: Vec<Value> = todos
        .iter()
        .filter(|todo| {
            let status = todo.get("status").and_then(Value::as_str).unwrap_or("");
            !crate::todo::todo_status_is_cancelled(status)
        })
        .map(|todo| {
            let status = todo.get("status").and_then(Value::as_str).unwrap_or("");
            let status = crate::todo::canonical_todo_status(status).unwrap_or("");
            let status = match status {
                "completed" => "completed",
                "in_progress" => "in_progress",
                _ => "pending",
            };
            json!({
                "content": todo.get("content").and_then(Value::as_str).unwrap_or(""),
                "status": status,
                "priority": todo.get("priority").and_then(Value::as_str).unwrap_or("medium"),
            })
        })
        .collect();
    vec![json!({
        "sessionUpdate": "plan",
        "entries": entries,
    })]
}
