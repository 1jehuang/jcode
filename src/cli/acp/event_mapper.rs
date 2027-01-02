use super::*;

impl EventMapper {
    pub(super) fn new(session_id: String, profile: AcpProfile) -> Self {
        Self {
            session_id,
            profile,
            client: AcpClientCapabilities::default(),
            activity: Arc::default(),
            current_tool_id: None,
            tool_inputs: HashMap::new(),
            tool_contents: HashMap::new(),
        }
    }

    pub(super) fn map_event(&mut self, event: ServerEvent) -> Vec<Value> {
        match super::super::commands::unwrap_turn_event(event) {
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
                let title = tool_intent(&raw_input).map(str::to_owned);
                let mut update = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool_id,
                    "rawInput": raw_input,
                });
                if let Some(title) = title {
                    update["title"] = json!(title);
                }
                vec![update]
            }
            ServerEvent::ToolExec { id, name } => {
                self.current_tool_id = Some(id.clone());
                let raw_input = self
                    .tool_inputs
                    .get(&id)
                    .and_then(|input| parse_json_object(input));
                let mut update = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": title_for_input(&name, raw_input.as_ref()),
                    "kind": tool_kind(&name),
                    "status": "in_progress",
                });
                if let Some(raw_input) = raw_input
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
                let content = vec![tool_text_content(&output)];
                self.tool_contents.insert(id.clone(), content.clone());
                let raw_input = self
                    .tool_inputs
                    .get(&id)
                    .and_then(|input| parse_json_object(input));
                vec![json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": title_for_input(&name, raw_input.as_ref()),
                    "kind": tool_kind(&name),
                    "status": if error.is_some() { "failed" } else { "completed" },
                    "content": content,
                    "rawOutput": {
                        "output": output,
                        "error": error,
                    }
                })]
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
            ServerEvent::ReasoningDelta { text } => vec![json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": {
                    "type": "text",
                    "text": text,
                }
            })],
            ServerEvent::Todos {
                session_id,
                payload,
                ..
            } if session_id == self.session_id => plan_update(&payload).into_iter().collect(),
            ServerEvent::Notification {
                from_session,
                from_name,
                notification_type,
                message,
            } => self.map_notification(
                &from_session,
                from_name.as_deref(),
                &notification_type,
                &message,
            ),
            _ => Vec::new(),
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

fn tool_text_content(text: &str) -> Value {
    json!({
        "type": "content",
        "content": {
            "type": "text",
            "text": text,
        }
    })
}

fn tool_intent(raw_input: &Value) -> Option<&str> {
    raw_input
        .get("intent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|intent| !intent.is_empty())
}

fn title_for_input(name: &str, raw_input: Option<&Value>) -> String {
    raw_input
        .and_then(tool_intent)
        .map(str::to_owned)
        .unwrap_or_else(|| tool_title(name))
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod image_tests;
