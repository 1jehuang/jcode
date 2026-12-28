//! Provider receipts are evidence of execution, even on error. Persist each
//! matched tool round before polling for more input, errors or rollbacks.
use super::*;
use crate::network_retry::INFERENCE_NO_REPLAY;
use anyhow::Context;
use jcode_provider_core::SimpleCompletionUsage;

pub(super) type Receipts = std::collections::HashMap<String, (String, bool)>;

/// Retries share the same dispatch identity and last accepted prompt. Do not
/// look up a later model, clone cache signatures, or undo a compaction.
pub(super) struct InlineRequest {
    pub(super) provider: String,
    model: String,
    pub(super) response_only: bool,
    generation: u64,
    input: u64,
    read: Option<u64>,
    write: Option<u64>,
    stale: bool,
    warned: bool,
}

impl InlineRequest {
    pub(super) fn capture(app: &App) -> Self {
        Self {
            provider: app.provider.name().to_owned(),
            model: app.provider.model(),
            response_only: app.provider.relays_remote_agent_activity(),
            generation: app.kv_cache.cache_generation,
            input: app.streaming.streaming_input_tokens,
            read: app.streaming.streaming_cache_read_tokens,
            write: app.streaming.streaming_cache_creation_tokens,
            stale: app.streaming.streaming_context_stale,
            warned: app.context_warning_shown,
        }
    }

    pub(super) fn new_usage(&self) -> SimpleCompletionUsage {
        SimpleCompletionUsage {
            request_provider: Some(self.provider.clone()),
            requested_model: Some(self.model.clone()),
            ..Default::default()
        }
    }

    fn restore(&self, app: &mut App) {
        app.cost.remote_call.prompt_tokens = None;
        app.streaming.streaming_usage_call_reset_pending = true;
        if app.kv_cache.cache_generation == self.generation {
            app.streaming.streaming_input_tokens = self.input;
            app.streaming.streaming_cache_read_tokens = self.read;
            app.streaming.streaming_cache_creation_tokens = self.write;
            app.streaming.streaming_context_stale = self.stale;
            app.context_warning_shown = self.warned;
        } else {
            app.withdraw_stream_prompt();
        }
    }
}

impl App {
    /// A relay is a client of the agent that already reported each response.
    /// A failed dispatch without any evidence is not an accepted silent call.
    pub(super) async fn finish_inline_attempt(
        &mut self,
        usage: SimpleCompletionUsage,
        accepted: bool,
        request: &InlineRequest,
        elapsed: Duration,
    ) -> Option<crate::session::StoredTokenUsage> {
        let response_only = request.response_only;
        let observed = !usage.is_empty() || self.cost.remote_call.pricing.is_some();
        self.cost.remote_call.response_only = response_only && (accepted || observed);
        // A compaction can replace the transcript while this request is in
        // flight. Its counters are still real, but no longer describe context.
        let current = request.generation == self.kv_cache.cache_generation;
        self.settle_local_call(&usage, accepted);
        if !current {
            self.withdraw_stream_prompt();
        }
        if !accepted && !observed {
            self.streaming.streaming_tps_incomplete |= self.cost.remote_call.tps_timed;
            return None;
        }
        let call = &self.cost.remote_call;
        // Partial history must not turn wire placeholders into a priced row.
        // An independent local receipt is visible in the live cost above.
        let pricing = if call.partial() {
            Some(crate::protocol::UsagePricingStatus::Partial)
        } else {
            call.pricing
        };
        let stored = crate::session::stored_token_usage(
            &usage,
            call.prompt_tokens,
            elapsed,
            pricing,
            response_only,
        );
        if accepted {
            if usage.is_empty() {
                self.broadcast_stream_usage();
            }
            self.update_compaction_usage_from_stream().await;
            if let Some(prompt) = self.current_stream_context_tokens() {
                let limit = match usize::try_from(self.context_limit) {
                    Ok(limit) => Some(limit),
                    Err(_) => {
                        crate::logging::warn(
                            "Context limit exceeds platform width, omitting it from the resume preview",
                        );
                        None
                    }
                };
                crate::session_telemetry::save_context(
                    &self.session,
                    prompt,
                    limit,
                    &request.provider,
                    self.provider.active_resolved_credential(),
                    self.provider.serving_oauth_account_label(),
                );
            } else {
                crate::session_telemetry::clear_context(&self.session.id);
            }
        } else {
            request.restore(self);
        }
        if response_only {
            crate::telemetry::ProviderUsage::from(usage.counters()).record_mirrored_session();
        } else {
            crate::telemetry::record_simple_completion_usage(
                Some(&self.session.id),
                &request.provider,
                &request.model,
                crate::telemetry::UsageSource::Agent,
                usage,
            );
        }
        stored
    }

    pub(super) fn checkpoint_uncertain_callback(
        &mut self,
        id: String,
        name: String,
        input: serde_json::Value,
        error: &mut anyhow::Error,
    ) -> Result<()> {
        let (_, blocks) = crate::agent::tool_error_result(&self.session.id, &id, error);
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
        let Some((assistant, user)) = crate::agent::take_relayed_round(
            &self.session.id,
            text,
            calls,
            results,
            |call, output| {
                output.images = self.provider.take_relayed_tool_images(call, &output.output);
            },
        ) else {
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
        let receipts = user
            .iter()
            .filter(|b| matches!(b, ContentBlock::ToolResult { .. }));
        for (tc, block) in completed.iter().zip(receipts) {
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
