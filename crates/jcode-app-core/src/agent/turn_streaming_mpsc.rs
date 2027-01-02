use super::messages::AttemptUsage;
use super::response_recovery::MalformedToolCallInfo;
use super::*;

use super::streaming::StreamUsageRecorder;

/// Only these tools may use local execution when an SDK supplies no receipt.
pub const JCODE_NATIVE_TOOLS: &[&str] = &["selfdev", "desktop_selfdev", "communicate"];

#[path = "tool_handoff.rs"]
mod tool_handoff;
use tool_handoff::{
    auto_background_allowed, incomplete_turn_stop, reload_interrupted_tool_result,
    wait_for_tool_handoff,
};
pub(super) use tool_handoff::{execute_with_background, has_user_prompt, requires_receipt};
#[path = "stream_request_preparation.rs"]
mod stream_request_preparation;

pub(super) use turn_network_recovery_mpsc::NetworkRecoveryAction;
#[path = "turn_network_recovery_mpsc.rs"]
mod turn_network_recovery_mpsc;

impl AttemptUsage {
    fn live_event(
        &self,
        budget: usize,
        cache_write_ttls: Option<jcode_message_types::CacheWriteTtls>,
    ) -> ServerEvent {
        let [input, output, cache_read_input, cache_creation_input] = self.counters();
        ServerEvent::TokenUsage {
            input: input.unwrap_or(0),
            output: output.unwrap_or(0),
            response_only: self.mirror,
            prompt_tokens: self.prompt_tokens,
            cache_read_input,
            cache_creation_input,
            cache_write_ttls,
            effective_budget: Some(budget),
            pricing: self.pricing(),
        }
    }
}

impl Agent {
    #[cfg(test)]
    pub(super) async fn run_turn_streaming_mpsc(
        &mut self,
        raw_event_tx: mpsc::UnboundedSender<ServerEvent>,
    ) -> Result<()> {
        self.run_reserved_turn_streaming_mpsc(&self.claim_server_turn()?, raw_event_tx)
            .await
    }

    pub(super) async fn run_reserved_turn_streaming_mpsc(
        &mut self,
        lease: &TurnLease,
        raw_event_tx: mpsc::UnboundedSender<ServerEvent>,
    ) -> Result<()> {
        // Holds streamed text back while no attached client is focused. Every
        // other event flushes it first, and so does dropping this on return.
        let event_tx =
            crate::stream_batching::BatchingSender::new(raw_event_tx, self.session.id.clone());
        let _runtime_activity =
            crate::runtime_activity::global().try_enter_session(&self.session.id)?;
        self.ensure_session_lease()?;
        self.set_log_context();
        let usage_turn_id = self.model_usage_turn_id();
        // Mark this session as actively streaming for presence UIs (e.g. the
        // macOS menu bar indicator). Cleared automatically on every exit path.
        let _streaming_guard = crate::session::StreamingGuard::new(self.session.id.clone());
        // Register this turn's cancel signal in the process-global registry so
        // a cancel routed through *any* control handle for this session (even a
        // stale one built for a different agent object, e.g. after a
        // reattach/reload) aborts this in-flight stream immediately (issue #428).
        let _turn_cancel_guard = crate::turn_cancel_registry::register_active_turn(
            &self.session.id,
            self.graceful_shutdown.clone(),
        );
        let trace = trace_enabled();
        let mut context_limit_retries = 0u32;
        let mut incomplete_continuations = 0u32;
        let mut empty_post_tool_continuations = 0u32;
        let mut fable_guardrail_reconsiderations = 0u32;
        let mut consecutive_malformed_tool_rounds = 0u32;
        let mut receipts = super::streaming::ToolReceipts::for_turn();
        let mut preview_omission_recorded = false;
        let mut network_recovery = crate::network_retry::NetworkRecoveryTracker::new();

        'turn_loop: loop {
            self.ensure_creation_policy_provider()?;
            // Never open a new provider request after a cancel. Several paths
            // `continue` this loop (compaction retry, incomplete/stranded
            // continuation, empty-response recovery, soft-interrupt injection),
            // and without this check an Esc that landed during a stream could
            // be followed by another full request, which looks to the user like
            // the interrupt was ignored (issue #732, regression of #428).
            if lease.was_interrupted(&self.graceful_shutdown) {
                logging::info("Cancel observed at turn-loop head - not starting another request");
                break;
            }
            if let Some(block) = self.session.migration_lease_block() {
                logging::info(&format!(
                    "Session migrated mid-turn - stopping local turn loop: {block}"
                ));
                break;
            }
            let repaired = self.repair_missing_tool_outputs();
            if repaired > 0 {
                logging::warn(&format!(
                    "Recovered {} missing tool output(s) before API call",
                    repaired
                ));
            }
            let (tools, split_prompt, messages) = self.prepare_stream_request(&event_tx).await;
            if self.provider.owns_agent_loop() && messages.is_empty() {
                break;
            }

            let messages =
                crate::message::video::request_snapshot(messages, self.provider.as_ref())?;
            let messages: std::sync::Arc<[Message]> = messages.into();
            // Non-blocking memory: uses pending result from last turn, spawns check for next turn
            let memory_pending = if self.provider.owns_agent_loop() {
                None
            } else {
                self.build_memory_prompt_nonblocking_shared(
                    std::sync::Arc::clone(&messages),
                    Some(std::sync::Arc::new({
                        let event_tx = event_tx.raw().clone();
                        move |event| {
                            let _ = event_tx.send(event);
                        }
                    })),
                )
            };
            // Use split prompt for better caching - static content cached, dynamic not
            self.log_prompt_prefix_accounting(&split_prompt, &tools);

            // Check for client-side cache violations before memory injection.
            // Memory is an ephemeral suffix that changes each turn; tracking it would cause
            // false-positive violations every turn (prior turn's memory ≠ current history prefix).
            self.record_client_cache_request(&messages);

            // `messages` now owns the provider-facing request snapshot. Do not
            // retain the session's second, derived copy for the entire network
            // wait and response stream.
            self.session.release_provider_messages_cache();

            let mut cache_signature_messages =
                if crate::config::config().features.message_timestamps {
                    Message::with_timestamps(&messages)
                } else {
                    messages.iter().cloned().collect()
                };
            let mut ephemeral_signature_messages = Vec::new();

            // Inject memory as a user message at the end (preserves cache prefix)
            let mut messages_with_memory: Vec<Message> = messages.iter().cloned().collect();
            if let Some(memory) = memory_pending.as_ref() {
                let memory_count = memory.count.max(1);
                let computed_age_ms = memory.computed_at.elapsed().as_millis() as u64;
                crate::memory::record_injected_prompt(
                    &memory.prompt,
                    memory_count,
                    computed_age_ms,
                );
                self.record_memory_injection_in_session(memory);
                let _ = event_tx.send(ServerEvent::MemoryInjected {
                    count: memory_count,
                    prompt: memory.prompt.clone(),
                    display_prompt: memory.display_prompt.clone(),
                    prompt_chars: memory.prompt.chars().count(),
                    computed_age_ms,
                });
                let (memory_msg, persisted) = self.prepare_memory_injection_message(memory);
                if !persisted {
                    ephemeral_signature_messages.push(memory_msg.clone());
                } else {
                    cache_signature_messages.push(memory_msg.clone());
                }
                messages_with_memory.push(memory_msg);
            }
            // Surface background plan-limit hits once so the user sees the
            // upgrade prompt in the reply (see turn_loops for rationale).
            if let Some(notice) = (self.memory_enabled && !self.provider.owns_agent_loop())
                .then(crate::subscription_notice::take)
                .flatten()
            {
                crate::subscription_notice::show_upgrade_card(&notice, &self.session.id);
                let reminder = Message::user(&Self::plan_limit_reminder(&notice));
                ephemeral_signature_messages.push(reminder.clone());
                messages_with_memory.push(reminder);
            }

            logging::info(&format!(
                "API call starting: {} messages, {} tools",
                messages_with_memory.len(),
                tools.len()
            ));
            let api_start = Instant::now();

            let stamped = (crate::config::config().features.message_timestamps
                && !self.provider.owns_agent_loop())
            .then(|| Message::with_timestamps(&messages_with_memory));
            let send_messages = stamped.as_deref().unwrap_or(&messages_with_memory);
            let prompt_has_recent_tool_result = Self::messages_end_with_tool_result(send_messages);
            let provider = Arc::clone(&self.provider);
            // Capture the model id the request was issued with. A provider may
            // transparently switch models mid-request (e.g. Anthropic's retired
            // `claude-fable-5` falls back to `claude-opus-4-8`). When that
            // happens the provider mutates its own model state, but the session
            // and clients still believe they are on the originally requested
            // model. Compare against this after the stream so we can emit a
            // `ModelChanged` and resync the UI/context-limit.
            let model_at_request_start = provider.model().to_string();
            let serving_identity = || {
                (
                    provider.active_resolved_credential(),
                    provider.serving_oauth_account_label(),
                    crate::server::provider_oauth_email(provider.as_ref()),
                )
            };
            let mut reported_identity = serving_identity();
            let publish_identity = |model, identity| {
                let (resolved_credential, provider_oauth_account_label, provider_oauth_email) =
                    identity;
                if event_tx
                    .send(ServerEvent::ModelChanged {
                        id: 0,
                        model,
                        provider_name: Some(provider.display_name()),
                        context_window: Some(provider.context_window() as u64),
                        error: None,
                        resolved_credential,
                        provider_oauth_email,
                        provider_oauth_account_label,
                        reasoning_effort: provider.reasoning_effort(),
                    })
                    .is_err()
                {
                    logging::debug("Client disconnected before the serving identity update");
                }
            };
            let resume_session_id = self.provider_session_id.clone();
            self.last_status_detail = None;
            // Hash the whole system prompt, not only the static block.
            // Providers place the dynamic block ahead of the transcript (in
            // the system param or right after the latest user prompt), so a
            // change there is a harness-caused miss and must be attributed.
            let system_signature_text = if split_prompt.dynamic_part.is_empty() {
                std::borrow::Cow::Borrowed(split_prompt.static_part.as_str())
            } else {
                std::borrow::Cow::Owned(format!(
                    "{}\n\n{}",
                    split_prompt.static_part, split_prompt.dynamic_part
                ))
            };
            let kv_request = kv_cache_request_event(
                &cache_signature_messages,
                &tools,
                &system_signature_text,
                &ephemeral_signature_messages,
            );
            drop(system_signature_text);
            self.begin_kv_cache_monitor_request(&kv_request, &model_at_request_start);
            if let Err(error) = event_tx.send(kv_request) {
                logging::debug(&format!("KV request event receiver disconnected: {error}"));
            }
            // These vectors are only needed to build the cache telemetry event.
            // Explicitly release their deeply cloned transcript strings before
            // waiting for the provider stream.
            drop(cache_signature_messages);
            drop(ephemeral_signature_messages);
            let mut usage = AttemptUsage::for_agent(self);
            let mut keepalive = stream_keepalive_ticker();
            let hosted = crate::serverless_client::continuity::Tracking::new(
                &self.session,
                provider.name(),
                lease.hosted.as_ref(),
            )?;
            let mut stream = {
                provider.set_session_id(&self.session.id);
                provider.set_soft_interrupt_queue(self.soft_interrupt_queue());
                let mut complete_future = std::pin::pin!(hosted.bind(provider.complete_split(
                    send_messages,
                    &tools,
                    &split_prompt.static_part,
                    &split_prompt.dynamic_part,
                    resume_session_id.as_deref(),
                )));
                loop {
                    tokio::select! {
                        _ = keepalive.tick() => {
                            send_stream_keepalive_mpsc(event_tx.raw());
                        }
                        _ = self.graceful_shutdown.notified() => {
                            logging::info(
                                "Graceful shutdown/cancel before API stream opened - stopping turn",
                            );
                            return Ok(());
                        }
                        result = &mut complete_future => {
                            self.sync_bound_account_route();
                            match result {
                                Ok(stream) => break stream,
                                Err(e) if self.provider.owns_agent_loop() => {
                                    self.checkpoint_relay_error(&crate::util::format_error_chain(&e));
                                    return Err(e);
                                }
                                Err(e) if self.provider.handles_tools_internally() => {
                                    return Err(e.context(crate::network_retry::INFERENCE_NO_REPLAY));
                                }
                                Err(e) => {
                                    let err_chain = crate::util::format_error_chain(&e);
                                    if self.try_auto_compact_after_context_limit(&err_chain) {
                                        self.record_failed_account_route(&err_chain);
                                        context_limit_retries += 1;
                                        if context_limit_retries > Self::MAX_CONTEXT_LIMIT_RETRIES {
                                            logging::warn(
                                                "Context-limit compaction retry limit reached; giving up",
                                            );
                                            let _ = event_tx.send(ServerEvent::TurnStopped {
                                                reason: crate::protocol::TurnStopReason::LimitReached,
                                                message: format!("Context limit exceeded after {} compaction retries", Self::MAX_CONTEXT_LIMIT_RETRIES),
                                                provider_stop_reason: None,
                                            });
                                            return Err(anyhow::anyhow!(
                                                "Context limit exceeded after {} compaction retries",
                                                Self::MAX_CONTEXT_LIMIT_RETRIES
                                            ));
                                        }
                                        let _ = event_tx.send(self.take_recovery_compaction_event());
                                        continue 'turn_loop;
                                    }
                                    if let Some(reason) =
                                        crate::network_retry::classify_network_interruption(
                                            e.as_ref(),
                                        )
                                    {
                                        match self
                                            .wait_for_network_recovery_mpsc(
                                                &mut network_recovery,
                                                &reason,
                                                &err_chain,
                                                false,
                                                false,
                                                &event_tx,
                                            )
                                            .await
                                        {
                                            NetworkRecoveryAction::Retry => continue 'turn_loop,
                                            NetworkRecoveryAction::Cancelled => return Ok(()),
                                            NetworkRecoveryAction::GiveUp => {}
                                        }
                                    }
                                    self.record_failed_account_route(&err_chain);
                                    return Err(e);
                                }
                            }
                        }
                    }
                }
            };

            // `complete_split` has consumed the request and returned an owned
            // response stream. Keeping these full transcript snapshots alive
            // while tokens arrive needlessly multiplies active-session memory.
            drop(stamped);
            drop(messages_with_memory);
            drop(memory_pending);
            drop(messages);
            drop(split_prompt);

            logging::info(&format!(
                "API stream opened in {:.2}s",
                api_start.elapsed().as_secs_f64()
            ));
            log_agent_provider_stream_lifecycle(
                logging::LogLevel::Info,
                self,
                "stream_opened",
                api_start,
                vec![("mode", "mpsc".to_string())],
            );

            let mut text_content = String::new();
            // Inline swarm worker output tap: publish a throttled tail of the
            // in-progress assistant text to the bus so a coordinator can render
            // a live inline gallery viewport.
            let inline_output_tap = self.inline_output_tap();
            let mut inline_tap_last = Instant::now()
                .checked_sub(std::time::Duration::from_millis(1000))
                .unwrap_or_else(Instant::now);
            // Throttled "this session is alive" marks while tokens stream, so
            // swarm status can distinguish a busy worker from a dead one
            // without paying a registry lock per token.
            let mut activity_mark_last = Instant::now()
                .checked_sub(std::time::Duration::from_secs(10))
                .unwrap_or_else(Instant::now);
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut current_tool: Option<String> = None;
            let mut streaming_tools: HashMap<String, (ToolCall, String)> = HashMap::new();
            let mut generated_image_contexts: Vec<Vec<ContentBlock>> = Vec::new();
            let mut last_published_usage = None;
            let mut cache_write_ttls = None;
            let mut usage_recorder = StreamUsageRecorder::new(&self.session.id);
            let mut serving_auth = None;
            let mut saw_message_end = false;
            let mut executed_native_tool = false;
            let mut retry_after_network_recovery = false;
            let mut stop_reason: Option<String> = None;
            let mut sdk_tool_results: std::collections::HashMap<String, (String, bool)> =
                std::collections::HashMap::new();
            let provider_name = self.provider.name().to_string();
            let store_reasoning_content = !self.provider.relays_remote_agent_activity()
                && crate::provider::stores_reasoning_content_for_context(&provider_name);
            let mut reasoning =
                crate::message::StreamedReasoning::new(&provider_name, store_reasoning_content);
            // Whether a live reasoning region is currently streaming to the client.
            // Raw reasoning deltas are sent as `ReasoningDelta`; the client owns the
            // dim/italic styling and live partial-line rendering. We close the region
            // (via `ReasoningDone`) before real output or a tool call begins.
            let mut reasoning_open = false;
            // Last time hidden (non-displayed) reasoning activity was relayed
            // to clients as a keepalive; throttles issue #451 keepalives.
            let mut hidden_activity_last = Instant::now();
            // Provider-executed tool items (e.g. native web search), stored
            // verbatim at their position in the response for exact replay.
            let mut provider_native_items =
                jcode_message_types::provider_native::ProviderNativeItems::default();
            let mut provider_native_tracker =
                jcode_message_types::provider_native::ProviderNativeTracker::default();
            let mut openai_native_compaction: Option<(String, usize, Option<u64>, String)> = None;
            let mut tool_id_to_name: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();

            let mut retry_after_compaction = false;
            let mut keepalive = stream_keepalive_ticker();
            loop {
                let next_event = std::pin::pin!(stream.next());
                let event = tokio::select! {
                    _ = keepalive.tick() => {
                        send_stream_keepalive_mpsc(event_tx.raw());
                        continue;
                    }
                    _ = async {
                        match event_tx.deadline() {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        event_tx.flush();
                        continue;
                    }
                    _ = self.graceful_shutdown.notified() => {
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Warn,
                            self,
                            "stream_cancelled",
                            api_start,
                            vec![
                                ("mode", "mpsc".to_string()),
                                ("reason", "graceful_shutdown".to_string()),
                            ],
                        );
                        logging::info(
                            "Graceful shutdown/cancel while waiting for API stream event - stopping stream",
                        );
                        break;
                    }
                    event = next_event => event,
                };

                if activity_mark_last.elapsed() >= std::time::Duration::from_secs(2) {
                    activity_mark_last = Instant::now();
                    crate::session_metrics::record_activity(&self.session.id);
                }
                let Some(event) = event else {
                    log_agent_provider_stream_lifecycle(
                        if saw_message_end {
                            logging::LogLevel::Info
                        } else {
                            logging::LogLevel::Warn
                        },
                        self,
                        "stream_eof",
                        api_start,
                        vec![
                            ("mode", "mpsc".to_string()),
                            ("saw_message_end", saw_message_end.to_string()),
                        ],
                    );
                    let has_partial_output = !text_content.is_empty()
                        || !tool_calls.is_empty()
                        || !streaming_tools.is_empty()
                        || reasoning_open
                        || !reasoning.text().is_empty()
                        || !provider_native_items.is_empty();
                    if !saw_message_end
                        && !self.provider.owns_agent_loop()
                        && !executed_native_tool
                        && !self.provider.handles_tools_internally()
                        && !self.is_graceful_shutdown()
                    {
                        match self
                            .wait_for_network_recovery_mpsc(
                                &mut network_recovery,
                                "stream ended unexpectedly without message completion",
                                "stream EOF before message_end",
                                true,
                                has_partial_output,
                                &event_tx,
                            )
                            .await
                        {
                            NetworkRecoveryAction::Retry => {
                                retry_after_network_recovery = true;
                                break;
                            }
                            NetworkRecoveryAction::Cancelled => return Ok(()),
                            NetworkRecoveryAction::GiveUp => {}
                        }
                    }
                    break;
                };
                let event = match self.prepare_stream_item(
                    event,
                    executed_native_tool || saw_message_end,
                    &mut text_content,
                    &mut tool_calls,
                    &mut sdk_tool_results,
                    Some(&event_tx),
                ) {
                    Ok(event) => event,
                    Err(e) if self.provider.owns_agent_loop() => {
                        usage_recorder.finish();
                        self.checkpoint_relay_error(&crate::util::format_error_chain(&e));
                        return Err(e);
                    }
                    Err(e) => {
                        usage_recorder.finish();
                        let err_str = crate::util::format_error_chain(&e);
                        if self.try_auto_compact_after_context_limit(&err_str) {
                            self.record_failed_account_route(&err_str);
                            log_agent_provider_stream_lifecycle(
                                logging::LogLevel::Warn,
                                self,
                                "stream_error_retry_after_compaction",
                                api_start,
                                vec![
                                    ("mode", "mpsc".to_string()),
                                    ("error", err_str.clone()),
                                    (
                                        "context_limit_retries",
                                        (context_limit_retries + 1).to_string(),
                                    ),
                                ],
                            );
                            context_limit_retries += 1;
                            if context_limit_retries > Self::MAX_CONTEXT_LIMIT_RETRIES {
                                logging::warn(
                                    "Context-limit compaction retry limit reached; giving up",
                                );
                                let _ = event_tx.send(ServerEvent::TurnStopped {
                                    reason: crate::protocol::TurnStopReason::LimitReached,
                                    message: format!(
                                        "Context limit exceeded after {} compaction retries",
                                        Self::MAX_CONTEXT_LIMIT_RETRIES
                                    ),
                                    provider_stop_reason: None,
                                });
                                return Err(anyhow::anyhow!(
                                    "Context limit exceeded after {} compaction retries",
                                    Self::MAX_CONTEXT_LIMIT_RETRIES
                                ));
                            }
                            retry_after_compaction = true;
                            if !text_content.is_empty()
                                || !tool_calls.is_empty()
                                || !streaming_tools.is_empty()
                                || reasoning_open
                                || !reasoning.text().is_empty()
                            {
                                let _ = event_tx.send(ServerEvent::RetryRollback {
                                    attempt: context_limit_retries + 1,
                                    max: Self::MAX_CONTEXT_LIMIT_RETRIES + 1,
                                });
                            }
                            let _ = event_tx.send(self.take_recovery_compaction_event());
                            break;
                        }
                        if let Some(reason) = self.stream_interruption(&e) {
                            let has_partial_output = !text_content.is_empty()
                                || !tool_calls.is_empty()
                                || !streaming_tools.is_empty()
                                || reasoning_open
                                || !reasoning.text().is_empty()
                                || !provider_native_items.is_empty();
                            match self
                                .wait_for_network_recovery_mpsc(
                                    &mut network_recovery,
                                    &reason,
                                    &err_str,
                                    false,
                                    has_partial_output,
                                    &event_tx,
                                )
                                .await
                            {
                                NetworkRecoveryAction::Retry => {
                                    retry_after_network_recovery = true;
                                    break;
                                }
                                NetworkRecoveryAction::Cancelled => return Ok(()),
                                NetworkRecoveryAction::GiveUp => {}
                            }
                        }
                        self.record_failed_account_route(&err_str);
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Error,
                            self,
                            "stream_error",
                            api_start,
                            vec![("mode", "mpsc".to_string()), ("error", err_str)],
                        );
                        return Err(e);
                    }
                };

                receipts.observe(&event, saw_message_end)?;
                executed_native_tool |= crate::network_retry::stream_event_commits_work(&event);
                let input_tool_id = match &event {
                    StreamEvent::ToolInputDeltaFor { id, .. }
                    | StreamEvent::ToolUseEndFor { id } => Some(id.clone()),
                    _ => current_tool.clone(),
                };
                match event {
                    StreamEvent::ThinkingStart => {
                        // Reasoning tokens are counted in provider output usage even when
                        // `display.show_thinking` hides the text. Let remote clients start
                        // their TPS timer without forcing hidden reasoning into the transcript.
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: crate::message::ConnectionPhase::Streaming.to_string(),
                        });
                    }
                    StreamEvent::ThinkingEnd => {
                        reasoning.end_block(text_content.len(), &mut provider_native_items);
                    }
                    StreamEvent::ThinkingSignatureDelta(signature) => {
                        reasoning.push_signature(&signature);
                    }
                    StreamEvent::ThinkingDelta(thinking_text) => {
                        // Always stream reasoning to clients. Whether to *render*
                        // it is a per-client presentation choice (the TUI keys off
                        // `display.reasoning_display`, the desktops off their own
                        // mode); gating it here would let one shared daemon config
                        // decide what every attached client is allowed to see.
                        if !thinking_text.is_empty() {
                            reasoning_open = true;
                            let _ = event_tx.send(ServerEvent::ReasoningDelta {
                                text: thinking_text.clone(),
                            });
                        } else if hidden_activity_last.elapsed()
                            >= std::time::Duration::from_secs(5)
                        {
                            // An empty delta carries provider activity but no
                            // event, so a long silent thinking phase would look
                            // identical to a dead connection and the client stall
                            // guard would cancel a healthy stream (issue #451).
                            hidden_activity_last = Instant::now();
                            send_stream_keepalive_mpsc(event_tx.raw());
                        }
                        // Always capture reasoning text so it can be persisted as a
                        // history-only trace, regardless of provider replay support.
                        reasoning.push_text(&thinking_text);
                    }
                    StreamEvent::ThinkingDone { duration_secs } => {
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: Some(duration_secs),
                            });
                        }
                    }
                    StreamEvent::TextDone => {
                        let _ = event_tx.send(ServerEvent::TextDone);
                    }
                    StreamEvent::TextSuffixReplace { old_text, new_text } => {
                        if provider_native_items.replace_text_suffix(
                            &mut text_content,
                            &old_text,
                            &new_text,
                        ) {
                            if inline_output_tap {
                                self.inline_tail.set_live(&text_content);
                                self.publish_inline_tail();
                            }
                            let _ = event_tx
                                .send(ServerEvent::TextSuffixReplace { old_text, new_text });
                        }
                    }
                    StreamEvent::ProviderNative { provider, item } => {
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        use jcode_message_types::provider_native::{
                            PROVIDER_NATIVE_OPENAI, provider_native_display,
                        };
                        if let Some(display) = provider_native_display(&provider, &item) {
                            let already_open = provider_native_tracker.is_started(&display.id);
                            let display = provider_native_tracker.track_display(display);
                            if !already_open {
                                let _ = event_tx.send(ServerEvent::ToolStart {
                                    id: display.id.clone(),
                                    name: display.name.clone(),
                                });
                                tool_id_to_name.insert(display.id.clone(), display.name.clone());
                            }
                            // ToolInput is append-only and ToolExec closes the argument
                            // stream. OpenAI's added snapshot is a timing signal, not
                            // the authoritative input. Anthropic sends input at start.
                            let input_ready = if provider == PROVIDER_NATIVE_OPENAI {
                                display.output.is_some()
                            } else {
                                !already_open
                            };
                            if input_ready {
                                if let Some(input) = display.input
                                    && !input.is_null()
                                    && !input.as_object().is_some_and(|o| o.is_empty())
                                {
                                    let _ = event_tx.send(ServerEvent::ToolInput {
                                        id: Some(display.id.clone()),
                                        delta: input.to_string(),
                                    });
                                }
                                let _ = event_tx.send(ServerEvent::ToolExec {
                                    id: display.id.clone(),
                                    name: display.name.clone(),
                                });
                            }
                            if let Some(output) = display.output {
                                let _ = event_tx.send(ServerEvent::ToolDone {
                                    id: display.id,
                                    name: display.name,
                                    output,
                                    error: display
                                        .is_error
                                        .then(|| "Provider tool error".to_string()),
                                });
                            }
                        }
                        provider_native_items.push(text_content.len(), provider, item);
                    }
                    StreamEvent::TextDelta(text) => {
                        // Close any open reasoning region before real output so the
                        // answer renders as a normal paragraph rather than as reasoning.
                        if reasoning_open && !text.trim().is_empty() {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        text_content.push_str(&text);
                        if inline_output_tap {
                            self.inline_tail.set_live(&text_content);
                            if inline_tap_last.elapsed() >= std::time::Duration::from_millis(200) {
                                inline_tap_last = Instant::now();
                                self.publish_inline_tail();
                            }
                        }
                        let _ = event_tx.send(ServerEvent::TextDelta { text: text.clone() });
                        if self.is_graceful_shutdown() {
                            logging::info(
                                "Graceful shutdown during streaming - checkpointing partial response",
                            );
                            let _ = event_tx.send(ServerEvent::TextDelta {
                                text: "\n\n[generation interrupted - server reloading]".to_string(),
                            });
                            text_content
                                .push_str("\n\n[generation interrupted - server reloading]");
                            break;
                        }
                    }
                    StreamEvent::ToolUseStart { id, name } => {
                        if streaming_tools
                            .get(&id)
                            .is_some_and(|(tc, _)| tc.name == name)
                        {
                            continue;
                        }
                        anyhow::ensure!(
                            !streaming_tools.contains_key(&id)
                                && !tool_calls.iter().any(|tool: &ToolCall| tool.id == id),
                            "{}: duplicate tool ID",
                            crate::network_retry::INFERENCE_NO_REPLAY
                        );
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        let _ = event_tx.send(ServerEvent::ToolStart {
                            id: id.clone(),
                            name: name.clone(),
                        });
                        tool_id_to_name.insert(id.clone(), name.clone());
                        current_tool = Some(id.clone());
                        streaming_tools.entry(id.clone()).or_insert_with(|| {
                            (
                                ToolCall {
                                    id,
                                    name,
                                    input: serde_json::Value::Null,
                                    intent: None,
                                    thought_signature: None,
                                },
                                String::new(),
                            )
                        });
                    }
                    StreamEvent::ToolInputDelta(delta)
                    | StreamEvent::ToolInputDeltaFor { delta, .. } => {
                        let _ = event_tx.send(ServerEvent::ToolInput {
                            id: input_tool_id.clone(),
                            delta: delta.clone(),
                        });
                        if let Some((_, input)) = input_tool_id
                            .as_ref()
                            .and_then(|id| streaming_tools.get_mut(id))
                        {
                            input.push_str(&delta);
                        }
                    }
                    StreamEvent::ToolUseEnd | StreamEvent::ToolUseEndFor { .. } => {
                        if let Some((mut tool, current_tool_input)) = input_tool_id
                            .as_ref()
                            .and_then(|id| streaming_tools.remove(id))
                        {
                            tool.input =
                                ToolCall::parse_streamed_input_to_object(&current_tool_input);
                            tool.refresh_intent_from_input();

                            let _ = event_tx.send(ServerEvent::ToolExec {
                                id: tool.id.clone(),
                                name: tool.name.clone(),
                            });

                            tool_calls.push(tool);
                            if current_tool == input_tool_id {
                                current_tool = None;
                            }
                        }
                    }
                    StreamEvent::ToolUseSignatureFor { id, signature } => {
                        if !signature.is_empty() {
                            if let Some((tool, _)) = streaming_tools.get_mut(&id) {
                                tool.thought_signature = Some(signature);
                            } else if let Some(tool) =
                                tool_calls.iter_mut().find(|tool| tool.id == id)
                            {
                                tool.thought_signature = Some(signature);
                            }
                        }
                    }
                    StreamEvent::ToolUseSignature(signature) => {
                        // Attach Gemini 3 thought signature to the most recent
                        // tool call so it can be persisted and replayed.
                        if let Some(tool) = tool_calls.last_mut()
                            && !signature.is_empty()
                        {
                            tool.thought_signature = Some(signature);
                        }
                    }
                    StreamEvent::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        let tool_name = tool_id_to_name
                            .get(&tool_use_id)
                            .cloned()
                            .unwrap_or_default();
                        let _ = event_tx.send(ServerEvent::ToolDone {
                            id: tool_use_id.clone(),
                            name: tool_name,
                            output: content.clone(),
                            error: if is_error {
                                Some("Tool error".to_string())
                            } else {
                                None
                            },
                        });
                        sdk_tool_results.insert(tool_use_id, (content, is_error));
                        self.checkpoint_receipts(
                            &mut text_content,
                            &mut tool_calls,
                            &mut sdk_tool_results,
                            Some(&event_tx),
                        )?;
                    }
                    StreamEvent::GeneratedImage {
                        id,
                        path,
                        metadata_path,
                        output_format,
                        revised_prompt,
                    } => {
                        let rendered_image = crate::message::generated_image_rendered_image(
                            &id,
                            &path,
                            &output_format,
                        );
                        if self.provider.supports_image_input() {
                            if let Some(blocks) =
                                crate::message::generated_image_visual_context_blocks(
                                    &path,
                                    metadata_path.as_deref(),
                                    &output_format,
                                    revised_prompt.as_deref(),
                                )
                            {
                                generated_image_contexts.push(blocks);
                            } else {
                                crate::logging::warn(&format!(
                                    "Generated image was not attached as visual context: {}",
                                    path
                                ));
                            }
                        }
                        let _ = event_tx.send(ServerEvent::GeneratedImage {
                            id,
                            path,
                            metadata_path,
                            output_format,
                            revised_prompt,
                        });
                        if let Some(image) = rendered_image {
                            let _ = event_tx.send(ServerEvent::SidePaneImages {
                                session_id: self.session.id.clone(),
                                images: vec![image],
                            });
                        }
                    }
                    StreamEvent::CacheWriteTtls(ttls) => cache_write_ttls = Some(ttls),
                    StreamEvent::InputIncludesCache(inclusive) => usage.observe_layout(inclusive),
                    StreamEvent::MeteredCost(nanos) => usage.observe_cost(nanos),
                    StreamEvent::TokenUsage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    } => {
                        let accepted = usage.observe(
                            &mut usage_recorder,
                            input_tokens,
                            output_tokens,
                            cache_read_input_tokens,
                            cache_creation_input_tokens,
                        );
                        // Don't hold output updates until the provider reports
                        // its prompt. Use the same wire zero as the final flush,
                        // never a previous request's context or session totals.
                        if accepted && usage.has_output() {
                            // A model-only terminal can invalidate a progress or
                            // prior-turn account. Do not lag the usage snapshot.
                            if usage.mirror {
                                let identity = serving_identity();
                                if identity != reported_identity {
                                    reported_identity = identity;
                                    publish_identity(provider.model(), reported_identity.clone());
                                }
                            }
                            let budget = self.effective_context_budget().await;
                            last_published_usage =
                                Some((usage.pricing(), budget, cache_write_ttls));
                            let _ = event_tx.send(usage.live_event(budget, cache_write_ttls));
                        }
                    }
                    StreamEvent::CacheObservation(observation) => {
                        self.kv_cache_monitor.observe_wire(observation);
                    }
                    StreamEvent::ConnectionType { connection } => {
                        let cache = self.kv_cache_monitor.note_connection(&connection);
                        crate::telemetry::record_connection_type(&connection);
                        self.last_connection_type = Some(connection.clone());
                        let _ = event_tx.send(ServerEvent::ConnectionType { connection, cache });
                    }
                    StreamEvent::SoftInterruptRelayed {
                        content,
                        display_role,
                        client_ids,
                        local_attachments,
                    } => {
                        let event = self.record_relayed_soft_interrupt(
                            &hosted,
                            content,
                            display_role,
                            client_ids,
                            local_attachments.0,
                        );
                        let _ = event_tx.send(event);
                    }
                    StreamEvent::ConnectionPhase { phase } => {
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: phase.to_string(),
                        });
                    }
                    StreamEvent::StatusDetail { detail } => {
                        // A headless phone session has no TUI to surface this
                        // notice. Project it in the provisional status slot,
                        // never as a new message in the model conversation.
                        if detail == crate::message::video::PREVIEW_OMITTED
                            && !preview_omission_recorded
                            && self.provider.owns_agent_loop()
                        {
                            preview_omission_recorded = true;
                            self.session.record_replay_display_message(
                                "system",
                                None,
                                crate::message::video::PREVIEW_OMITTED,
                            );
                            self.persist_session_best_effort("video preview omission");
                        }
                        self.last_status_detail = Some(detail.clone());
                        let _ = event_tx.send(ServerEvent::StatusDetail { detail });
                    }
                    StreamEvent::ServiceTier { tier, requested } => {
                        let _ = event_tx.send(ServerEvent::ServiceTierReported { requested, tier });
                    }
                    StreamEvent::ServingAccount { .. } => {
                        // A hosted turn can span hours and many inferences. The
                        // provider applied the receipt before yielding this item.
                        // Do not wait for MessageEnd or change the requested pin.
                        // A future/opaque model id cannot identify the provider.
                        // Supply its family before the account so the router can
                        // mark the right row even on a legacy gateway.
                        let selected = provider.model();
                        if jcode_provider_core::core_provider_for_model(&selected).is_none()
                            && let Some(family) = provider.serving_provider()
                        {
                            let _ = event_tx.send(ServerEvent::UpstreamProvider {
                                provider: family,
                                auth_method: None,
                                model: Some(
                                    provider.serving_model().unwrap_or_else(|| selected.clone()),
                                ),
                            });
                        }
                        reported_identity = serving_identity();
                        publish_identity(selected, reported_identity.clone());
                    }
                    StreamEvent::ServingRoute { ref model, .. }
                    | StreamEvent::ResolvedModel { ref model } => {
                        if let StreamEvent::ServingRoute { auth_method, .. } = event {
                            serving_auth = Some(auth_method);
                        }
                        usage.observe_mobile_model(model, serving_auth);
                        // Only a provider's response model can refine usage.
                        // The accepted request is for display, never a pin.
                        if let Some(model) = jcode_provider_core::display_response_model(model) {
                            let _ = event_tx.send(ServerEvent::UpstreamProvider {
                                provider: provider
                                    .serving_provider()
                                    .unwrap_or_else(|| provider.display_name()),
                                model: Some(model.to_owned()),
                                auth_method: serving_auth,
                            });
                        }
                        if let StreamEvent::ResolvedModel { model } = event {
                            usage_recorder.resolve_model(model);
                        }
                    }
                    StreamEvent::RetryRollback { attempt, max } => {
                        serving_auth = None;
                        // Preserve reported usage from the failed attempt, but
                        // never let its model, counters or cost bleed into the retry.
                        usage_recorder.finish();
                        usage.rollback();
                        last_published_usage = None;
                        cache_write_ttls = None;
                        // A transient transport fault hit mid-stream after partial
                        // output was already emitted; the provider is replaying the
                        // request from the top. Discard everything accumulated for
                        // this attempt so the replay doesn't duplicate output, and
                        // tell the client to do the same.
                        logging::warn(&format!(
                            "Mid-stream retry rollback (attempt {}/{}): discarding partial output ({} text chars, {} tool calls)",
                            attempt,
                            max,
                            text_content.len(),
                            tool_calls.len(),
                        ));
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Warn,
                            self,
                            "retry_rollback",
                            api_start,
                            vec![
                                ("mode", "mpsc".to_string()),
                                ("attempt", attempt.to_string()),
                                ("max", max.to_string()),
                                ("text_chars", text_content.len().to_string()),
                                ("tool_calls", tool_calls.len().to_string()),
                            ],
                        );
                        text_content.clear();
                        if inline_output_tap {
                            // The provider replays from the top; drop the
                            // discarded partial from the live tail too.
                            self.inline_tail.clear_live();
                        }
                        tool_calls.clear();
                        current_tool = None;
                        streaming_tools.clear();
                        tool_id_to_name.clear();
                        sdk_tool_results.clear();
                        generated_image_contexts.clear();
                        reasoning.clear();
                        reasoning_open = false;
                        provider_native_items.clear();
                        provider_native_tracker.clear();
                        openai_native_compaction = None;
                        saw_message_end = false;
                        stop_reason = None;
                        let _ = event_tx.send(ServerEvent::RetryRollback { attempt, max });
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: crate::message::ConnectionPhase::Retrying { attempt, max }
                                .to_string(),
                        });
                    }
                    StreamEvent::MessageEnd {
                        stop_reason: reason,
                    } => {
                        saw_message_end = true;
                        if inline_output_tap {
                            // Fold the finished text into the rolling tail so
                            // it survives the next turn/continuation.
                            self.inline_tail.set_live(&text_content);
                            self.inline_tail.commit_live();
                        }
                        // Close any still-open reasoning region (e.g. a reasoning-only
                        // step) so the client flushes its live partial line.
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        if reason.is_some() {
                            stop_reason = reason;
                        }
                        let _ = event_tx.send(ServerEvent::MessageEnd {
                            stop_reason: stop_reason.clone(),
                        });
                        let _ = event_tx.send(ServerEvent::StatusDetail {
                            detail: crate::protocol::turn_step_detail(
                                "waiting for provider to close stream",
                            ),
                        });
                    }
                    StreamEvent::SessionId(sid) => {
                        // This is the *provider's* session id (Gemini/Claude
                        // CLI/Grok resume handle). It must never be forwarded
                        // as `ServerEvent::SessionId`: the client treats that
                        // event as the jcode session id and rebinds
                        // `remote_session_id` to it, so the next reload or
                        // reconnect resumes a session that does not exist and
                        // the user lands in an empty new session while the
                        // real transcript sits untouched on disk.
                        self.provider_session_id = Some(sid.clone());
                        self.session.provider_session_id = Some(sid);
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
                            openai_native_compaction.get_or_insert((
                                encrypted_content,
                                self.session.messages.len(),
                                pre_tokens,
                                trigger,
                            ));
                        }
                    }
                    StreamEvent::NativeToolCall {
                        request_id,
                        tool_name,
                        input,
                    } => {
                        anyhow::ensure!(
                            !streaming_tools.contains_key(&request_id)
                                && !tool_calls.iter().any(|tc| tc.id == request_id),
                            "{}: native call duplicates a drafted tool",
                            crate::network_retry::INFERENCE_NO_REPLAY
                        );
                        self.run_native_callback(&mut receipts, request_id, tool_name, input)
                            .await?;
                    }
                    StreamEvent::UpstreamProvider { provider } => {
                        self.last_upstream_provider = Some(provider.clone());
                        let _ = event_tx.send(ServerEvent::UpstreamProvider {
                            provider,
                            model: None,
                            auth_method: None,
                        });
                    }
                    // prepare_stream_item normalizes both error representations.
                    StreamEvent::Error {
                        message,
                        retry_after_secs,
                    } => {
                        return Err(StreamError::new(message, retry_after_secs).into());
                    }
                }
            }

            if saw_message_end {
                let _ = event_tx.send(ServerEvent::StatusDetail {
                    detail: crate::protocol::turn_step_detail(if tool_calls.is_empty() {
                        "saving response"
                    } else {
                        "saving response, preparing tools"
                    }),
                });
            }
            // The stream is over, so no timer will flush what is still held.
            event_tx.flush();
            usage_recorder.finish();
            if retry_after_compaction {
                log_agent_provider_stream_lifecycle(
                    logging::LogLevel::Info,
                    self,
                    "retry_after_compaction",
                    api_start,
                    vec![("mode", "mpsc".to_string())],
                );
                continue 'turn_loop;
            }
            if retry_after_network_recovery {
                log_agent_provider_stream_lifecycle(
                    logging::LogLevel::Info,
                    self,
                    "retry_after_network_recovery",
                    api_start,
                    vec![("mode", "mpsc".to_string())],
                );
                continue 'turn_loop;
            }
            self.checkpoint_receipts(
                &mut text_content,
                &mut tool_calls,
                &mut sdk_tool_results,
                Some(&event_tx),
            )?;
            if self.is_graceful_shutdown() {
                break 'turn_loop;
            }
            receipts.finish_attempt(
                self.provider.as_ref(),
                &mut tool_calls,
                saw_message_end,
                !streaming_tools.is_empty() || !sdk_tool_results.is_empty(),
                stop_reason.as_deref(),
            )?;
            // Opening a stream is not success: the provider can reject the
            // context in a later SSE error or terminate the body early.
            context_limit_retries = 0;
            network_recovery.record_success();

            let api_elapsed = usage.log_complete(
                self,
                api_start,
                vec![
                    ("mode", "mpsc".to_string()),
                    ("saw_message_end", saw_message_end.to_string()),
                    (
                        "stop_reason",
                        stop_reason.clone().unwrap_or_else(|| "none".to_string()),
                    ),
                ],
            );

            // Even a silent accepted response supersedes the previous request.
            // Numeric placeholders are tagged Partial, never a free receipt.
            let final_usage = match last_published_usage {
                Some((pricing, budget, ttls)) => (pricing != usage.pricing()
                    || ttls != cache_write_ttls)
                    .then(|| usage.live_event(budget, cache_write_ttls)),
                None => {
                    Some(usage.live_event(self.effective_context_budget().await, cache_write_ttls))
                }
            };
            if let Some(event) = final_usage {
                let _ = event_tx.send(event);
            }
            self.record_attempt_metrics(&usage).await;
            // Attribute a refresh to this stream's native compaction before
            // applying it below. Even a silent completion retires the prefix.
            if openai_native_compaction.is_some() {
                self.kv_cache_monitor.note_provider_compaction();
            }
            if let Some(miss) = self.finish_kv_cache_monitor_request(&usage) {
                let _ = event_tx.send(miss);
            }

            self.last_usage = usage.snapshot();

            // Detect a transparent mid-request model switch (e.g. Anthropic's
            // retired `claude-fable-5` falling back to `claude-opus-4-8`). The
            // provider mutates its own model state during the stream, so the
            // session and clients would otherwise keep showing the originally
            // requested model with a stale context-limit. Resync the session and
            // notify clients with a `ModelChanged` so the header, picker, and
            // context budget all reflect the model that actually served.
            let model_after_stream = self.provider.model();
            if model_after_stream != model_at_request_start {
                logging::warn(&format!(
                    "Provider switched model mid-request: '{}' -> '{}' (resyncing session/UI)",
                    model_at_request_start, model_after_stream
                ));
                self.session.model = Some(self.provider_model());
                self.provider_runtime_state.apply(
                    crate::provider::ProviderStateEvent::RuntimeModelObserved {
                        model: model_after_stream.clone(),
                    },
                );
                self.persist_session_best_effort("model fallback");
            }
            // Refresh authoritative credential identity after every upstream
            // request, including auto credential resolution and OAuth failover.
            let final_identity = serving_identity();
            if model_after_stream != model_at_request_start || final_identity != reported_identity {
                publish_identity(model_after_stream, final_identity);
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
            if !self.provider.relays_remote_agent_activity() {
                reasoning.append_remaining(&mut content_blocks);
            }
            for tc in &tool_calls {
                content_blocks.push(tc.to_tool_use_block());
            }

            let hosted_reply = hosted.reply_id(&self.session)?;
            let assistant_message_id = if !content_blocks.is_empty() {
                crate::telemetry::record_assistant_response();
                let token_usage = self.stored_token_usage(&usage, api_elapsed);
                let message_id =
                    self.add_message_ext(Role::Assistant, content_blocks, None, token_usage);
                let message_id = hosted.bind_reply(&mut self.session, message_id, hosted_reply);
                self.push_embedding_snapshot_if_semantic(&text_content);
                self.session.save()?;
                self.record_model_turn_usage(&usage_turn_id);
                Some(message_id)
            } else {
                self.session.record_omitted_response()?;
                None
            };
            hosted.delivered(&self.session);

            if let Some((encrypted_content, compacted_count, native_pre_tokens, native_trigger)) =
                openai_native_compaction.take()
            {
                let (estimated_pre_tokens, estimated_post_tokens) =
                    self.apply_openai_native_compaction(encrypted_content, compacted_count)?;
                // Native OpenAI compaction is applied after the provider stream,
                // so `messages_for_provider()` did not have an event to emit at
                // the top of this iteration. Notify clients now, before any
                // tool-driven continuation can enqueue its next KvCacheRequest.
                // The FIFO event ordering lets the TUI invalidate its old
                // append-only baseline before seeing the compacted signature.
                //
                // Prefer a provider-supplied pre-compaction count. Otherwise use
                // jcode's own context estimate, never the response's input usage,
                // which is not the pre-compaction context size (#1178).
                let pre_tokens = native_pre_tokens.or(estimated_pre_tokens);
                let post_tokens = estimated_post_tokens;
                let _ = event_tx.send(ServerEvent::Compaction {
                    trigger: native_trigger,
                    pre_tokens,
                    post_tokens,
                    tokens_saved: pre_tokens
                        .zip(post_tokens)
                        .map(|(pre, post)| pre.saturating_sub(post)),
                    duration_ms: None,
                    messages_dropped: None,
                    messages_compacted: Some(compacted_count),
                    summary_chars: None,
                    active_messages: None,
                });
            }

            // The official agent already completed its own task/tool loop. Never
            // synthesize inference continuations or execute its tools in Jcode.
            if self.provider.owns_agent_loop() {
                break;
            }

            if self.provider.handles_tools_internally() && tool_calls.is_empty() {
                let injected = self.inject_soft_interrupts();
                if injected.is_empty() {
                    break;
                }
                for event in Self::build_soft_interrupt_events(injected, "D", None) {
                    let _ = event_tx.send(event);
                }
                continue;
            }

            if tool_calls.is_empty() && !generated_image_contexts.is_empty() {
                for blocks in generated_image_contexts.drain(..) {
                    self.add_message(Role::User, blocks);
                }
                self.session.save()?;
                logging::info(
                    "Continuing turn so model can inspect generated image visual context",
                );
                continue;
            }

            // If no tool calls, check for soft interrupt or exit
            // NOTE: We only inject here (Point B) when there are no tools.
            // Injecting before tool_results would break the API requirement that
            // tool_use must be immediately followed by tool_result.
            if tool_calls.is_empty() {
                if saw_message_end
                    && !self.is_graceful_shutdown()
                    && self.maybe_reconsider_fable_guardrail(
                        stop_reason.as_deref(),
                        &mut fable_guardrail_reconsiderations,
                    )?
                {
                    continue;
                }
                // Retry transient empty responses (dropped/empty upstream
                // streams) before surfacing anything, matching the
                // non-streaming loop's recovery behavior (issue #672).
                if saw_message_end
                    && !self.is_graceful_shutdown()
                    && self.maybe_retry_streaming_empty_post_tool_response(
                        text_content.trim().is_empty(),
                        prompt_has_recent_tool_result,
                        stop_reason.as_deref(),
                        &mut empty_post_tool_continuations,
                    )?
                {
                    continue;
                }
                match self.handle_streaming_no_tool_calls(
                    stop_reason.as_deref(),
                    &mut incomplete_continuations,
                )? {
                    NoToolCallOutcome::Break => {
                        if saw_message_end
                            && !self.is_graceful_shutdown()
                            && let Some(event) = incomplete_turn_stop(stop_reason.as_deref())
                        {
                            let _ = event_tx.send(event);
                        }
                        // Surface silent guardrail/refusal stops: the provider
                        // ended the turn with no visible output (e.g. Anthropic
                        // stop_reason "refusal", or a reasoning-only response).
                        // Only when the provider actually finished the message
                        // (saw_message_end) and the user did not cancel, so
                        // interrupted turns never show a spurious notice.
                        if saw_message_end
                            && !self.is_graceful_shutdown()
                            && let Some(notice) = Self::provider_guardrail_notice(
                                stop_reason.as_deref(),
                                text_content.trim().is_empty(),
                                !reasoning.text().trim().is_empty(),
                            )
                        {
                            logging::warn(&format!(
                                "{}: turn ended with no visible output (stop_reason={:?}, reasoning_chars={})",
                                Self::empty_turn_log_event(stop_reason.as_deref()),
                                stop_reason,
                                reasoning.text().len()
                            ));
                            let _ = event_tx.send(ServerEvent::ProviderGuardrail {
                                stop_reason: stop_reason.clone(),
                                message: notice,
                            });
                        }
                        // Only an explicit hosted todo dependency may keep a
                        // clean reply open. Never restart a refused, truncated,
                        // interrupted or otherwise incomplete request.
                        if saw_message_end
                            && !text_content.trim().is_empty()
                            && !lease.was_interrupted(&self.graceful_shutdown)
                            && crate::serverless_runtime::todo_events::can_wait_after(
                                stop_reason.as_deref(),
                            )
                        {
                            crate::serverless_runtime::todo_events::wait(
                                self.session_id(),
                                self.soft_interrupt_queue(),
                            )
                            .await?;
                            let injected = self.inject_soft_interrupts();
                            if !injected.is_empty() {
                                for event in Self::build_soft_interrupt_events(injected, "B", None)
                                {
                                    let _ = event_tx.send(event);
                                }
                                // The dependency has settled and its receipt is now in history.
                                if !lease.was_interrupted(&self.graceful_shutdown)
                                    && crate::serverless_runtime::yield_after_tools(
                                        self,
                                        receipts.claimed(),
                                    )
                                    .await
                                {
                                    break;
                                }
                                continue;
                            }
                        }
                        break;
                    }
                    NoToolCallOutcome::ContinueWithoutEvent => continue,
                    NoToolCallOutcome::ContinueWithSoftInterrupt { injected, point } => {
                        let checkpoint = !injected.is_empty()
                            && saw_message_end
                            && stop_reason.as_deref().is_none_or(|reason| {
                                matches!(reason, "stop" | "end_turn" | "completed")
                            });
                        for event in Self::build_soft_interrupt_events(injected, point, None) {
                            let _ = event_tx.send(event);
                        }
                        if checkpoint
                            && !lease.was_interrupted(&self.graceful_shutdown)
                            && crate::serverless_runtime::yield_after_tools(
                                self,
                                receipts.claimed(),
                            )
                            .await
                        {
                            break;
                        }
                        continue;
                    }
                }
            }

            // If graceful shutdown was signaled during streaming and we have tool calls,
            // we need to provide tool results for them (API requires tool_use -> tool_result)
            // then exit cleanly
            if self.is_graceful_shutdown() {
                logging::info(&format!(
                    "Graceful shutdown - skipping {} tool call(s)",
                    tool_calls.len()
                ));
                for tc in &tool_calls {
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: "[Skipped - server reloading]".to_string(),
                            is_error: Some(true),
                        }],
                    );
                }
                self.session.save()?;
                break;
            }

            logging::info(&format!(
                "Turn has {} tool calls to execute",
                tool_calls.len()
            ));

            // Execute tools and add results
            let tool_count = tool_calls.len();
            let mut malformed_calls: Vec<MalformedToolCallInfo> = Vec::new();
            let mut executed_valid_call = false;
            let mut tool_results_dirty = false;
            for tool_index in 0..tool_count {
                if self.is_graceful_shutdown() {
                    self.checkpoint_stopped_tools()?;
                    break 'turn_loop;
                }
                // Point C: never start dependent calls concurrently with a handed-off tool.
                if tool_index > 0
                    && (self.has_urgent_interrupt() || has_user_prompt(&self.soft_interrupt_queue))
                {
                    crate::telemetry::record_user_cancelled();
                    // Add tool_results for all remaining skipped tools to maintain valid history
                    for skipped_tc in &tool_calls[tool_index..] {
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: skipped_tc.id.clone(),
                                content: "[Skipped: user interrupted]".to_string(),
                                is_error: Some(true),
                            }],
                        );
                    }
                    let tools_remaining = tool_count - tool_index;
                    let injected = self.inject_soft_interrupts();
                    if !injected.is_empty() {
                        for event in
                            Self::build_soft_interrupt_events(injected, "C", Some(tools_remaining))
                        {
                            let _ = event_tx.send(event);
                        }
                        // Add note about skipped tools for the AI
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::Text {
                                text: format!(
                                    "[User interrupted: {} remaining tool(s) skipped]",
                                    tools_remaining
                                ),
                                cache_control: None,
                            }],
                        );
                    }
                    self.persist_session_best_effort("streamed tool output");
                    break; // Skip remaining tools
                }
                let tc = &tool_calls[tool_index];

                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| self.session.id.clone());

                if let Some(error_msg) = tc.validation_error() {
                    malformed_calls.push(MalformedToolCallInfo {
                        name: tc.name.clone(),
                        error: error_msg.clone(),
                    });
                    logging::warn(&error_msg);
                    let _ = event_tx.send(ServerEvent::ToolDone {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: error_msg.clone(),
                        error: Some(error_msg.clone()),
                    });
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: error_msg,
                            is_error: Some(true),
                        }],
                    );
                    tool_results_dirty = true;
                    continue;
                }

                // A call that passed validation is genuinely valid even if
                // the tool itself later fails: it resets the malformed-round
                // bound in handle_malformed_tool_round below.
                executed_valid_call = true;
                self.validate_tool_allowed(&tc.name)?;

                let ctx = ToolContext {
                    session_id: self.session.id.clone(),
                    message_id: message_id.clone(),
                    tool_call_id: tc.id.clone(),
                    working_dir: self.working_dir().map(PathBuf::from),
                    stdin_request_tx: self.stdin_request_tx.clone(),
                    graceful_shutdown_signal: Some(self.graceful_shutdown.clone()),
                    execution_mode: ToolExecutionMode::AgentTurn,
                };

                if trace {
                    eprintln!("[trace] tool_exec_start name={} id={}", tc.name, tc.id);
                }

                logging::info(&format!("Tool starting: {}", tc.name));
                crate::session_metrics::record_activity(&self.session.id);
                if inline_output_tap {
                    // Surface the tool execution on the coordinator's inline
                    // viewport immediately: workers spend most wall-clock time
                    // here, where no assistant text streams.
                    self.inline_tail.start_tool(&tc.name, &tc.input);
                    self.publish_inline_tail();
                }
                let tool_start = Instant::now();
                let foreground = requires_receipt(self.session_id(), &tc.name);
                // Spawn independently so eligible Alt+B handoffs keep running.
                let tool_handoff::SpawnedTool {
                    handle: mut tool_handle,
                    bash_handoff,
                    handoff,
                    task_owner,
                } = tool_handoff::spawn_owned_tool(
                    self.registry.clone(),
                    &tc.name,
                    tc.input.clone(),
                    ctx,
                    foreground,
                )?;

                // Reset background signal before waiting
                self.background_tool_signal.reset();

                // A caller-side handoff cannot acknowledge a pending external effect.
                let bg_signal = self.background_tool_signal.clone();
                let shutdown_signal = self.graceful_shutdown.clone();
                let foreground_budget = tool_handoff::foreground_budget();
                let allow_background = !foreground && auto_background_allowed(&tc.name, &tc.input);
                let waiting = !foreground && tool_handoff::is_bg_wait(&tc.name, &tc.input);
                let mut handoff_reason = String::new();
                let running_tool_guard = (!foreground).then(|| {
                    crate::running_tool_registry::register(self.session_id(), &tc.id, &tc.name)
                });
                let mut tool_result = tokio::select! {
                    biased;
                    res = &mut tool_handle => Some(tool_handoff::joined_tool(res)),
                    _ = shutdown_signal.notified(), if foreground => {
                        tool_handle.abort();
                        Some(Err(crate::tool::remote_exec::UnknownToolOutcome::new(
                            "Tool wait interrupted before its receipt arrived."
                        ).into()))
                    }
                    // The call's own request (an explicit shell deadline) can precede the budget.
                    _ = handoff.notified(), if !foreground => {
                        handoff_reason = tool_handoff::automatic_handoff_reason(tool_start.elapsed());
                        None
                    }
                    automatic = wait_for_tool_handoff(&bg_signal, &shutdown_signal, allow_background, foreground_budget), if !foreground => {
                        handoff_reason = if automatic {
                            tool_handoff::automatic_handoff_reason(foreground_budget)
                        } else {
                            "by the user".to_string()
                        };
                        None
                    }
                    _ = tool_handoff::user_prompt(self.session_id(), &self.soft_interrupt_queue), if allow_background || waiting => {
                        if allow_background {
                            handoff_reason = tool_handoff::PROMPT_REASON.to_string();
                            None
                        } else {
                            Some(Ok(tool_handoff::stop_wait(&tool_handle)))
                        }
                    }
                };
                drop(running_tool_guard);

                if tool_result.is_none()
                    && let Some(request) = bash_handoff
                {
                    if !self.is_graceful_shutdown() {
                        let _ = request.send(std::mem::take(&mut handoff_reason));
                        self.background_tool_signal.reset();
                    }
                    tool_result =
                        tool_handoff::join_bash_handoff(&mut tool_handle, &shutdown_signal).await;
                }

                self.unlock_tools_if_needed(&tc.name);
                let tool_elapsed = tool_start.elapsed();
                crate::session_metrics::record_activity(&self.session.id);

                if let Some(result) = tool_result {
                    // Normal tool completion
                    logging::info(&format!(
                        "Tool finished: {} in {:.2}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));
                    if inline_output_tap {
                        // Update the tool marker in place with duration/error.
                        self.inline_tail
                            .finish_tool(tool_elapsed.as_secs_f64(), result.is_err());
                        self.publish_inline_tail();
                    }

                    match result {
                        Ok(output) => {
                            let output = cap_tool_output_for_history(&tc.name, output);
                            let _ = event_tx.send(ServerEvent::ToolDone {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                output: output.output.clone(),
                                error: None,
                            });

                            let side_pane_images =
                                tool_output_side_pane_images(&tc.id, &tc.name, &tc.input, &output);
                            if !side_pane_images.is_empty() {
                                logging::info(&format!(
                                    "SidePaneImages: emitting {} image(s) from tool '{}' (session={})",
                                    side_pane_images.len(),
                                    tc.name,
                                    self.session.id
                                ));
                                let _ = event_tx.send(ServerEvent::SidePaneImages {
                                    session_id: self.session.id.clone(),
                                    images: side_pane_images,
                                });
                            }

                            let blocks = tool_output_to_content_blocks(tc.id.clone(), output);
                            self.add_message_with_duration(
                                Role::User,
                                blocks,
                                Some(tool_elapsed.as_millis() as u64),
                            );
                            tool_results_dirty = true;
                        }
                        Err(mut e) => {
                            let (error_msg, blocks) = tool_error_result(&tc.id, &mut e);
                            let _ = event_tx.send(ServerEvent::ToolDone {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                output: error_msg,
                                error: Some(format!("Error: {e}")),
                            });

                            self.add_message_with_duration(
                                Role::User,
                                blocks,
                                Some(tool_elapsed.as_millis() as u64),
                            );
                            tool_results_dirty = true;
                            if e.is::<crate::tool::remote_exec::UnknownToolOutcome>() {
                                self.finish_uncertain_round(
                                    e,
                                    &tool_calls[tool_index + 1..],
                                    Some(&event_tx),
                                )?;
                                break;
                            }
                        }
                    }
                } else if self.is_graceful_shutdown() {
                    // Server reload - abort tool and save interrupted result
                    logging::info(&format!(
                        "Tool '{}' interrupted by server reload after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));
                    tool_handle.abort();

                    // For selfdev reload and wait-like tools, the interruption is expected:
                    // selfdev initiated the restart, while wait-like tools should be resumed
                    // after reload rather than treated as failed work.
                    let (interrupted_msg, is_error) =
                        reload_interrupted_tool_result(tc, tool_elapsed.as_secs_f64());

                    let _ = event_tx.send(ServerEvent::ToolDone {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: interrupted_msg.clone(),
                        error: if is_error {
                            Some("interrupted by reload".to_string())
                        } else {
                            None
                        },
                    });

                    self.add_message_with_duration(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: interrupted_msg,
                            is_error: Some(is_error),
                        }],
                        Some(tool_elapsed.as_millis() as u64),
                    );
                    self.session.save()?;

                    // Add results for any remaining tools too
                    for remaining_tc in &tool_calls[(tool_index + 1)..] {
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: remaining_tc.id.clone(),
                                content: "[Skipped - server reloading]".to_string(),
                                is_error: Some(true),
                            }],
                        );
                    }
                    self.session.save()?;
                    return Ok(());
                } else {
                    // Budget expired, Alt+B, an ASAP prompt, or the shell's own deadline.
                    logging::info(&format!(
                        "Tool '{}' moved to background after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));
                    let delivery =
                        tool_handoff::handoff_delivery(&self.session.id, &tc.name, &tc.input);
                    let (_, wake) = delivery;
                    let bg_info = tool_handoff::adopt_tool_with_progress(
                        &tc.name,
                        tool_handoff::handoff_display_name(&tc.input),
                        &self.session.id,
                        delivery,
                        tool_handle.detach(),
                        task_owner,
                    )
                    .await;

                    let bg_msg = format!(
                        "Tool '{}' was moved to background {} (task_id: {}).\n\n{}\n{}",
                        tc.name,
                        handoff_reason,
                        bg_info.task_id,
                        crate::tool::background_delivery_notice(wake),
                        crate::tool::BACKGROUND_WAIT_GUIDANCE
                    );

                    let _ = event_tx.send(ServerEvent::ToolDone {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: bg_msg.clone(),
                        error: None,
                    });

                    self.add_message_with_duration(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: bg_msg,
                            is_error: None,
                        }],
                        Some(tool_elapsed.as_millis() as u64),
                    );
                    self.session.save()?;

                    self.background_tool_signal.reset();
                }
            }

            if tool_results_dirty {
                self.session.save()?;
            }

            if !generated_image_contexts.is_empty() {
                for blocks in generated_image_contexts.drain(..) {
                    self.add_message(Role::User, blocks);
                }
                self.session.save()?;
            }

            // Bounded recovery for repeated malformed tool calls (e.g. a
            // model emitting null arguments): correct with the expected
            // schema, then end the turn with an actionable error instead of
            // retrying the same malformed round forever. Mirrors the blocking
            // loop (turn_loops.rs) via the shared helper.
            self.handle_malformed_tool_round(
                &malformed_calls,
                executed_valid_call,
                &mut consecutive_malformed_tool_rounds,
                &tools,
            )?;

            // === INJECTION POINT D: All tools done, before next API call ===
            // This is the safest point for non-urgent injection since all tool_results
            // have been added and the conversation is in a valid state.
            if let PostToolInterruptOutcome::SoftInterrupt { injected, point } =
                self.take_post_tool_soft_interrupt(&lease.swarm_nudge, &tools)
            {
                for event in Self::build_soft_interrupt_events(injected, point, None) {
                    let _ = event_tx.send(event);
                }
            }
            // No provider stream or foreground tool is live at point D. The
            // gateway will send a receipt instead of committing a partial answer.
            if !lease.was_interrupted(&self.graceful_shutdown)
                && crate::serverless_runtime::yield_after_tools(self, receipts.claimed()).await
            {
                break;
            }
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "turn_streaming_mpsc_tests.rs"]
mod tests;

/// Split off the remote tool round that has finished: the assistant text and
/// tool_use blocks whose results arrived, plus the matching tool_result
/// message. Tools still running stay in `tool_calls`.
pub fn take_relayed_round(
    text: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    results: &mut std::collections::HashMap<String, (String, bool)>,
    mut attach: impl FnMut(&ToolCall, &mut crate::tool::ToolOutput),
) -> Option<(Vec<ContentBlock>, Vec<ContentBlock>)> {
    if results.is_empty() || !tool_calls.iter().any(|tc| results.contains_key(&tc.id)) {
        return None;
    }
    let (done, pending): (Vec<ToolCall>, Vec<ToolCall>) = std::mem::take(tool_calls)
        .into_iter()
        .partition(|tc| results.contains_key(&tc.id));
    *tool_calls = pending;
    let mut assistant = Vec::new();
    if !text.trim().is_empty() {
        assistant.push(ContentBlock::Text {
            text: std::mem::take(text),
            cache_control: None,
        });
    }
    text.clear();
    let mut user = Vec::new();
    for tc in &done {
        assistant.push(tc.to_tool_use_block());
        let (content, is_error) = results.remove(&tc.id).unwrap_or_default();
        let content = cap_sdk_tool_content_for_history(&tc.name, content);
        if is_error {
            user.push(ContentBlock::ToolResult {
                tool_use_id: tc.id.clone(),
                content,
                is_error: Some(true),
            });
        } else {
            let mut output = crate::tool::ToolOutput::new(content);
            attach(tc, &mut output);
            user.extend(tool_output_to_content_blocks(tc.id.clone(), output));
        }
    }
    Some((assistant, user))
}

#[cfg(test)]
#[path = "relayed_round_tests.rs"]
mod relayed_round_tests;
