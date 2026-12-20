//! Replay boundaries for one inline inference. Transport errors, streamed errors
//! and premature EOF must all pass the same policy before another submission.
use super::*;
use crate::network_retry::{self, INFERENCE_NO_REPLAY, NetworkRecoveryOutcome};

pub(super) struct Attempt {
    pub(super) provider_owned: bool,
    relay: bool,
    sdk: bool,
    committed: bool,
    ended: bool,
    incomplete: bool,
    display_start: usize,
    uncommitted_text_start: usize,
    draft_ids: HashSet<String>,
}

impl Attempt {
    pub(super) fn new(provider: &dyn Provider, display_start: usize) -> Self {
        Self {
            provider_owned: provider.owns_agent_loop() || provider.relays_remote_agent_activity(),
            relay: provider.relays_remote_agent_activity(),
            sdk: provider.handles_tools_internally(),
            committed: false,
            ended: false,
            incomplete: false,
            display_start,
            uncommitted_text_start: display_start,
            draft_ids: HashSet::new(),
        }
    }

    pub(super) fn accept(
        &mut self,
        item: Option<Result<StreamEvent>>,
        executed: &mut HashSet<String>,
    ) -> Result<Option<StreamEvent>> {
        let Some(item) = item else {
            if self.ended {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Stream ended before the model response completed (missing MessageEnd)",
            )
            .into());
        };
        let event = match item? {
            StreamEvent::Error {
                message,
                retry_after_secs,
            } => {
                return Err(crate::agent::StreamError::new(message, retry_after_secs).into());
            }
            event => event,
        };
        self.committed |= network_retry::stream_event_commits_work(&event);
        match &event {
            StreamEvent::ToolUseEnd
            | StreamEvent::ToolUseEndFor { .. }
            | StreamEvent::ToolInputDelta(_)
            | StreamEvent::ToolInputDeltaFor { .. }
                if self.ended =>
            {
                anyhow::bail!("{INFERENCE_NO_REPLAY}: tool draft continued after MessageEnd");
            }
            StreamEvent::RetryRollback { .. } => {
                // Only a relay can span multiple independent inferences. Its
                // completed tool rounds have already been checkpointed.
                if self.ended || (!self.relay && self.committed) {
                    anyhow::bail!("{INFERENCE_NO_REPLAY}: rejected rollback after execution");
                }
            }
            StreamEvent::MessageEnd { stop_reason } => {
                self.ended = true;
                self.incomplete |=
                    jcode_provider_core::is_guardrail_stop_reason(stop_reason.as_deref())
                        || stop_reason.as_deref().is_some_and(|reason| {
                            let reason = reason.to_ascii_lowercase();
                            [
                                "max_tokens",
                                "max_output_tokens",
                                "length",
                                "trunc",
                                "incomplete",
                                "cancel",
                                "error",
                            ]
                            .iter()
                            .any(|marker| reason.contains(marker))
                        });
            }
            StreamEvent::ToolUseStart { id, .. } => {
                if self.ended
                    || id.trim().is_empty()
                    || executed.contains(id)
                    || !self.draft_ids.insert(id.clone())
                {
                    anyhow::bail!(
                        "{INFERENCE_NO_REPLAY}: invalid, late or duplicate tool call id {id:?}"
                    );
                }
            }
            StreamEvent::ToolResult { tool_use_id, .. } => {
                if tool_use_id.trim().is_empty() || !executed.insert(tool_use_id.clone()) {
                    anyhow::bail!(
                        "{INFERENCE_NO_REPLAY}: invalid or duplicate tool result id {tool_use_id:?}"
                    );
                }
                self.draft_ids.remove(tool_use_id);
            }
            StreamEvent::NativeToolCall { request_id, .. } => {
                if self.provider_owned
                    || self.ended
                    || self.draft_ids.contains(request_id)
                    || !executed.insert(request_id.clone())
                {
                    anyhow::bail!(
                        "{INFERENCE_NO_REPLAY}: unexpected or duplicate native tool call {request_id:?}"
                    );
                }
            }
            _ => {}
        }
        Ok(Some(event))
    }

    pub(super) fn recovery(&self, error: anyhow::Error) -> Result<Recovery> {
        if network_retry::hosted_turn_stop(&format!("{error:#}")).is_some() {
            return Err(error);
        }
        if self.provider_owned || self.sdk || self.committed || self.ended {
            return Err(error.context(INFERENCE_NO_REPLAY));
        }
        if error
            .downcast_ref::<crate::agent::StreamError>()
            .is_some_and(|e| e.retry_after_secs.is_some())
        {
            return Err(error);
        }
        let offline_only = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof);
        if !offline_only && network_retry::classify_network_interruption(error.as_ref()).is_none() {
            return Err(error);
        }
        Ok(Recovery {
            error,
            offline_only,
        })
    }

    /// Only unreceipted calls from a complete, valid inference may be run.
    /// Validate the entire batch before allowing the first side effect.
    pub(super) fn prepare_calls(
        &self,
        calls: &mut Vec<ToolCall>,
        pending: &PendingStreamingTools,
        executed: &mut HashSet<String>,
    ) -> Result<()> {
        network_retry::validate_tool_call_ids(calls)?;
        calls.retain(|call| {
            !self.provider_owned
                && (!self.sdk || crate::agent::JCODE_NATIVE_TOOLS.contains(&call.name.as_str()))
        });
        if !self.ended || !pending.is_empty() || (self.incomplete && !calls.is_empty()) {
            anyhow::bail!(
                "{INFERENCE_NO_REPLAY}: incomplete tool stream, skipping local execution"
            );
        }
        for call in calls.iter() {
            if executed.contains(&call.id) {
                anyhow::bail!(
                    "{INFERENCE_NO_REPLAY}: duplicate tool call id {:?}",
                    call.id
                );
            }
            if let Some(error) = call.validation_error() {
                anyhow::bail!("{INFERENCE_NO_REPLAY}: {error}");
            }
        }
        executed.extend(calls.iter().map(|call| call.id.clone()));
        Ok(())
    }

    pub(super) fn checkpoint(&mut self, app: &App) {
        self.uncommitted_text_start = app.display_messages.len();
    }

    pub(super) fn discard_drafts(&mut self, app: &mut App, discard_text: bool) {
        // Unexecuted tool cards can precede another tool's receipt. Only the
        // receipt (not its siblings) is durable when a relay rolls back.
        for index in (self.display_start..app.display_messages.len()).rev() {
            let row = &app.display_messages[index];
            let text = index >= self.uncommitted_text_start
                && (row.role == "assistant"
                    || super::super::state_ui_messages::is_attempt_provider_native_row(row));
            if (discard_text && text)
                || row
                    .tool_data
                    .as_ref()
                    .is_some_and(|tool| self.draft_ids.contains(&tool.id))
            {
                app.remove_display_message(index);
            }
        }
        self.draft_ids.clear();
        self.display_start = app.display_messages.len();
        self.checkpoint(app);
    }

    pub(super) fn rollback(&mut self, app: &mut App) {
        // Inline fences differ from remote ones. Keep the common buffer reset
        // but use the request-specific boundaries for transcript removal.
        app.attempt_committed_assistant_messages = 0;
        app.rollback_streaming_attempt();
        self.discard_drafts(app, true);
    }
}

pub(super) struct Recovery {
    pub(super) offline_only: bool,
    error: anyhow::Error,
}

impl Recovery {
    pub(super) fn retry(self, outcome: NetworkRecoveryOutcome) -> Result<Option<(u32, u32)>> {
        match outcome {
            NetworkRecoveryOutcome::RestoredAfterOffline => Ok(Some((1, 1))),
            NetworkRecoveryOutcome::RetryingWhileOnline { attempt, max } => {
                Ok(Some((attempt, max)))
            }
            NetworkRecoveryOutcome::Cancelled => Ok(None),
            NetworkRecoveryOutcome::OnlineRetryBudgetExhausted { .. } => Err(self.error),
        }
    }
}
