use super::*;
use crate::protocol::{MemoryStateSnapshot, NotificationType};
use std::collections::HashSet;

fn memory_state_key(state: &MemoryStateSnapshot) -> &'static str {
    match state {
        MemoryStateSnapshot::Idle => "idle",
        MemoryStateSnapshot::Embedding => "embedding",
        MemoryStateSnapshot::SidecarChecking { .. } => "sidecar_checking",
        MemoryStateSnapshot::FoundRelevant { .. } => "found_relevant",
        MemoryStateSnapshot::Extracting { .. } => "extracting",
        MemoryStateSnapshot::Maintaining { .. } => "maintaining",
        MemoryStateSnapshot::ToolAction { .. } => "tool_action",
    }
}

fn memory_state_label(state: &MemoryStateSnapshot) -> String {
    match state {
        MemoryStateSnapshot::Idle => "idle".into(),
        MemoryStateSnapshot::Embedding => "embedding".into(),
        MemoryStateSnapshot::SidecarChecking { count } => {
            format!("checking sidecar ({count} memories)")
        }
        MemoryStateSnapshot::FoundRelevant { count } => format!("found {count} relevant memories"),
        MemoryStateSnapshot::Extracting { reason } => format!("extracting memories ({reason})"),
        MemoryStateSnapshot::Maintaining { phase } => format!("maintaining memories ({phase})"),
        MemoryStateSnapshot::ToolAction { action, .. } => format!("memory tool: {action}"),
    }
}

impl EventMapper {
    pub(super) fn new(
        session_id: String,
        profile: AcpProfile,
        notices_enabled: bool,
        subagents_supported: bool,
        compaction_enabled: bool,
        plan_supported: bool,
    ) -> Self {
        Self {
            session_id,
            profile,
            client: AcpClientCapabilities::default(),
            notices_enabled,
            compaction_enabled,
            last_memory_state: None,
            last_notification: None,
            activity: Arc::default(),
            current_tool_id: None,
            tool_inputs: HashMap::new(),
            tool_contents: HashMap::new(),
            open_tools: Vec::new(),
            subagents_supported,
            plan_supported,
            announced_subagents: HashSet::new(),
            subagent_states: HashMap::new(),
            working_dir: None,
        }
    }

    /// Set the profile and client capability on a mapper constructed before
    /// both were known (session construction happens before the first
    /// prompt). Tool-input bookkeeping stays; only capability-dependent
    /// behavior changes.
    pub(super) fn reconfigure(
        &mut self,
        profile: AcpProfile,
        notices_enabled: bool,
        subagents_supported: bool,
        compaction_enabled: bool,
        plan_supported: bool,
    ) {
        self.profile = profile;
        self.notices_enabled = notices_enabled;
        self.subagents_supported = subagents_supported;
        self.compaction_enabled = compaction_enabled;
        self.plan_supported = plan_supported;
    }

    /// Whether the client advertised the notices capability, so daemon
    /// notifications map to `session/update/notice` instead of conversation
    /// text.
    pub(super) fn notices_enabled(&self) -> bool {
        self.notices_enabled
    }

    /// Whether a Compaction event becomes conversation text: true only for
    /// extended-profile clients without the compaction capability, which
    /// receive a plain agent message instead of compaction updates.
    pub(super) fn compaction_becomes_text(&self) -> bool {
        !self.compaction_enabled && self.profile.is_extended()
    }

    /// Adopt the daemon-assigned session id on a mapper constructed for a
    /// probe session before subscribe/attach completed.
    pub(super) fn set_session_id(&mut self, session_id: String) {
        self.session_id = session_id;
    }

    /// Adopt the session's working directory for subagent announcements.
    pub(super) fn set_working_dir(&mut self, working_dir: String) {
        self.working_dir = Some(working_dir);
    }

    /// Whether a `subagent_update` announced this child id already.
    pub(super) fn has_announced_subagent(&self, session_id: &str) -> bool {
        self.announced_subagents.contains(session_id)
    }

    pub(super) fn map_event(&mut self, event: ServerEvent) -> Vec<Value> {
        let event = super::super::commands::unwrap_turn_event(event);
        // Only an unbroken run of the same notification counts as a repeat;
        // anything else ends the chain so a later identical message still
        // notifies.
        if !matches!(event, ServerEvent::Notification { .. }) {
            self.last_notification = None;
        }
        match event {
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
                let content = vec![tool_text_content(&output)];
                self.tool_contents.insert(id.clone(), content.clone());
                let mut update = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": tool_title(&name),
                    "kind": tool_kind(&name),
                    "status": if error.is_some() { "failed" } else { "completed" },
                    "content": content,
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
            } => {
                let content = vec![tool_text_content(&format!(
                    "Generated image: {path} ({output_format}){}",
                    revised_prompt
                        .map_or_else(String::new, |prompt| format!("\nRevised prompt: {prompt}"))
                ))];
                self.tool_contents.insert(id.clone(), content.clone());
                vec![json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "status": "completed",
                    "content": content,
                })]
            }
            ServerEvent::SidePaneImages { session_id, images } if session_id == self.session_id => {
                self.map_images(images)
            }
            ServerEvent::SwarmStatus { members } => self.map_swarm_status(&members),
            // A peer client's prompt on a shared session is conversation
            // history: report it as a user message chunk so a multi-client
            // attach shows what the other side asked.
            ServerEvent::PeerUserMessage { content } => vec![json!({
                "sessionUpdate": "user_message_chunk",
                "content": {
                    "type": "text",
                    "text": content,
                }
            })],
            ServerEvent::Todos {
                session_id,
                payload,
                ..
            } if session_id == self.session_id => self.todos_plan_update(&payload),
            ServerEvent::Compaction { trigger, .. } => self.map_compaction(&trigger),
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
            ServerEvent::MemoryInjected {
                count,
                entries,
                display_prompt,
                prompt_chars,
                computed_age_ms,
                prompt,
            } => {
                if self.notices_enabled {
                    let mut description = format!(
                        "{count} relevant memories injected into context ({prompt_chars} chars, {computed_age_ms}ms old)"
                    );
                    if let Some(display) = display_prompt
                        && !display.is_empty()
                    {
                        description.push('\n');
                        description.push_str(&display);
                    }
                    let mut notice = json!({
                        "sessionUpdate": "notice",
                        "severity": "info",
                        "title": "Memory injected",
                        "description": description,
                    });
                    notice["_meta"] = json!({
                        "com.jcode/memoryInjection": {
                            "count": count,
                            "prompt_chars": prompt_chars,
                            "computed_age_ms": computed_age_ms,
                            "prompt": prompt,
                            "entries": entries.map(|list| json!(list)).unwrap_or(json!([])),
                        }
                    });
                    vec![notice]
                } else {
                    vec![agent_message_chunk(format!(
                        "\n[Jcode memory injected: {count} memories, {prompt_chars} chars]\n"
                    ))]
                }
            }
            ServerEvent::MemoryActivity { activity } => {
                let key = memory_state_key(&activity.state);
                if self.last_memory_state == Some(key) {
                    return Vec::new();
                }
                self.last_memory_state = Some(key);
                let label = memory_state_label(&activity.state);
                if self.notices_enabled {
                    vec![json!({
                        "sessionUpdate": "notice",
                        "severity": "info",
                        "title": "Memory activity",
                        "description": label,
                    })]
                } else if matches!(
                    activity.state,
                    MemoryStateSnapshot::Extracting { .. }
                        | MemoryStateSnapshot::Maintaining { .. }
                ) {
                    vec![agent_message_chunk(format!("\n[Jcode memory: {label}]\n"))]
                } else {
                    Vec::new()
                }
            }
            ServerEvent::KvCacheMiss {
                reason,
                harness_caused,
                missed_tokens,
                expected_tokens,
                read_tokens,
                documented_cause,
                message,
            } => {
                if self.notices_enabled {
                    let mut notice = json!({
                        "sessionUpdate": "notice",
                        "severity": "info",
                        "title": "KV cache miss",
                        "description": message,
                    });
                    notice["_meta"] = json!({
                        "com.jcode/kvCacheMiss": {
                            "reason": reason,
                            "harness_caused": harness_caused,
                            "missed_tokens": missed_tokens,
                            "expected_tokens": expected_tokens,
                            "read_tokens": read_tokens,
                            "documented_cause": documented_cause,
                        }
                    });
                    vec![notice]
                } else {
                    vec![agent_message_chunk(format!("\n[Jcode: {message}]\n"))]
                }
            }
            ServerEvent::Notification {
                from_session,
                from_name,
                notification_type,
                message,
            } => {
                let type_tag = match &notification_type {
                    NotificationType::Message { scope, .. } => {
                        format!("message:{}", scope.as_deref().unwrap_or(""))
                    }
                    NotificationType::FileConflict { .. } => "file_conflict".to_string(),
                    NotificationType::SharedContext { .. } => "shared_context".to_string(),
                };
                let identity = (
                    from_session.clone(),
                    from_name.clone(),
                    type_tag,
                    message.clone(),
                );
                if self.last_notification.as_ref() == Some(&identity) {
                    return Vec::new();
                }
                self.last_notification = Some(identity);
                if self.notices_enabled {
                    let title = match &notification_type {
                        NotificationType::Message { scope, .. } => match scope.as_deref() {
                            Some("background_task") => "Background task",
                            Some("background_activity") => "Background activity",
                            _ => from_name.as_deref().unwrap_or("Swarm message"),
                        },
                        NotificationType::FileConflict { .. } => "File conflict",
                        NotificationType::SharedContext { .. } => "Shared context",
                    };
                    let title = if title.is_empty() {
                        "Notification"
                    } else {
                        title
                    };
                    let mut notice = json!({
                        "sessionUpdate": "notice",
                        "severity": "info",
                        "title": title,
                        "description": notice_plain_description(&message, title),
                    });
                    // Background-task notices keep their plain-text
                    // description for hosts that only render that, and carry
                    // the structured id/state pair under `_meta` so capable
                    // hosts can act on the task without parsing prose.
                    if let NotificationType::Message {
                        scope: Some(scope), ..
                    } = &notification_type
                        && scope == "background_task"
                        && let Some(task) = background_task_meta(&message)
                    {
                        notice["_meta"] = task;
                    }
                    vec![notice]
                } else {
                    let title = super::notices::notification_title(
                        &from_session,
                        from_name.as_deref(),
                        &notification_type,
                    );
                    let body = super::notices::strip_repeated_heading(&message, &title);
                    vec![agent_message_chunk(if body.is_empty() {
                        format!("\n[Jcode: {title}]\n")
                    } else {
                        format!("\n[Jcode: {title}] {body}\n")
                    })]
                }
            }
            _ => Vec::new(),
        }
    }

    /// Map a daemon compaction report. The daemon emits one event after the
    /// compaction finished, but ACP models compactions as id-addressed
    /// timeline entities with an in-progress phase and a terminal status, so
    /// both updates are emitted back to back under one fresh id.
    ///
    /// Requires the client's `session.compaction` capability. Clients
    /// without it keep the previous behavior: a plain agent message in the
    /// extended profile, nothing otherwise.
    fn map_compaction(&mut self, trigger: &str) -> Vec<Value> {
        if !self.compaction_enabled {
            if self.profile.is_extended() {
                return vec![agent_message_chunk(format!(
                    "\n[Jcode compacted context: {trigger}]\n"
                ))];
            }
            return Vec::new();
        }
        // The sequence lives on the session-shared activity state, not on
        // this mapper: a fresh mapper per prompt would restart a per-mapper
        // counter and reuse ids across turns, overwriting earlier timeline
        // entries on the client.
        let sequence = self
            .activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_compaction_sequence();
        let compaction_id = format!("jcode-compaction-{}-{sequence}", self.session_id);
        vec![
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": compaction_id,
                "status": "in_progress",
            }),
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": compaction_id,
                "status": "completed",
                "summary": [{
                    "type": "text",
                    "text": format!("Context compacted ({trigger})."),
                }],
            }),
        ]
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
        let session_id = self.session_id.clone();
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
                    // Advertise what the client may do with this child:
                    // jcode cancels spawned workers through the swarm stop
                    // path, so `session/cancel` on the child id is honored.
                    "capabilities": { "cancel": {} },
                });
                if let Some(object) = update.as_object_mut() {
                    // Spawned workers inherit the parent session's root.
                    if let Some(cwd) = self.working_dir.clone() {
                        object.insert("cwd".to_string(), json!(cwd));
                    }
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

    /// Map a daemon todo snapshot payload to an ACP `plan` update. The payload
    /// carries `todos: [{content, status, priority, ...}]`; ACP plan entries
    /// accept pending/in_progress/completed, so cancelled todos are dropped the
    /// same way the TUI todo view drops them and any other status is clamped to
    /// `pending` to stay inside the closed enum.
    ///
    /// A client that advertised the unstable `plan` capability must never see
    /// the baseline `plan` update: its plan surface is the identified
    /// `plan_update`/`plan_removed` pair, so the same todo list is reported
    /// as one `items` plan with a stable plan id.
    fn todos_plan_update(&mut self, payload: &str) -> Vec<Value> {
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
                let priority = todo
                    .get("priority")
                    .and_then(Value::as_str)
                    .filter(|p| matches!(*p, "high" | "medium" | "low"))
                    .unwrap_or("medium");
                json!({
                    "content": todo.get("content").and_then(Value::as_str).unwrap_or(""),
                    "status": status,
                    "priority": priority,
                })
            })
            .collect();
        if self.plan_supported {
            vec![json!({
                "sessionUpdate": "plan_update",
                "plan": {
                    "type": "items",
                    "planId": "jcode-todo-plan",
                    "entries": entries,
                }
            })]
        } else {
            vec![json!({
                "sessionUpdate": "plan",
                "entries": entries,
            })]
        }
    }

    /// Forward tool-produced images (for example `read` on a PNG, or a
    /// provider-generated image) as native ACP image content. The daemon only
    /// carries the pixels on `side_pane_images`, so dropping that event leaves
    /// ACP clients with nothing but the tool's text.
    ///
    /// Images anchored to a known tool call extend that call's content. ACP
    /// `tool_call_update.content` replaces the collection, so the earlier text
    /// is resent alongside the image. Unanchored images become message chunks.
    /// Prompt images came from the client and are not echoed back.
    fn map_images(&mut self, images: Vec<crate::session::RenderedImage>) -> Vec<Value> {
        let mut updates = Vec::new();
        let mut touched_tools: Vec<String> = Vec::new();
        for image in images {
            if matches!(image.source, crate::session::RenderedImageSource::UserInput) {
                continue;
            }
            let block = json!({
                "type": "image",
                "data": image.data,
                "mimeType": image.media_type,
            });
            if let Some(crate::session::RenderedImageAnchor::ToolCall { id }) = image.anchor
                && let Some(content) = self.tool_contents.get_mut(&id)
            {
                content.push(json!({ "type": "content", "content": block }));
                if !touched_tools.contains(&id) {
                    touched_tools.push(id);
                }
            } else {
                updates.push(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": block,
                }));
            }
        }
        for id in touched_tools {
            if let Some(content) = self.tool_contents.get(&id) {
                updates.push(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "content": content,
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

/// ACP notice descriptions are plain text (session-notices RFD), while daemon
/// notifications carry markdown; drop the markers without losing content.
fn notice_plain_description(message: &str, title: &str) -> String {
    let text = strip_repeated_notice_heading(message, title);
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            out.push_str(line);
        } else {
            out.push_str(&strip_inline_markdown(line));
        }
        out.push('\n');
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

fn strip_inline_markdown(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    // Inline code is verbatim: emphasis and link markers inside it are text,
    // and only the backtick delimiters themselves are dropped.
    while let Some(open) = rest.find('`') {
        out.push_str(&strip_emphasis(&strip_links(&rest[..open])));
        let after = &rest[open + 1..];
        match after.find('`') {
            Some(close) => {
                out.push_str(&after[..close]);
                rest = &after[close + 1..];
            }
            None => rest = after,
        }
    }
    out.push_str(&strip_emphasis(&strip_links(rest)));
    out
}

fn strip_links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find("](").and_then(|close| {
            after[close + 2..]
                .find(')')
                .map(|end| (&after[..close], &after[close + 2 + end + 1..]))
        }) {
            Some((label, tail)) => {
                out.push_str(label);
                rest = tail;
            }
            None => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_emphasis(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    // Pairing, not literal dropping: `_word_` loses both underscores while
    // snake_case keeps its inner underscores as plain text.
    let mut open_underscore = false;
    let mut prev_alnum = false;
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                }
                prev_alnum = false;
            }
            '_' => {
                if chars.peek() == Some(&'_') {
                    chars.next();
                } else if open_underscore {
                    open_underscore = false;
                } else if !prev_alnum && chars.peek().is_some_and(|n| !n.is_whitespace()) {
                    open_underscore = true;
                } else {
                    out.push(c);
                }
                prev_alnum = false;
            }
            _ => {
                out.push(c);
                prev_alnum = c.is_alphanumeric();
            }
        }
    }
    out
}

/// The notice title already says what the message is; drop a first line that only
/// repeats it as bold markdown. Exact match keeps "Background task stalled" style.
fn strip_repeated_notice_heading<'a>(message: &'a str, title: &str) -> &'a str {
    let heading = format!("**{title}**");
    let Some(rest) = message.strip_prefix(&heading) else {
        return message;
    };
    let rest = rest.trim_start();
    if rest.is_empty() { message } else { rest }
}

/// Extract `{taskId, state}` from a background-task notification message.
/// The daemon renders `**Background task** `taskId` · `tool` · state · ...`,
/// so the first backticked token is the task id and the dot-separated third
/// segment is the terminal state. The state segment carries a display symbol
/// (`✓ completed`, `↻ superseded`, `✗ failed`); hosts get the plain name.
/// Only the completion header carries that state segment: progress, started,
/// and stalled notices share the same background_task scope but describe a
/// running task, and their parsed state would be a detail line (e.g. a
/// percentage), not a terminal state. Those headers are matched explicitly
/// and report `running` so a client never marks a live task finished.
/// Unparseable messages return None and the notice ships without `_meta`.
fn background_task_meta(message: &str) -> Option<Value> {
    let task_id = message.split('`').nth(1)?.trim();
    if task_id.is_empty() {
        return None;
    }
    const RUNNING_HEADERS: [&str; 4] = [
        "**Background task started**",
        "**Background task progress**",
        "**Background task stalled**",
        "**Background task elapsed review**",
    ];
    let first_line = message.lines().next().unwrap_or(message);
    let state = if RUNNING_HEADERS
        .iter()
        .any(|header| first_line.starts_with(header))
    {
        "running"
    } else {
        message
            .split('·')
            .nth(2)
            .map(str::trim)
            .map(strip_display_state_symbol)
            .unwrap_or("completed")
    };
    Some(json!({
        "com.jcode/backgroundTask": {
            "taskId": task_id,
            "state": state,
        }
    }))
}

/// Drop the display glyph the TUI renders in front of the state name so the
/// published metadata stays machine-readable.
fn strip_display_state_symbol(state: &str) -> &str {
    const SYMBOLS: [&str; 5] = ["✓ ", "✗ ", "↻ ", "⏸ ", "● "];
    SYMBOLS
        .iter()
        .find_map(|symbol| state.strip_prefix(symbol))
        .unwrap_or(state)
}

fn tool_text_content(text: &str) -> Value {
    json!({
        "type": "content",
        "content": {
            "type": "text",
            "text": text,
        }
    })
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod image_tests;

#[cfg(test)]
#[path = "event_mapper_compaction_tests.rs"]
mod compaction_tests;
