#[path = "turn_system_reminder.rs"]
pub(super) mod system_reminder;
use super::*;
#[path = "turn_prepared_turn.rs"]
mod prepared_turn;

use crate::message::ToolDefinition;
use crate::network_retry::{INFERENCE_NO_REPLAY, NativeToolRequests, NetworkRecoveryTracker};
use anyhow::Context;
use futures::TryStreamExt;

#[path = "turn_receipts.rs"]
mod receipts;
#[path = "turn_recovery.rs"]
mod recovery;
#[path = "turn_wait.rs"]
mod wait;

#[path = "turn_streaming_tools.rs"]
mod streaming_tools;
use streaming_tools::PendingStreamingTools;

impl App {
    /// Run turn with interactive input handling (redraws UI, accepts input during streaming)
    pub(super) async fn run_turn_interactive(
        &mut self,
        terminal: &mut DefaultTerminal,
        event_stream: &mut EventStream,
        bus_receiver: Option<&mut tokio::sync::broadcast::Receiver<crate::bus::BusEvent>>,
    ) -> Result<()> {
        let view = wait::InlineView {
            terminal: Some(terminal),
            ..Default::default()
        };
        self.run_inline_turn(view, event_stream, bus_receiver).await
    }

    async fn run_inline_turn(
        &mut self,
        mut view: wait::InlineView<'_>,
        event_stream: &mut (impl futures::Stream<Item = std::io::Result<Event>> + Unpin),
        mut bus_receiver: Option<&mut tokio::sync::broadcast::Receiver<crate::bus::BusEvent>>,
    ) -> Result<()> {
        let eager_stream_redraw = !crate::perf::tui_policy().enable_decorative_animations;
        let mut redraw_period = crate::tui::redraw_interval(self);
        let mut redraw_interval = super::run_shell::redraw_timer(redraw_period);
        let mut status_spinner_interval = super::run_shell::status_spinner_interval();
        let mut network_recovery = NetworkRecoveryTracker::new();
        let mut native_requests = NativeToolRequests::default();
        let mut executed = HashSet::new();
        let mut serving_account = self.serving_account();
        self.serving_route = None;
        self.upstream_provider = None;

        'turn_loop: loop {
            if self.cancel_requested {
                self.cancel_inline_turn();
                return Ok(());
            }
            self.streaming.response_output.reset();
            // Mark the turn as in-flight work: from here until the turn ends,
            // missing progress beats mean a real hang, not an idle client.
            let _turn_work = crate::logging::watchdog::begin_work("turn.request");
            crate::logging::watchdog::set_detail("provider request");
            let desired_redraw = crate::tui::redraw_interval(self);
            if desired_redraw != redraw_period {
                redraw_period = desired_redraw;
                redraw_interval = super::run_shell::redraw_timer(redraw_period);
            }

            self.status = ProcessingStatus::Sending;
            view.draw(self)?;
            super::run_shell::reset_status_spinner_interval(&mut status_spinner_interval, self);
            self.flush_pending_session_save();

            let repaired = self.repair_missing_tool_outputs();
            if repaired > 0 {
                let message = format!(
                    "Recovered {} missing tool output(s) from an interrupted turn.",
                    repaired
                );
                self.push_display_message(DisplayMessage::system(message));
                self.set_status_notice("Recovered missing tool outputs");
            }
            if let Some(summary) = self.summarize_tool_results_missing() {
                let message = format!(
                    "Tool outputs are missing for this turn. {}\n\nRun /fix to recover into a new session with context copied.",
                    summary
                );
                self.push_display_message(DisplayMessage::error(message));
                self.set_status_notice("Recovery needed");
                return Ok(());
            }

            let (provider_messages, compaction_event) = self.messages_for_provider();
            if let Some(event) = compaction_event {
                self.handle_compaction_event(event);
            }

            let provider = self.provider.clone();
            let mut inference =
                recovery::Attempt::new(provider.as_ref(), self.display_messages.len());
            let (tools, memory_pending, split_prompt) = if inference.provider_owned {
                // The remote agent supplies its own instructions, tools and
                // continuations. Never resubmit earlier work as a new task.
                if !provider_messages.last().is_some_and(|m| {
                    m.role == Role::User
                        && !m
                            .content
                            .iter()
                            .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
                }) {
                    break;
                }
                (
                    Vec::new(),
                    None,
                    crate::prompt::SplitSystemPrompt {
                        static_part: self
                            .session
                            .system_prompt
                            .as_deref()
                            .unwrap_or("")
                            .to_owned(),
                        dynamic_part: String::new(),
                    },
                )
            } else {
                (
                    self.registry.definitions(None).await,
                    self.build_memory_prompt_nonblocking(&provider_messages),
                    self.build_system_prompt_split(None),
                )
            };
            self.context_info.tool_defs_count = tools.len();
            self.context_info.tool_defs_chars = ToolDefinition::aggregate_prompt_chars(&tools);
            if let Some(pending) = &memory_pending {
                let age_ms = pending.computed_at.elapsed().as_millis() as u64;
                self.show_injected_memory_context(
                    &pending.prompt,
                    pending.display_prompt.as_deref(),
                    pending.count,
                    age_ms,
                    pending.memory_ids.clone(),
                );
            }

            crate::logging::info(&format!(
                "TUI: API call starting ({} messages)",
                provider_messages.len()
            ));

            // Clone data needed for the API call to avoid borrow issues
            // The future would hold references across the select! which conflicts with handle_key
            let mut provider_messages = provider_messages;
            let cache_signature_len = provider_messages.len();
            if let Some(pending) = &memory_pending {
                provider_messages.push(Message::user(&format!(
                    "<system-reminder>\n{}\n</system-reminder>",
                    pending.prompt
                )));
            }
            let request_messages = if crate::config::config().features.message_timestamps {
                Message::with_timestamps(&provider_messages)
            } else {
                provider_messages
            };
            let session_id_clone = self.provider_session_id.clone();
            let mut response_session_id = None;
            let static_part = split_prompt.static_part.clone();
            let dynamic_part = split_prompt.dynamic_part.clone();
            self.begin_kv_cache_request(
                &request_messages[..cache_signature_len],
                &tools,
                &static_part,
                &dynamic_part,
            );

            // Treat connection failures just like errors delivered by an open
            // stream. Retries reuse this exact prompt and session snapshot.
            let open_stream = || {
                Box::pin(
                    futures::stream::once(async {
                        let api_start = Instant::now();
                        let stream = provider
                            .complete_split(
                                &request_messages,
                                &tools,
                                &static_part,
                                &dynamic_part,
                                session_id_clone.as_deref(),
                            )
                            .await?;
                        crate::logging::info(&format!(
                            "TUI: API stream opened in {:.2}s",
                            api_start.elapsed().as_secs_f64()
                        ));
                        Ok::<_, anyhow::Error>(stream)
                    })
                    .try_flatten(),
                )
            };
            let mut request_start = Instant::now();
            let mut stream = open_stream();
            let mut text_content = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut pending_tools = PendingStreamingTools::default();
            let mut generated_image_contexts: Vec<Vec<ContentBlock>> = Vec::new();
            let mut call_output_tokens_seen: u64 = 0;
            // Latest provider-reported usage for this API call, for usage_report.
            let mut serving_auth = None;
            let model_at_request_start = provider.model();
            let mut sdk_tool_results = receipts::Receipts::new();
            let provider_name = provider.name().to_string();
            let new_usage = || jcode_provider_core::SimpleCompletionUsage {
                request_provider: Some(provider_name.clone()),
                requested_model: Some(model_at_request_start.clone()),
                ..Default::default()
            };
            let mut call_usage = new_usage();
            let store_reasoning_content =
                crate::provider::stores_reasoning_content_for_context(&provider_name);
            let mut reasoning_content = String::new();
            let mut reasoning_signature = String::new();
            // Provider-executed tool items (e.g. native web search), stored
            // verbatim at their position in the response for exact replay.
            let mut provider_native_items =
                crate::message::provider_native::ProviderNativeItems::default();
            let mut openai_native_compaction: Option<(String, usize)> = None;

            // Stream with input handling
            let stream_result: Result<()> = loop {
                if self.cancel_requested || self.interleave_message.is_some() {
                    break Ok(());
                }
                let desired_redraw = crate::tui::redraw_interval(self);
                if desired_redraw != redraw_period {
                    redraw_period = desired_redraw;
                    redraw_interval = super::run_shell::redraw_timer(redraw_period);
                }
                tokio::select! {
                    // Cheap single-cell spinner refresh between full redraws. This
                    // keeps the thinking/connecting spinner feeling responsive
                    // (especially in low-resource tiers where full redraws run at
                    // the ~1 Hz passive-liveness rate) by patching just the status
                    // cell. Only active while there is no streaming text to reveal.
                    _ = status_spinner_interval.tick(), if view.spinner.spinner_only_available(self) => {
                        if !view.spin(self)? {
                            view.draw(self)?;
                            super::run_shell::reset_status_spinner_interval(&mut status_spinner_interval, self);
                        }
                    }
                    // Redraw periodically
                    _ = redraw_interval.tick() => {
                        let _ = self.flush_pending_resize_redraw();
                        let ops = self.stream_buffer.flush_smooth_frame();
                        self.apply_stream_ops(ops);
                        // Poll for background compaction completion during streaming
                        self.poll_compaction_completion();
                        view.draw(self)?;
                        super::run_shell::reset_status_spinner_interval(&mut status_spinner_interval, self);
                    }
                    Some(bus_event) = async { Some(bus_receiver.as_mut()?.recv().await) } => {
                        if matches!(bus_event, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                            bus_receiver = None;
                        } else if super::local::handle_bus_event(self, bus_event) {
                            view.draw(self)?;
                        }
                    }
                    Some(event) = event_stream.next() => {
                        if self.handle_inline_event(event) && !self.cancel_requested {
                            view.draw(self)?;
                        }
                    }
                    stream_event = stream.next() => {
                        let event = match inference.accept(stream_event, &mut executed) {
                            Ok(Some(event)) => event,
                            Ok(None) => break Ok(()),
                            Err(error) => {
                                self.record_incident(
                                    crate::tui::app::incident_log::IncidentKind::Error,
                                    format!("stream error: {error}"),
                                );
                                let recovery = match inference.recovery(error) {
                                    Ok(recovery) => recovery,
                                    Err(error) => break Err(error),
                                };
                                // Drop the failed transport before probing or waiting.
                                drop(stream);
                                let (tx, notices) = tokio::sync::mpsc::unbounded_channel();
                                let wait = network_recovery.wait_for_recovery(
                                    recovery.offline_only,
                                    futures::future::pending(),
                                    move |notice| { let _ = tx.send(notice); },
                                    Duration::from_secs(20),
                                    || crate::logging::watchdog::beat("turn.network_recovery"),
                                );
                                let outcome = self.wait_inline(
                                    event_stream,
                                    bus_receiver.as_deref_mut(),
                                    |app| view.draw(app),
                                    Some(notices),
                                    wait,
                                ).await?.unwrap_or(crate::network_retry::NetworkRecoveryOutcome::Cancelled);
                                let (attempt, max) = match recovery.retry(outcome) {
                                    Ok(Some(retry)) => retry,
                                    Ok(None) => {
                                        inference.rollback(self);
                                        return Ok(());
                                    }
                                    Err(error) => break Err(error),
                                };
                                stream = open_stream();
                                StreamEvent::RetryRollback { attempt, max }
                            }
                        };
                        crate::logging::watchdog::beat("turn.stream");
                        self.last_stream_activity = Some(Instant::now());
                        match event {
                            StreamEvent::TextDelta(text) => {
                                self.note_output_for_cost(&text);
                                self.streaming.response_output.text(&text);
                                if !text.is_empty() {
                                    self.usage_reset.openai_quota_rejected = false;
                                }
                                self.status = ProcessingStatus::Streaming;
                                text_content.push_str(&text);
                                self.resume_streaming_tps();
                                // The buffer queues a CloseReasoning marker ahead of real
                                // output so any open reasoning region closes in order as
                                // the paced stream reveals.
                                let ops = self.stream_buffer.push_text(&text);
                                let revealed: Vec<String> = ops
                                    .iter()
                                    .filter_map(|op| match op {
                                        crate::tui::stream_buffer::StreamOp::Text(chunk) => {
                                            Some(chunk.clone())
                                        }
                                        _ => None,
                                    })
                                    .collect();
                                if self.apply_stream_ops(ops) {
                                    for chunk in revealed {
                                        self.broadcast_debug(crate::tui::backend::DebugEvent::TextDelta {
                                            text: chunk
                                        });
                                    }
                                    if eager_stream_redraw {
                                        view.draw(self)?;
                                    }
                                }
                            }
                            StreamEvent::TextSuffixReplace { old_text, new_text } => {
                                if provider_native_items.replace_text_suffix(
                                    &mut text_content, &old_text, &new_text,
                                ) {
                                    let ops = self.stream_buffer.flush();
                                    self.apply_stream_ops(ops);
                                    let mut corrected = self.streaming.streaming_text.clone();
                                    if crate::message::replace_text_suffix(
                                        &mut corrected, &old_text, &new_text,
                                    ).is_some() {
                                        self.replace_streaming_text(corrected);
                                    }
                                    if eager_stream_redraw {
                                        view.draw(self)?;
                                    }
                                }
                            }
                            StreamEvent::ToolUseStart { id, name } => {
                                self.streaming.response_output.tool();
                                self.usage_reset.openai_quota_rejected = false;
                                // Tool input JSON is still provider-generated output and is
                                // included in provider output-token usage. Keep the TPS timer
                                // running until the tool call has finished streaming; actual
                                // tool execution is excluded below at ToolUseEnd.
                                self.resume_streaming_tps();
                                self.clear_active_experimental_feature_notice();
                                self.broadcast_debug(crate::tui::backend::DebugEvent::ToolStart {
                                    id: id.clone(),
                                    name: name.clone(),
                                });
                                // Close any open reasoning region before committing the
                                // assistant message so the blockquote is well-formed.
                                if self.reasoning_streaming {
                                    self.close_reasoning_region(None);
                                }
                                self.commit_pending_streaming_assistant_message();
                                // Update status to show tool in progress
                                self.status = ProcessingStatus::RunningTool(name.clone());
                                if matches!(name.as_str(), "memory") {
                                    crate::memory::set_state(
                                        crate::tui::info_widget::MemoryState::Embedding,
                                    );
                                }
                                self.streaming_tool_calls.push(ToolCall {
                                    id: id.clone(),
                                    name: name.clone(),
                                    input: serde_json::Value::Null,
                                    intent: None, thought_signature: None, });
                                pending_tools.start(ToolCall {
                                    id,
                                    name,
                                    input: serde_json::Value::Null,
                                    intent: None, thought_signature: None, });
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::ToolInputDelta(delta) => {
                                self.note_output_for_cost(&delta);
                                self.broadcast_debug(crate::tui::backend::DebugEvent::ToolInput {
                                    delta: delta.clone()
                                });
                                pending_tools.input(None, &delta);
                            }
                            StreamEvent::ToolInputDeltaFor { id, delta } => {
                                self.note_output_for_cost(&delta);
                                self.broadcast_debug(crate::tui::backend::DebugEvent::ToolInput {
                                    delta: delta.clone()
                                });
                                pending_tools.input(Some(&id), &delta);
                            }
                            StreamEvent::ToolUseEnd | StreamEvent::ToolUseEndFor { .. } => {
                                let id = match &event {
                                    StreamEvent::ToolUseEndFor { id } => Some(id.as_str()),
                                    _ => None,
                                };
                                // Provider output generation for this tool call is complete,
                                // but final usage often arrives after MessageEnd. Keep
                                // collecting output-token deltas while excluding tool runtime.
                                if let Some(tool) = pending_tools.finish(id) {
                                    if pending_tools.is_empty() {
                                        self.pause_streaming_tps(true);
                                    }
                                    if let Some(key) = Self::experimental_feature_key_for_tool(&tool) {
                                        self.note_experimental_feature_use(key);
                                    }
                                    if tool.name == "swarm" {
                                        self.maybe_surface_swarm_config_hint();
                                    }
                                    if let Some(streaming_tool) = self
                                        .streaming_tool_calls
                                        .iter_mut()
                                        .find(|tc| tc.id == tool.id)
                                    {
                                        streaming_tool.input = tool.input.clone();
                                        streaming_tool.intent = tool.intent.clone();
                                    }
                                    self.broadcast_debug(crate::tui::backend::DebugEvent::ToolExec {
                                        id: tool.id.clone(),
                                        name: tool.name.clone(),
                                    });
                                    self.commit_pending_streaming_assistant_message();

                                    // Add tool call as its own display message
                                    self.push_display_message(DisplayMessage {
                                        role: "tool".to_string(),
                                        content: tool.name.clone(),
                                        tool_calls: vec![],
                                        duration_secs: None,
                                        title: None,
                                        tool_data: Some(tool.clone()),
                                    });

                                    tool_calls.push(tool);
                                    if eager_stream_redraw {
                                        view.draw(self)?;
                                    }
                                }
                            }
                            StreamEvent::ToolUseSignature(_) | StreamEvent::ToolUseSignatureFor { .. } => {
                                let (id, signature) = match event {
                                    StreamEvent::ToolUseSignatureFor { id, signature } => (Some(id), signature),
                                    StreamEvent::ToolUseSignature(signature) => (tool_calls.last().map(|tool| tool.id.clone()), signature),
                                    _ => unreachable!(),
                                };
                                // Keyed signatures may arrive before or after completion.
                                // Legacy signatures still target the last completed call.
                                if !signature.is_empty() && let Some(id) = id {
                                    pending_tools.signature(&id, &signature);
                                    for tool in tool_calls.iter_mut()
                                        .chain(self.streaming_tool_calls.iter_mut())
                                        .chain(self.display_messages.iter_mut().filter_map(|message| message.tool_data.as_mut()))
                                        .filter(|tool| tool.id == id)
                                    {
                                        tool.thought_signature = Some(signature.clone());
                                    }
                                }
                            }
                            StreamEvent::InputIncludesCache(inclusive) => { call_usage.input_includes_cache.get_or_insert(inclusive); }
                            StreamEvent::MeteredCost(nanos) => self.observe_local_receipt(nanos),
                            StreamEvent::CacheWriteTtls(ttls) => {
                                self.cost.remote_call.cache_write_ttls = Some(ttls);
                            }
                            StreamEvent::TokenUsage {
                                input_tokens,
                                output_tokens,
                                cache_read_input_tokens,
                                cache_creation_input_tokens,
                            } => {
                                if !misc_ui::observe_call_usage(
                                    &mut call_usage,
                                    input_tokens,
                                    output_tokens,
                                    cache_read_input_tokens,
                                    cache_creation_input_tokens,
                                ) {
                                    continue;
                                }
                                self.preview_local_usage(&call_usage);
                                let mut usage_changed = self
                                    .apply_stream_usage_input_report(
                                        call_usage.input_tokens,
                                        call_usage.cache_read_input_tokens,
                                        call_usage.cache_creation_input_tokens,
                                    );
                                if let Some(output) = output_tokens.and(call_usage.output_tokens) {
                                    self.streaming.streaming_output_tokens = output;
                                    self.accumulate_streaming_output_tokens(
                                        output,
                                        &mut call_output_tokens_seen,
                                    );
                                    usage_changed = true;
                                }
                                if usage_changed {
                                    self.update_compaction_usage_from_stream();
                                    if let Some(context_tokens) = self.current_stream_context_tokens() {
                                        self.check_context_warning(context_tokens);
                                    }
                                }
                                self.broadcast_debug(crate::tui::backend::DebugEvent::TokenUsage {
                                    input_tokens: self.streaming.streaming_input_tokens,
                                    output_tokens: self.streaming.streaming_output_tokens,
                                    cache_read_input_tokens: self.streaming.streaming_cache_read_tokens,
                                    cache_creation_input_tokens: self
                                        .streaming.streaming_cache_creation_tokens,
                                });
                            }
                            StreamEvent::CacheObservation(observation) => {
                                if let Some(request) = &mut self.kv_cache.pending_kv_cache_request
                                    && let Some(signature) = &mut request.signature
                                {
                                    let previous = request.baseline.as_ref().and_then(|b| b.signature.as_ref());
                                    signature.wire.observe(observation, previous.map(|s| &s.wire));
                                }
                            }
                            StreamEvent::ConnectionType { connection } => {
                                self.note_cache_connection(&connection, None);
                                self.connection_type = Some(connection);
                                self.update_terminal_title();
                            }
                            StreamEvent::ServingAccount { .. } => {
                                // The provider records the serving identity before yielding this event.
                                self.refresh_serverless_identity(serving_account.as_ref());
                                serving_account = self.serving_account();
                                view.draw(self)?;
                            }
                            StreamEvent::SoftInterruptRelayed { .. } => {}
                            StreamEvent::ConnectionPhase { phase } => {
                                self.stream_message_ended = false;
                                let was_connecting = matches!(
                                    self.status,
                                    ProcessingStatus::Connecting(_)
                                );
                                self.status = if matches!(phase, crate::message::ConnectionPhase::Streaming) {
                                    self.connection_phase_started = None;
                                    ProcessingStatus::Streaming
                                } else {
                                    // Measure "suspiciously long" per connection attempt:
                                    // start the timer when entering the connecting group,
                                    // not on every sub-phase transition.
                                    if !was_connecting {
                                        self.connection_phase_started = Some(Instant::now());
                                    }
                                    ProcessingStatus::Connecting(phase)
                                };
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::StatusDetail { detail } => {
                                self.apply_status_detail(detail);
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::ServiceTier { tier, requested } => {
                                if tier != "auto" {
                                    self.cost.remote_call.tier = Some(tier.clone());
                                }
                                self.remote_reported_service_tier = Some((requested, tier.clone()));
                                self.status_detail = Some(format!("Provider tier: {tier}"));
                            }
                            StreamEvent::TextDone => {}
                            StreamEvent::MessageEnd { stop_reason } => {
                                self.streaming.response_output.finish(stop_reason.as_deref());
                                self.pause_streaming_tps(true);
                                self.stream_message_ended = true;
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::ServingRoute { ref model, .. } | StreamEvent::ResolvedModel { ref model } => {
                                if let StreamEvent::ServingRoute { auth_method, .. } = event {
                                    serving_auth = Some(auth_method);
                                }
                                let family = self.provider.serving_provider().unwrap_or_else(|| self.provider.display_name());
                                if self.observe_serving_route(family, model, serving_auth) {
                                    view.draw(self)?;
                                }
                                if matches!(event, StreamEvent::ResolvedModel { .. }) {
                                    call_usage.resolved_model = jcode_provider_core::nonempty_response_model(Some(model)).map(str::to_string);
                                }
                            }
                            StreamEvent::RetryRollback { attempt, max } => {
                                self.record_incident(
                                    crate::tui::app::incident_log::IncidentKind::Retry,
                                    format!("transport fault, replaying attempt {attempt}/{max}"),
                                );
                                self.settle_local_call(&call_usage);
                                request_start = Instant::now();
                                serving_auth = None;
                                self.serving_route = None;
                                self.upstream_provider = None;
                                // Account for any observed failed-attempt usage, then
                                // clear its response model before the next attempt.
                                crate::telemetry::record_simple_completion_usage(
                                    Some(&self.session.id), &provider_name, &model_at_request_start,
                                    crate::telemetry::UsageSource::Agent,
                                    std::mem::replace(&mut call_usage, new_usage()),
                                );
                                // Transient transport fault mid-stream; the provider is
                                // replaying the request from the top. Discard the partial
                                // attempt (accumulators + on-screen streaming render) so
                                // the replay streams into a clean slate instead of
                                // duplicating output.
                                crate::logging::warn(&format!(
                                    "Retry rollback (attempt {}/{}): discarding partial streamed output ({} text chars, {} tool calls)",
                                    attempt,
                                    max,
                                    text_content.len(),
                                    tool_calls.len(),
                                ));
                                text_content.clear();
                                tool_calls.clear();
                                pending_tools.clear();
                                generated_image_contexts.clear();
                                reasoning_content.clear();
                                reasoning_signature.clear();
                                provider_native_items.clear();
                                openai_native_compaction = None;
                                call_output_tokens_seen = 0;
                                response_session_id = None;
                                inference.rollback(self);
                                self.connection_phase_started = Some(Instant::now());
                                self.status = ProcessingStatus::Connecting(
                                    crate::message::ConnectionPhase::Retrying {
                                        attempt,
                                        max,
                                    },
                                );
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::SessionId(sid) => {
                                // Session metadata is not EOF. The SDK may still
                                // deliver a receipt or an error before closing.
                                response_session_id = Some(sid);
                            }
                            StreamEvent::Error { .. } => unreachable!("normalized by Attempt::accept"),
                            StreamEvent::ThinkingStart => {
                                let start = Instant::now();
                                self.resume_streaming_tps();
                                self.thinking_start = Some(start);
                                self.thinking_buffer.clear();
                                self.thinking_prefix_emitted = false;
                                // Always show Thinking in status bar
                                self.status = ProcessingStatus::Thinking(start);
                                self.broadcast_debug(crate::tui::backend::DebugEvent::ThinkingStart);
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::ThinkingSignatureDelta(signature) => {
                                if store_reasoning_content {
                                    reasoning_signature.push_str(&signature);
                                }
                            }
                            StreamEvent::ThinkingDelta(thinking_text) => {
                                self.note_output_for_cost(&thinking_text);
                                self.resume_streaming_tps();
                                // Reflect active reasoning in the status line even when the
                                // provider streams reasoning deltas without an explicit
                                // ThinkingStart (e.g. OpenRouter, Bedrock) or when the
                                // reasoning text itself is hidden by config.
                                let thinking_start =
                                    *self.thinking_start.get_or_insert_with(Instant::now);
                                let entered_thinking =
                                    !matches!(self.status, ProcessingStatus::Thinking(_));
                                if entered_thinking {
                                    self.status = ProcessingStatus::Thinking(thinking_start);
                                }
                                // Buffer thinking content for status/debug accounting.
                                self.thinking_buffer.push_str(&thinking_text);
                                // Only render thinking content if enabled in config. It is
                                // paced through the same segment-aware StreamBuffer as the
                                // answer text, so ordering is preserved without flushing
                                // and bursts trickle in smoothly.
                                if config().display.reasoning_enabled() {
                                    let ops = self.stream_buffer.push_reasoning(&thinking_text);
                                    self.apply_stream_ops(ops);
                                }
                                // Always capture reasoning text so it can be
                                // persisted as a history-only trace, regardless
                                // of provider replay support.
                                reasoning_content.push_str(&thinking_text);
                                // When reasoning text is hidden, the status flip to
                                // "thinking…" is the only visible signal, so repaint
                                // promptly on the first delta.
                                if entered_thinking && eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::ThinkingEnd => {
                                self.pause_streaming_tps(true);
                                self.thinking_start = None;
                                self.thinking_buffer.clear();
                                self.broadcast_debug(crate::tui::backend::DebugEvent::ThinkingEnd);
                            }
                            StreamEvent::ThinkingDone { duration_secs: _ } => {
                                if config().display.reasoning_enabled() {
                                    // Queue the region close behind any still-buffered
                                    // reasoning so it lands exactly after the final
                                    // reasoning character reveals.
                                    let ops = self.stream_buffer.push_close_reasoning();
                                    self.apply_stream_ops(ops);
                                }
                                self.thinking_prefix_emitted = false;
                                self.thinking_buffer.clear();
                            }
                            StreamEvent::OpenAIReasoning {
                                id,
                                summary,
                                encrypted_content,
                                status,
                            } => {
                                if store_reasoning_content {
                                    provider_native_items.push_openai_reasoning(
                                        text_content.len(),
                                        id,
                                        summary,
                                        encrypted_content,
                                        status,
                                    );
                                }
                            }
                            StreamEvent::Compaction {
                                trigger,
                                pre_tokens,
                                openai_encrypted_content,
                            } => {
                                if let Some(encrypted_content) = openai_encrypted_content {
                                    openai_native_compaction
                                        .get_or_insert_with(|| {
                                            (encrypted_content, self.local_transcript_message_count())
                                        });
                                }
                                // Flush any pending buffered text first
                                let ops = self.stream_buffer.flush();
                                self.apply_stream_ops(ops);
                                let tokens_str = pre_tokens
                                    .map(|t| format!(" (was {} tokens)", t))
                                    .unwrap_or_default();
                                let compact_msg = format!(
                                    "📦 **Compaction complete** - context summarized ({}){}\n\n",
                                    trigger, tokens_str
                                );
                                self.append_streaming_text(&compact_msg);
                                self.context_warning_shown = false;
                            }
                            StreamEvent::UpstreamProvider { provider } => {
                                // Store the upstream provider (e.g., Fireworks, Together)
                                self.upstream_provider = Some(provider);
                            }
                            StreamEvent::ToolResult { tool_use_id, content, is_error } => {
                                // The receipt, including an error, is authoritative.
                                // Find the tool name from our tracking
                                let tool_name = self.streaming_tool_calls
                                    .iter()
                                    .find(|tc| tc.id == tool_use_id)
                                    .map(|tc| tc.name.clone())
                                    .unwrap_or_default();

                                self.broadcast_debug(crate::tui::backend::DebugEvent::ToolDone {
                                    id: tool_use_id.clone(),
                                    name: tool_name.clone(),
                                    output: content.clone(),
                                    is_error,
                                });

                                // Clear this tool from streaming_tool_calls
                                self.streaming_tool_calls.retain(|tc| tc.id != tool_use_id);

                                // Reset status back to Streaming
                                self.status = ProcessingStatus::Streaming;

                                sdk_tool_results.insert(tool_use_id, (content, is_error));
                            }
                            StreamEvent::ProviderNative { provider: native_provider, item } => {
                                if let Some(display) =
                                    crate::message::provider_native::provider_native_display(
                                        &native_provider,
                                        &item,
                                    )
                                    && let Some(output) = display.output
                                {
                                    self.pause_streaming_tps(false);
                                    self.commit_pending_streaming_assistant_message();
                                    let input = display
                                        .input
                                        .unwrap_or_else(|| provider_native_items.call_input(&display.id));
                                    let tool_call = ToolCall {
                                        intent: ToolCall::intent_from_input(&input),
                                        id: display.id,
                                        name: display.name,
                                        input,
                                        thought_signature: None,
                                    };
                                    self.push_display_message(DisplayMessage {
                                        role: "tool".to_string(),
                                        content: output,
                                        tool_calls: vec![],
                                        duration_secs: None,
                                        title: None,
                                        tool_data: Some(tool_call),
                                    });
                                    self.status = ProcessingStatus::Streaming;
                                }
                                provider_native_items.push(text_content.len(), native_provider, item);
                            }
                            StreamEvent::GeneratedImage {
                                id,
                                path,
                                metadata_path,
                                output_format,
                                revised_prompt,
                            } => {
                                self.pause_streaming_tps(false);
                                self.commit_pending_streaming_assistant_message();
                                let input = crate::message::generated_image_tool_input(
                                    &path,
                                    metadata_path.as_deref(),
                                    &output_format,
                                    revised_prompt.as_deref(),
                                );
                                let tool_call = ToolCall {
                                    id: id.clone(),
                                    name: crate::message::GENERATED_IMAGE_TOOL_NAME.to_string(),
                                    input,
                                    intent: Some("OpenAI native image generation".to_string()), thought_signature: None, };
                                let summary = crate::message::generated_image_summary(
                                    &path,
                                    metadata_path.as_deref(),
                                    &output_format,
                                    revised_prompt.as_deref(),
                                );
                                self.push_display_message(DisplayMessage {
                                    role: "tool".to_string(),
                                    content: summary,
                                    tool_calls: vec![],
                                    duration_secs: None,
                                    title: Some("Generated image".to_string()),
                                    tool_data: Some(tool_call),
                                });
                                if let Some(image) = crate::message::generated_image_rendered_image(
                                    &id,
                                    &path,
                                    &output_format,
                                ) {
                                    self.append_live_inline_images(vec![image]);
                                }
                                if provider.supports_image_input() {
                                    if let Some(blocks) = crate::message::generated_image_visual_context_blocks(
                                        &path,
                                        metadata_path.as_deref(),
                                        &output_format,
                                        revised_prompt.as_deref(),
                                    ) {
                                        generated_image_contexts.push(blocks);
                                    } else {
                                        crate::logging::warn(&format!(
                                            "Generated image was not attached as visual context: {}",
                                            path
                                        ));
                                    }
                                }
                                self.status = ProcessingStatus::Streaming;
                                if eager_stream_redraw {
                                    view.draw(self)?;
                                }
                            }
                            StreamEvent::NativeToolCall {
                                request_id,
                                tool_name,
                                input,
                            } => {
                                let sender = match native_requests.claim(&request_id, provider.native_result_sender()) {
                                    Ok(sender) => sender,
                                    Err(error) => break Err(error),
                                };
                                let ctx = crate::tool::ToolContext {
                                    session_id: self.session_id().to_string(),
                                    message_id: self.session_id().to_string(),
                                    tool_call_id: request_id.clone(),
                                    working_dir: self.session.working_dir.as_deref().map(PathBuf::from),
                                    stdin_request_tx: None,
                                    graceful_shutdown_signal: None,
                                    execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
                                };
                                // Native callbacks can complete without a transcript tool block.
                                self.poke_timing.guard = Default::default();
                                self.status = ProcessingStatus::RunningTool(tool_name.clone());
                                let execute = receipts::execute_native(self.registry.clone(), sender, ctx, tool_name.clone(), input.clone());
                                let Some(result) = self.wait_inline(
                                    event_stream,
                                    bus_receiver.as_deref_mut(),
                                    |app| view.draw(app),
                                    None,
                                    execute,
                                ).await? else {
                                    return Ok(());
                                };
                                if let Err(mut error) = result {
                                    if error.is::<crate::tool::remote_exec::UnknownToolOutcome>() {
                                        self.checkpoint_uncertain_callback(request_id, tool_name, input, &mut error)?;
                                    }
                                    break Err(error);
                                }
                                self.status = ProcessingStatus::Streaming;
                            }
                        }
                        if self.checkpoint_inline_receipts(&mut text_content, &mut tool_calls, &mut sdk_tool_results)? {
                            inference.checkpoint(self);
                        }
                    }
                }
            };

            // Record before the interleave early-continue: an interrupted call
            // still consumed whatever the provider reported.
            self.settle_local_call(&call_usage);
            let stored_usage = crate::session::stored_token_usage(
                &call_usage,
                self.cost.remote_call.prompt_tokens,
                request_start.elapsed(),
                self.cost.remote_call.pricing,
            );
            crate::telemetry::record_simple_completion_usage(
                Some(&self.session.id),
                &provider_name,
                &model_at_request_start,
                crate::telemetry::UsageSource::Agent,
                call_usage,
            );

            let interrupted = self.cancel_requested || self.interleave_message.is_some();
            let result = stream_result.and_then(|()| {
                if interrupted {
                    return Ok(());
                }
                if !sdk_tool_results.is_empty() && !tool_calls.is_empty() {
                    anyhow::bail!(
                        "{INFERENCE_NO_REPLAY}: unmatched tool receipt, skipping local execution"
                    );
                }
                inference.prepare_calls(&mut tool_calls, &pending_tools, &mut executed)
            });
            if let Err(error) = result {
                inference.discard_drafts(self, false);
                self.clear_streaming_render_state();
                self.streaming.response_output.reset();
                self.stream_buffer.clear();
                self.streaming_tool_calls.clear();
                return Err(error);
            }
            if interrupted {
                // A streamed request without its final boundary is only a draft,
                // not evidence that a tool ran or should be repaired later.
                inference.discard_drafts(self, false);
                tool_calls.clear();
                if self.cancel_requested && !text_content.is_empty() {
                    text_content.push_str("\n\n[generation interrupted by user]");
                }
            } else {
                if let Some(sid) = response_session_id {
                    self.provider_session_id = Some(sid);
                }
                network_recovery.record_success();
            }

            // Add assistant message to history
            let mut content_blocks = Vec::new();
            if !provider_native_items.is_empty() {
                content_blocks.extend(provider_native_items.interleave(&text_content));
            } else if !text_content.is_empty() {
                content_blocks.push(ContentBlock::Text {
                    text: text_content.clone(),
                    cache_control: None,
                });
            }
            crate::message::push_reasoning_blocks(
                &mut content_blocks,
                &provider_name,
                &reasoning_content,
                Some(&reasoning_signature),
                store_reasoning_content,
            );
            for tc in &tool_calls {
                content_blocks.push(tc.to_tool_use_block());
            }

            let assistant_message_id = if !content_blocks.is_empty() {
                crate::telemetry::record_assistant_response();
                let content_clone = content_blocks.clone();
                self.add_provider_message(Message {
                    role: Role::Assistant,
                    content: content_blocks.into(),
                    timestamp: Some(chrono::Utc::now()),
                    tool_duration_ms: None,
                });
                let message_id = self.session.add_message_ext(
                    Role::Assistant,
                    content_clone,
                    None,
                    stored_usage,
                );
                let _ = self.session.save();
                Some(message_id)
            } else {
                None
            };

            if interrupted {
                self.commit_pending_streaming_assistant_message();
                if self.cancel_requested {
                    self.cancel_inline_turn();
                    return Ok(());
                }
                if let Some(message) = self.interleave_message.take() {
                    self.poke_timing.guard = Default::default();
                    let user = Message::user_with_images(
                        &message,
                        std::mem::take(&mut self.interleave_images),
                    );
                    self.session.add_message(Role::User, user.content.clone());
                    self.add_provider_message(user);
                    self.push_display_message(DisplayMessage::user(message));
                }
                self.clear_streaming_render_state();
                self.streaming_tool_calls.clear();
                self.stream_buffer.clear();
                continue 'turn_loop;
            }

            if let Some((encrypted_content, compacted_count)) = openai_native_compaction.take() {
                self.apply_openai_native_compaction(encrypted_content, compacted_count)?;
            }

            // Add remaining text to display
            let duration = self.display_turn_duration_secs();

            // Flush any remaining buffered text
            let ops = self.stream_buffer.flush();
            self.apply_stream_ops(ops);
            // The turn can finish with a reasoning region still open (reasoning
            // streamed but no answer text / explicit close followed). Close it as
            // a hard message boundary so the live-rendered reasoning is
            // anchored/retained instead of being silently stripped by
            // `collapse_reasoning_for_commit`.
            if self.reasoning_streaming {
                self.close_reasoning_region(None);
            }

            if tool_calls.is_empty() {
                // No tool calls - display full text_content
                if !text_content.is_empty() {
                    self.push_display_message(DisplayMessage {
                        role: "assistant".to_string(),
                        content: text_content.clone(),
                        tool_calls: vec![],
                        duration_secs: duration,
                        title: None,
                        tool_data: None,
                    });
                    self.push_turn_footer(duration);
                }
            } else {
                // Had tool calls - only display text that came AFTER the last tool
                // (text before each tool was already committed in ToolUseEnd handler)
                if !self.streaming.streaming_text.is_empty() {
                    let content =
                        self.collapse_reasoning_for_commit(self.streaming.streaming_text.clone());
                    if !content.trim().is_empty() {
                        self.push_display_message(DisplayMessage {
                            role: "assistant".to_string(),
                            content,
                            tool_calls: vec![],
                            duration_secs: duration,
                            title: None,
                            tool_data: None,
                        });
                    }
                }
                if self.has_streaming_footer_stats() {
                    self.push_turn_footer(duration);
                }
            }
            self.clear_streaming_render_state();
            self.stream_buffer.clear();
            self.streaming_tool_calls.clear();

            // A remote agent owns the continuation, including any generated images.
            if inference.provider_owned {
                break;
            }
            // If no tool calls, we're done
            if tool_calls.is_empty() {
                if !generated_image_contexts.is_empty() {
                    for blocks in generated_image_contexts.drain(..) {
                        self.add_provider_message(Message {
                            role: Role::User,
                            content: blocks.clone().into(),
                            timestamp: Some(chrono::Utc::now()),
                            tool_duration_ms: None,
                        });
                        self.session.add_message(Role::User, blocks);
                    }
                    let _ = self.session.save();
                    crate::logging::info(
                        "Continuing turn so model can inspect generated image visual context",
                    );
                    continue;
                }
                break;
            }

            // Execute tools with input handling (non-blocking)
            for tc in tool_calls {
                self.status = ProcessingStatus::RunningTool(tc.name.clone());
                self.observe_tool_call(&tc);
                if matches!(tc.name.as_str(), "memory") {
                    crate::memory::set_state(crate::tui::info_widget::MemoryState::Embedding);
                }
                view.draw(self)?;

                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| self.session.id.clone());

                // Execute locally
                let ctx = ToolContext {
                    session_id: self.session.id.clone(),
                    message_id: message_id.clone(),
                    tool_call_id: tc.id.clone(),
                    working_dir: self.session.working_dir.as_deref().map(PathBuf::from),
                    stdin_request_tx: None,
                    graceful_shutdown_signal: None,
                    execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
                };

                Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                    session_id: self.session.id.clone(),
                    message_id: message_id.clone(),
                    tool_call_id: tc.id.clone(),
                    tool_name: tc.name.clone(),
                    status: ToolStatus::Running,
                    intent: tc.intent.clone(),
                    title: None,
                }));

                // Make tool execution non-blocking - poll in select! so we can handle input
                // Clone registry to avoid borrow issues
                let registry = self.registry.clone();
                let tool_name = tc.name.clone();
                let tool_input = tc.input.clone();
                let tool_start = Instant::now();
                let _tool_work = crate::logging::watchdog::begin_work("turn.tool");
                crate::logging::watchdog::set_detail(format!("tool={tool_name}"));

                // Subscribe to bus for subagent status updates
                let mut bus_receiver = Bus::global().subscribe();
                self.subagent_status = None; // Clear previous status
                self.batch_progress = None; // Clear previous batch progress

                let Some(result) = self
                    .wait_inline(
                        event_stream,
                        Some(&mut bus_receiver),
                        |app| view.draw(app),
                        None,
                        registry.execute(&tool_name, tool_input, ctx),
                    )
                    .await?
                else {
                    return Ok(());
                };

                self.subagent_status = None; // Clear status after tool completes
                self.batch_progress = None; // Clear batch progress after tool completes
                let tool_duration_ms = tool_start.elapsed().as_millis() as u64;
                let mut stop = None;
                let (output, is_error, tool_title, blocks) = match result {
                    Ok(o) => {
                        Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                            session_id: self.session.id.clone(),
                            message_id: message_id.clone(),
                            tool_call_id: tc.id.clone(),
                            tool_name: tc.name.clone(),
                            status: ToolStatus::Completed,
                            intent: tc.intent.clone(),
                            title: o.title.clone(),
                        }));
                        let blocks = Message::tool_result(&tc.id, &o.output, false).content;
                        (o.output, false, o.title, blocks)
                    }
                    Err(mut e) => {
                        Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                            session_id: self.session.id.clone(),
                            message_id: message_id.clone(),
                            tool_call_id: tc.id.clone(),
                            tool_name: tc.name.clone(),
                            status: ToolStatus::Error,
                            intent: tc.intent.clone(),
                            title: None,
                        }));
                        let (output, blocks) = crate::agent::tool_error_result(&tc.id, &mut e);
                        if e.is::<crate::tool::remote_exec::UnknownToolOutcome>() {
                            stop = Some(e);
                        }
                        (output, true, None, blocks.into())
                    }
                };

                // Update the tool's DisplayMessage with the output
                let _ = self.replace_latest_tool_display_message(
                    &tc.id,
                    tool_title.clone(),
                    output.clone(),
                );

                self.set_latest_tool_duration(&tc.id, tool_duration_ms as f32 / 1000.0);
                self.add_provider_message(Message {
                    role: Role::User,
                    content: blocks.clone(),
                    timestamp: Some(chrono::Utc::now()),
                    tool_duration_ms: Some(tool_duration_ms),
                });
                self.session
                    .add_message_with_duration(Role::User, blocks, Some(tool_duration_ms));
                self.observe_tool_result(&tc, &output, is_error, tool_title.as_deref());
                self.note_tool_completed(&tc, is_error);
                self.note_todo_gate_result(&tc, &output, is_error);
                if let Some(error) = stop {
                    self.repair_missing_tool_outputs();
                    self.session.save().context(INFERENCE_NO_REPLAY)?;
                    return Err(error);
                }
                self.session.save().context(INFERENCE_NO_REPLAY)?;
            }

            if !generated_image_contexts.is_empty() {
                for blocks in generated_image_contexts.drain(..) {
                    self.add_provider_message(Message {
                        role: Role::User,
                        content: blocks.clone().into(),
                        timestamp: Some(chrono::Utc::now()),
                        tool_duration_ms: None,
                    });
                    self.session.add_message(Role::User, blocks);
                }
                let _ = self.session.save();
            }
        }

        super::commands::maybe_trigger_autoreview_local(self);
        super::commands::maybe_trigger_autojudge_local(self);
        Ok(())
    }
}

#[cfg(test)]
#[path = "keyed_tool_tests.rs"]
mod keyed_tool_tests;

#[cfg(test)]
#[path = "turn_recovery_tests.rs"]
mod recovery_tests;
