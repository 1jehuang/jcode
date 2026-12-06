use super::*;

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
    pub(super) fn new(session_id: String, profile: AcpProfile, notices_enabled: bool) -> Self {
        Self {
            _session_id: session_id,
            profile,
            notices_enabled,
            last_memory_state: None,
            last_notification: None,
            current_tool_id: None,
            tool_inputs: HashMap::new(),
        }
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
            ServerEvent::TextReplace { text } => vec![agent_message_chunk(text)],
            // ACP chunks cannot retract prior output. Surface the corrected
            // source links rather than silently discarding provider metadata.
            ServerEvent::TextSuffixReplace { new_text, .. } => {
                vec![agent_message_chunk(format!("\n{new_text}"))]
            }
            ServerEvent::ToolStart { id, name } => {
                self.current_tool_id = Some(id.clone());
                self.tool_inputs.entry(id.clone()).or_default();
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
            } => vec![json!({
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
            })],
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
            ServerEvent::MemoryInjected {
                count,
                display_prompt,
                prompt_chars,
                computed_age_ms,
                ..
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
                    vec![json!({
                        "sessionUpdate": "notice",
                        "severity": "info",
                        "title": "Memory injected",
                        "description": description,
                    })]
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
            ServerEvent::Notification {
                from_session: _,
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
                let identity = (from_name.clone(), Some(type_tag), message.clone());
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
                    vec![json!({
                        "sessionUpdate": "notice",
                        "severity": "info",
                        "title": title,
                        "description": notice_plain_description(&message, title),
                    })]
                } else {
                    vec![agent_message_chunk(format!("\n[Jcode: {message}]\n"))]
                }
            }
            _ => Vec::new(),
        }
    }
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
