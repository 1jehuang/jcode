//! Provider receipts are evidence of execution, even on error. Persist each
//! matched tool round before polling for more input, errors or rollbacks.
use super::*;
use crate::network_retry::INFERENCE_NO_REPLAY;
use anyhow::Context;

pub(super) type Receipts = std::collections::HashMap<String, (String, bool)>;

impl App {
    pub(super) fn checkpoint_uncertain_callback(
        &mut self,
        id: String,
        name: String,
        input: serde_json::Value,
        error: &mut anyhow::Error,
    ) -> Result<()> {
        let (_, blocks) = crate::agent::tool_error_result(&id, error);
        let call = ContentBlock::ToolUse {
            id,
            name,
            input,
            thought_signature: None,
        };
        for (role, content) in [(Role::Assistant, vec![call]), (Role::User, blocks)] {
            let message = Message {
                role: role.clone(),
                content: content.into(),
                timestamp: Some(chrono::Utc::now()),
                tool_duration_ms: None,
            };
            self.session.add_message(role, message.content.clone());
            self.add_provider_message(message);
        }
        self.session.save().context(INFERENCE_NO_REPLAY)?;
        Ok(())
    }

    pub(super) fn checkpoint_inline_receipts(
        &mut self,
        text: &mut String,
        calls: &mut Vec<ToolCall>,
        results: &mut Receipts,
    ) -> Result<bool> {
        if results.is_empty() {
            return Ok(false);
        }
        crate::network_retry::validate_tool_call_ids(calls)?;
        let completed: Vec<_> = calls
            .iter()
            .filter(|tc| results.contains_key(&tc.id))
            .cloned()
            .collect();
        let Some((assistant, user)) = crate::agent::take_relayed_round(text, calls, results) else {
            return Ok(false);
        };
        self.add_provider_message(Message {
            role: Role::Assistant,
            content: assistant.clone().into(),
            timestamp: Some(chrono::Utc::now()),
            tool_duration_ms: None,
        });
        let message_id = self.session.add_message(Role::Assistant, assistant);
        self.add_provider_message(Message {
            role: Role::User,
            content: user.clone().into(),
            timestamp: Some(chrono::Utc::now()),
            tool_duration_ms: None,
        });
        for (tc, block) in completed.iter().zip(&user) {
            let ContentBlock::ToolResult {
                content, is_error, ..
            } = block
            else {
                continue;
            };
            let failed = is_error.unwrap_or(false);
            self.tool_result_ids.insert(tc.id.clone());
            self.observe_tool_call(tc);
            Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                session_id: self.session.id.clone(),
                message_id: message_id.clone(),
                tool_call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                status: if failed {
                    ToolStatus::Error
                } else {
                    ToolStatus::Completed
                },
                intent: tc.intent.clone(),
                title: None,
            }));
            let display = if failed
                && !["Error:", "error:", "Failed:"]
                    .iter()
                    .any(|prefix| content.starts_with(prefix))
            {
                format!("Error: {content}")
            } else {
                content.clone()
            };
            self.replace_latest_tool_display_message(&tc.id, None, display);
            if let Some(seconds) = DisplayMessage::tool_duration_from_output(content) {
                self.set_latest_tool_duration(&tc.id, seconds);
            }
            self.observe_tool_result(tc, content, failed, None);
            self.note_tool_completed(tc, failed);
            self.note_todo_gate_result(tc, content, failed);
        }
        self.session.add_message(Role::User, user);
        self.session.save().context(INFERENCE_NO_REPLAY)?;
        Ok(true)
    }
}

/// Reserve a place for the result *before* invoking the registry. A full or
/// disconnected bridge is not a reason to perform an unacknowledgeable effect.
pub(super) async fn execute_native(
    registry: Registry,
    sender: crate::provider::NativeToolResultSender,
    ctx: ToolContext,
    tool_name: String,
    input: serde_json::Value,
) -> Result<()> {
    let permit = sender.try_reserve().context(INFERENCE_NO_REPLAY)?;
    let request_id = ctx.tool_call_id.clone();
    let result = if !input.is_object() || tool_name.trim().is_empty() {
        crate::provider::NativeToolResult::error(
            request_id,
            "Invalid native tool request".to_string(),
        )
    } else {
        let result = tokio::select! {
            biased;
            _ = sender.closed() => anyhow::bail!("{INFERENCE_NO_REPLAY}: native tool receiver closed"),
            output = registry.execute(&tool_name, input, ctx) => output,
        };
        crate::telemetry::record_tool_call();
        match result {
            Ok(output) => crate::provider::NativeToolResult::success(request_id, output.output),
            Err(error) => {
                crate::telemetry::record_tool_failure();
                if error.is::<crate::tool::remote_exec::UnknownToolOutcome>() {
                    return Err(error);
                }
                crate::provider::NativeToolResult::error(request_id, error.to_string())
            }
        }
    };
    if sender.is_closed() {
        anyhow::bail!("{INFERENCE_NO_REPLAY}: native result receiver closed during tool execution");
    }
    permit.send(result);
    Ok(())
}
