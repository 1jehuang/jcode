//! Collect one streamed turn, keeping the latest provider usage snapshot.

use super::*;

impl JcodeClient {
    /// Send a message and collect the assistant reply until the turn ends.
    ///
    /// The convenience path for scripts: one call in, the text and tool calls
    /// of one turn out. Streaming consumers should use `events()` instead.
    pub fn run(&self, session_id: &str, content: &str, options: RunOptions) -> Result<TurnResult> {
        let stream = self.events(Some(session_id));
        self.send_message(
            session_id,
            content,
            options.images,
            Some(Duration::from_secs(10)),
        )?;
        let mut result = TurnResult::default();
        let mut text_stream = TextCollector::default();
        let mut tool_output = HashMap::<String, String>::new();
        while let Some(event) = stream.next() {
            if let Some(on_event) = &options.on_event {
                on_event(&event);
            }
            match event {
                ApiEvent::TextDelta {
                    text, message_id, ..
                } => {
                    text_stream.message(message_id).0.text.push_str(&text);
                }
                ApiEvent::TextReplace {
                    text, message_id, ..
                } => {
                    text_stream.message(message_id).0.text = text;
                }
                ApiEvent::TextDone { message_id, .. } => {
                    if let Some(index) = text_stream.index(&message_id) {
                        text_stream.parts[index].1 = true;
                    }
                }
                ApiEvent::ReasoningDelta { text, .. } => result.reasoning.push_str(&text),
                ApiEvent::ToolOutputDelta { call_id, delta, .. } => {
                    tool_output.entry(call_id).or_default().push_str(&delta);
                }
                ApiEvent::ToolDone {
                    call_id,
                    name,
                    output,
                    error,
                    ..
                } => result.tool_calls.push(ToolCall {
                    output: match tool_output.remove(&call_id) {
                        Some(prefix) => prefix + &output,
                        None => output,
                    },
                    call_id,
                    name,
                    error,
                }),
                ApiEvent::TokenUsage {
                    input,
                    output,
                    prompt_tokens,
                    cache_read_input,
                    cache_creation_input,
                    cache_write_ttls,
                    pricing,
                    effective_budget,
                    ..
                } => {
                    result.usage = Some(Usage {
                        input,
                        output,
                        prompt_tokens,
                        cache_read_input,
                        cache_creation_input,
                        cache_write_ttls,
                        pricing,
                        effective_budget,
                    })
                }
                ApiEvent::PermissionRequest { request_id, .. } if options.auto_approve => {
                    self.respond_to_permission(session_id, &request_id, PermissionDecision::Allow)?;
                }
                ApiEvent::TurnStopped {
                    reason, message, ..
                } => {
                    result.stop_reason = Some(reason);
                    result.stop_message = Some(message);
                }
                ApiEvent::TurnDone { .. } => {
                    text_stream.finish(&mut result);
                    return Ok(result);
                }
                ApiEvent::Error { code, message } => {
                    return Err(Error::new(ErrorKind::Harness(code), message));
                }
                _ => {}
            }
        }
        Err(self.disconnect_error())
    }
}

#[derive(Default)]
struct TextCollector {
    parts: Vec<(AssistantTextMessage, bool)>,
}

impl TextCollector {
    fn index(&self, id: &Option<String>) -> Option<usize> {
        self.parts
            .iter()
            .rposition(|(part, done)| &part.message_id == id && (id.is_some() || !done))
    }

    fn message(&mut self, id: Option<String>) -> &mut (AssistantTextMessage, bool) {
        let index = self.index(&id).unwrap_or_else(|| {
            self.parts.push((
                AssistantTextMessage {
                    message_id: id,
                    text: String::new(),
                },
                false,
            ));
            self.parts.len() - 1
        });
        &mut self.parts[index]
    }

    fn finish(self, result: &mut TurnResult) {
        result.text = self
            .parts
            .iter()
            .map(|(part, _)| part.text.as_str())
            .collect();
        result.messages = self
            .parts
            .into_iter()
            .filter_map(|(part, done)| (done && !part.text.is_empty()).then_some(part))
            .collect();
        result.final_text = result
            .messages
            .last()
            .map(|part| part.text.clone())
            .unwrap_or_else(|| result.text.clone());
    }
}
