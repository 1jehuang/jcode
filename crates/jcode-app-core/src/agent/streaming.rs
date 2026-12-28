use super::STREAM_KEEPALIVE_PONG_ID;
use super::{Agent, Role, StreamError, StreamEvent, ToolCall};
use crate::network_retry::INFERENCE_NO_REPLAY;
use crate::protocol::ServerEvent;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{self, MissedTickBehavior};

#[derive(Default)]
pub(super) struct ToolReceipts {
    native: crate::network_retry::NativeToolRequests,
    claimed: std::collections::HashSet<String>,
}

impl ToolReceipts {
    pub(super) fn for_turn() -> Self {
        Self {
            claimed: jcode_serverless::gateway::handoff::take_claims(),
            ..Default::default()
        }
    }

    pub(super) fn claimed(&self) -> &std::collections::HashSet<String> {
        &self.claimed
    }

    /// SDK errors are receipts too. They are never permission to run the same
    /// action locally, even if the provider supplies another start frame.
    pub(super) fn observe(&mut self, event: &StreamEvent, ended: bool) -> anyhow::Result<()> {
        match event {
            StreamEvent::ToolInputDelta(_)
            | StreamEvent::ToolInputDeltaFor { .. }
            | StreamEvent::ToolUseEnd
            | StreamEvent::ToolUseEndFor { .. }
            | StreamEvent::RetryRollback { .. }
                if ended =>
            {
                anyhow::bail!("{INFERENCE_NO_REPLAY}: draft continued after message completion")
            }
            StreamEvent::ToolUseStart { id, .. } => anyhow::ensure!(
                !ended && !id.trim().is_empty() && !self.claimed.contains(id),
                "{INFERENCE_NO_REPLAY}: late, empty or previously executed tool ID"
            ),
            StreamEvent::NativeToolCall { request_id: id, .. } => anyhow::ensure!(
                !ended && !id.trim().is_empty() && self.claimed.insert(id.clone()),
                "{INFERENCE_NO_REPLAY}: late, empty or duplicate native tool call"
            ),
            // SessionId and MessageEnd may precede an SDK tool receipt.
            StreamEvent::ToolResult {
                tool_use_id: id, ..
            } => anyhow::ensure!(
                !id.trim().is_empty() && self.claimed.insert(id.clone()),
                "{INFERENCE_NO_REPLAY}: empty or duplicate tool receipt"
            ),
            _ => {}
        }
        Ok(())
    }

    pub(super) fn finish_attempt(
        &mut self,
        provider: &dyn crate::provider::Provider,
        calls: &mut Vec<ToolCall>,
        ended: bool,
        incomplete: bool,
        stop_reason: Option<&str>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            ended,
            "{INFERENCE_NO_REPLAY}: stream ended before message completion"
        );
        crate::network_retry::validate_tool_call_ids(calls)?;
        // An agent may relay unmatched display-only tool rows. They are never
        // instructions for the outer loop or part of its next prompt.
        if provider.owns_agent_loop() || provider.relays_remote_agent_activity() {
            calls.clear();
            return Ok(());
        }
        if provider.handles_tools_internally() {
            calls.retain(|tc| super::JCODE_NATIVE_TOOLS.contains(&tc.name.as_str()));
        }
        if stop_reason.is_some_and(Agent::should_continue_after_stop_reason) {
            // A truncated batch is a draft, even when some siblings parsed.
            // The normal bounded continuation resumes without executing it.
            calls.clear();
            return Ok(());
        }
        anyhow::ensure!(
            !incomplete,
            "{INFERENCE_NO_REPLAY}: unfinished tool call at message completion"
        );
        if !calls.is_empty() {
            anyhow::ensure!(
                !Agent::is_guardrail_stop_reason(stop_reason)
                    && !stop_reason.is_some_and(|reason| {
                        let reason = reason.to_ascii_lowercase();
                        reason.contains("cancel") || reason.contains("error")
                    }),
                "{INFERENCE_NO_REPLAY}: tool calls in a stopped response"
            );
        }
        // A malformed call is never executed and may legitimately be repaired.
        for tc in calls.iter().filter(|tc| tc.validation_error().is_none()) {
            anyhow::ensure!(
                self.claimed.insert(tc.id.clone()),
                "{INFERENCE_NO_REPLAY}: tool call already has a receipt"
            );
        }
        Ok(())
    }
}

impl Agent {
    pub(super) async fn run_native_callback(
        &mut self,
        receipts: &mut ToolReceipts,
        request_id: String,
        tool_name: String,
        input: serde_json::Value,
    ) -> anyhow::Result<()> {
        use super::turn_streaming_mpsc::{execute_with_background, requires_receipt};
        use super::{NativeToolResult, ToolContext, ToolExecutionMode};
        use crate::tool::remote_exec::UnknownToolOutcome;
        use anyhow::Context;
        anyhow::ensure!(
            !self.provider.owns_agent_loop(),
            "{INFERENCE_NO_REPLAY}: unexpected native tool request from an agent"
        );
        let sender = receipts
            .native
            .claim(&request_id, self.provider.native_result_sender())?;
        // Do not execute if the provider cannot receive even one more result.
        let permit = sender.try_reserve().context(INFERENCE_NO_REPLAY)?;
        // Successful native callbacks need not leave a ToolUse in history.
        self.auto_poke_guard = Default::default();
        let result = if !input.is_object() || tool_name.trim().is_empty() {
            NativeToolResult::error(request_id, "Invalid native tool request".into())
        } else if let Err(error) = self.validate_tool_allowed(&tool_name) {
            NativeToolResult::error(request_id, error.to_string())
        } else {
            let ctx = ToolContext {
                session_id: self.session.id.clone(),
                message_id: self.session.id.clone(),
                tool_call_id: request_id.clone(),
                working_dir: self.working_dir().map(std::path::PathBuf::from),
                stdin_request_tx: self.stdin_request_tx.clone(),
                graceful_shutdown_signal: Some(self.graceful_shutdown.clone()),
                execution_mode: ToolExecutionMode::AgentTurn,
            };
            let needs_receipt = requires_receipt(&ctx.session_id, &tool_name);
            let work = execute_with_background(
                self.registry.clone(),
                tool_name.clone(),
                input.clone(),
                ctx,
                self.soft_interrupt_queue(),
            );
            let output = tokio::select! {
                biased;
                _ = self.graceful_shutdown.notified() => anyhow::bail!("{INFERENCE_NO_REPLAY}: native tool cancelled"),
                // Never start on a closed channel. Once started, a ready tool
                // result (including a typed loss) takes precedence over close.
                output = async {
                    if sender.is_closed() {
                        return None;
                    }
                    crate::telemetry::record_tool_call();
                    Some(work.await)
                } => output,
                _ = sender.closed() => needs_receipt.then(|| {
                    Err(UnknownToolOutcome::new(
                        "The native callback closed before the tool returned a receipt."
                    ).into())
                }),
            };
            let Some(output) = output else {
                anyhow::bail!("{INFERENCE_NO_REPLAY}: native tool receiver closed")
            };
            match output {
                Ok(output) => NativeToolResult::success(request_id, output.output),
                Err(mut error) => {
                    crate::telemetry::record_tool_failure();
                    if error.is::<UnknownToolOutcome>() {
                        jcode_serverless::gateway::handoff::uncertain();
                        let (message, blocks) =
                            super::tool_error_result(&self.session.id, &request_id, &mut error);
                        // A live callback owns the next model step. If it is gone
                        // there is nowhere to send the result, and restarting
                        // that inference could replay the original command.
                        if self.can_report_lost_receipt() && !sender.is_closed() {
                            permit.send(NativeToolResult::error(request_id, message));
                            return Ok(());
                        }
                        self.add_message(
                            Role::Assistant,
                            vec![super::ContentBlock::ToolUse {
                                id: request_id,
                                name: tool_name,
                                input,
                                thought_signature: None,
                            }],
                        );
                        self.add_message(Role::User, blocks);
                        self.checkpoint_stopped_tools()?;
                        return Err(error);
                    }
                    NativeToolResult::error(request_id, error.to_string())
                }
            }
        };
        anyhow::ensure!(
            !sender.is_closed(),
            "{INFERENCE_NO_REPLAY}: native result receiver closed"
        );
        permit.send(result);
        Ok(())
    }

    fn can_report_lost_receipt(&self) -> bool {
        crate::tool::remote_exec::reserved_worker_scope(&self.session.id)
            && !self.is_graceful_shutdown()
    }

    /// The failed result is already in history. End the *round*, not the
    /// hosted turn: let the model inspect the original workspace before it
    /// decides what to do next. Later calls were planned without this result.
    pub(super) fn finish_uncertain_round(
        &mut self,
        error: anyhow::Error,
        remaining: &[ToolCall],
        events: Option<&crate::stream_batching::BatchingSender>,
    ) -> anyhow::Result<()> {
        jcode_serverless::gateway::handoff::uncertain();
        if !self.can_report_lost_receipt() {
            self.checkpoint_stopped_tools()?;
            return Err(error);
        }
        const SKIPPED: &str = "Skipped: not run because an earlier tool's outcome is unknown. Check its effects before continuing dependent work.";
        for call in remaining {
            if let Some(tx) = events
                && tx
                    .send(ServerEvent::ToolDone {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        output: SKIPPED.into(),
                        error: Some(SKIPPED.into()),
                    })
                    .is_err()
            {
                crate::logging::debug("Viewer closed before skipped tool notification");
            }
            self.add_message(
                Role::User,
                vec![super::ContentBlock::ToolResult {
                    tool_use_id: call.id.clone(),
                    content: SKIPPED.into(),
                    is_error: Some(true),
                }],
            );
        }
        Ok(())
    }

    /// Close dangling calls when the turn itself cannot continue.
    pub(super) fn checkpoint_stopped_tools(&mut self) -> anyhow::Result<()> {
        self.repair_missing_tool_outputs();
        self.session
            .save()
            .map_err(|e| e.context(INFERENCE_NO_REPLAY))
    }

    pub(super) fn checkpoint_receipts(
        &mut self,
        text: &mut String,
        calls: &mut Vec<ToolCall>,
        results: &mut std::collections::HashMap<String, (String, bool)>,
        events: Option<&crate::stream_batching::BatchingSender>,
    ) -> anyhow::Result<()> {
        if results.is_empty() {
            return Ok(());
        }
        crate::network_retry::validate_tool_call_ids(calls)?;
        let round =
            super::take_relayed_round(&self.session.id, text, calls, results, |call, output| {
                output.images = self.provider.take_relayed_tool_images(call, &output.output);
                if let Some(tx) = events
                    && !output.images.is_empty()
                {
                    let images = super::tool_output_side_pane_images(
                        &call.id,
                        &call.name,
                        &call.input,
                        output,
                    );
                    let event = ServerEvent::SidePaneImages {
                        session_id: self.session.id.clone(),
                        images,
                    };
                    if tx.send(event).is_err() {
                        // A lost viewer must not prevent checkpointing remote effects.
                        crate::logging::debug("Client disconnected before tool image delivery");
                    }
                }
            });
        if let Some((assistant, user)) = round {
            self.add_message(Role::Assistant, assistant);
            self.add_message(Role::User, user);
            self.session
                .save()
                .map_err(|e| e.context(INFERENCE_NO_REPLAY))?;
        }
        Ok(())
    }

    /// A provider can fail via either the stream's Result or an Error event.
    /// Both must pass the same ownership, retry, and compaction checks.
    pub(super) fn prepare_stream_item(
        &mut self,
        item: anyhow::Result<StreamEvent>,
        committed: bool,
        text: &mut String,
        calls: &mut Vec<ToolCall>,
        results: &mut std::collections::HashMap<String, (String, bool)>,
        events: Option<&crate::stream_batching::BatchingSender>,
    ) -> anyhow::Result<StreamEvent> {
        let item = match item {
            Ok(StreamEvent::Error {
                message,
                retry_after_secs,
            }) => Err(StreamError::new(message, retry_after_secs).into()),
            other => other,
        };
        // A relay stream spans many individual inferences. A rollback only
        // replaces the latest, never any earlier completed tool work.
        if !results.is_empty() {
            self.checkpoint_receipts(text, calls, results, events)?;
        }
        if (committed || self.provider.handles_tools_internally())
            && !self.provider.relays_remote_agent_activity()
        {
            match item {
                Err(error) => return Err(error.context(crate::network_retry::INFERENCE_NO_REPLAY)),
                Ok(StreamEvent::RetryRollback { .. }) => anyhow::bail!(
                    "{}: rejected rollback after execution",
                    crate::network_retry::INFERENCE_NO_REPLAY
                ),
                _ => {}
            }
        }
        item
    }

    pub(super) fn stream_interruption(&self, error: &anyhow::Error) -> Option<String> {
        // Only the in-process tenant transport can attest to a draft EOF.
        // Any context, including prepare_stream_item's execution fence, wins.
        if error.is::<jcode_provider_core::transport::TenantOpenAIHttpsEof>() {
            return (error.chain().len() == 1 && !self.provider.relays_remote_agent_activity())
                .then(|| error.to_string());
        }
        if error
            .downcast_ref::<StreamError>()
            .is_some_and(|e| e.retry_after_secs.is_some())
        {
            return None;
        }
        crate::network_retry::classify_network_interruption(error.as_ref())
    }
}

fn stream_keepalive_interval() -> Duration {
    if cfg!(test) {
        Duration::from_millis(50)
    } else {
        Duration::from_secs(30)
    }
}

pub(super) fn stream_keepalive_ticker() -> time::Interval {
    let interval = stream_keepalive_interval();
    let mut ticker = time::interval_at(time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker
}

pub(super) fn send_stream_keepalive_mpsc(event_tx: &mpsc::UnboundedSender<ServerEvent>) {
    let _ = event_tx.send(ServerEvent::Pong {
        id: STREAM_KEEPALIVE_PONG_ID,
        native_ssh_protocol: None,
        capabilities: Vec::new(),
        user_connected_session_ids: None,
        user_connected_session_dirs: None,
    });
}

type StreamUsageSink = fn(&str, ObservedStreamUsage, Option<&str>);

pub(super) struct ObservedStreamUsage {
    input_includes_cache: Option<bool>,
    provider: String,
    model: String,
    counters: [Option<u64>; 4],
}

/// Keep the latest cumulative usage snapshot for one upstream response.
///
/// The drop path also runs when a task is cancelled or an error exits the loop.
/// Capture routing identity when usage arrives, rather than using the requested
/// model or consulting mutable routing state after compaction/tool execution.
pub(super) struct StreamUsageRecorder<
    F: FnMut(&str, ObservedStreamUsage, Option<&str>) = StreamUsageSink,
> {
    session_id: String,
    observed: Option<ObservedStreamUsage>,
    resolved_model: Option<String>,
    emit: F,
}

impl StreamUsageRecorder {
    pub(super) fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            observed: None,
            resolved_model: None,
            emit: record_partial_stream_usage,
        }
    }
}

impl<F: FnMut(&str, ObservedStreamUsage, Option<&str>)> StreamUsageRecorder<F> {
    pub(super) fn observe(
        &mut self,
        provider: &str,
        model: &str,
        counters: [Option<u64>; 4],
        input_includes_cache: Option<bool>,
    ) {
        if counters.iter().any(Option::is_some) {
            self.observed = Some(ObservedStreamUsage {
                provider: provider.to_string(),
                model: model.to_string(),
                counters,
                input_includes_cache,
            });
        }
    }

    /// Metadata can arrive before or after the usage frame. Keep it until the
    /// attempt is emitted, without changing the user's selected route.
    pub(super) fn resolve_model(&mut self, model: String) {
        let model = model.trim();
        if !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control) {
            self.resolved_model = Some(model.to_string());
        }
    }

    pub(super) fn finish(&mut self) {
        let resolved_model = self.resolved_model.take();
        if let Some(usage) = self.observed.take() {
            (self.emit)(&self.session_id, usage, resolved_model.as_deref());
        }
    }
}

impl<F: FnMut(&str, ObservedStreamUsage, Option<&str>)> Drop for StreamUsageRecorder<F> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// A failed stream still consumed what the provider reported. No callback
/// occurs if the attempt had no counters, even on cancellation.
fn record_partial_stream_usage(
    session_id: &str,
    usage: ObservedStreamUsage,
    resolved_model: Option<&str>,
) {
    crate::telemetry::ProviderUsage::record_observation(
        &usage.provider,
        usage.counters,
        usage.input_includes_cache,
    );
    crate::telemetry::record_response_usage(
        Some(session_id),
        &usage.provider,
        &usage.model,
        resolved_model,
        crate::telemetry::UsageSource::Agent,
        usage.counters,
        usage.input_includes_cache,
    );
}

#[cfg(test)]
mod usage_capture_tests {
    use super::*;

    #[test]
    fn response_model_metadata_is_late_bound_and_cleared_between_attempts() {
        let mut reports = Vec::new();
        {
            let mut recorder = StreamUsageRecorder {
                session_id: "session".into(),
                observed: None,
                resolved_model: None,
                emit: |_: &str, usage: ObservedStreamUsage, resolved: Option<&str>| {
                    reports.push((usage.model, resolved.map(str::to_string), usage.counters));
                },
            };
            recorder.observe("openrouter", "high", [Some(20), Some(2), None, None], None);
            recorder.resolve_model("anthropic/claude-future-99".into());
            recorder.finish();
            // No metadata on the fallback attempt must not reuse the old ID.
            recorder.observe("openrouter", "high", [Some(30), Some(3), None, None], None);
            recorder.finish();
            // Nor can a metadata-only attempt leak into the next response.
            recorder.resolve_model("failed-metadata-only".into());
            recorder.finish();
            recorder.observe("openrouter", "coder", [Some(40), Some(4), None, None], None);
            recorder.resolve_model("actual-coder".into());
            recorder.resolve_model("\n\0".into());
            recorder.resolve_model("x".repeat(257));
            // Drop persists the last response with its valid metadata.
        }
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].0, "high");
        assert_eq!(reports[0].1.as_deref(), Some("anthropic/claude-future-99"));
        assert_eq!(reports[1].1, None);
        assert_eq!(reports[2].0, "coder");
        assert_eq!(reports[2].1.as_deref(), Some("actual-coder"));
        assert_eq!(reports[2].2, [Some(40), Some(4), None, None]);
    }

    #[test]
    fn metadata_without_usage_does_not_invent_a_report() {
        let mut recorder = StreamUsageRecorder {
            session_id: "session".into(),
            observed: None,
            resolved_model: None,
            emit: |_: &str, _: ObservedStreamUsage, _: Option<&str>| {
                panic!("metadata is not usage")
            },
        };
        recorder.resolve_model("actual-model".into());
    }

    #[test]
    fn cumulative_usage_is_emitted_once_with_observed_fallback_identity() {
        let mut reports = Vec::new();
        {
            let mut recorder = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: |session: &str, usage: ObservedStreamUsage, _: Option<&str>| {
                    reports.push((
                        session.to_string(),
                        usage.provider,
                        usage.model,
                        usage.counters,
                        usage.input_includes_cache,
                    ));
                },
            };
            recorder.observe(
                "anthropic",
                "requested",
                [Some(10), Some(1), None, None],
                None,
            );
            recorder.observe(
                "anthropic",
                "served-fallback",
                [Some(10), Some(5), Some(100), None],
                Some(false),
            );
            recorder.finish();
            recorder.finish();
        }
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].0, "worker-session");
        assert_eq!(reports[0].2, "served-fallback");
        assert_eq!(reports[0].4, Some(false));
        assert_eq!(reports[0].3, [Some(10), Some(5), Some(100), None]);
    }

    #[test]
    fn error_exit_preserves_cached_only_usage_without_inventing_unreported_tokens() {
        let mut reports = Vec::new();
        let result: Result<(), ()> = {
            let mut recorder = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: |_: &str, usage: ObservedStreamUsage, _: Option<&str>| {
                    reports.push(usage.counters)
                },
            };
            recorder.observe("anthropic", "model", [None, None, None, Some(20)], None);
            Err(())
        };
        assert!(result.is_err());
        assert_eq!(reports, vec![[None, None, None, Some(20)]]);
        {
            let _unobserved = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: |_: &str, _: ObservedStreamUsage, _: Option<&str>| {
                    panic!("invented unreported usage")
                },
            };
        }
    }

    #[tokio::test]
    async fn aborting_a_stream_task_preserves_already_observed_usage() {
        let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = reports.clone();
        let (ready, observed) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut recorder = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: move |_: &str, usage: ObservedStreamUsage, _: Option<&str>| {
                    captured
                        .lock()
                        .unwrap()
                        .push((usage.counters, usage.input_includes_cache))
                },
            };
            recorder.observe(
                "worker",
                "served-model",
                [Some(100), Some(7), Some(90), None],
                Some(true),
            );
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
            recorder.finish();
        });
        observed.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            *reports.lock().unwrap(),
            vec![([Some(100), Some(7), Some(90), None], Some(true))]
        );
    }
}
