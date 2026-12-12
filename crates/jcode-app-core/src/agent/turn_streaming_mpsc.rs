use super::response_recovery::MalformedToolCallInfo;
use super::*;

use super::streaming::StreamUsageRecorder;

#[path = "tool_handoff.rs"]
mod tool_handoff;
pub(super) use tool_handoff::execute_with_background;
use tool_handoff::{
    auto_background_allowed, incomplete_turn_stop, reload_interrupted_tool_result,
    wait_for_tool_handoff,
};
#[path = "stream_request_preparation.rs"]
mod stream_request_preparation;

pub(super) use turn_network_recovery_mpsc::NetworkRecoveryAction;
#[path = "turn_network_recovery_mpsc.rs"]
mod turn_network_recovery_mpsc;

impl Agent {
    pub(super) async fn run_turn_streaming_mpsc(
        &mut self,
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
        let mut network_recovery = crate::network_retry::NetworkRecoveryTracker::new();

        'turn_loop: loop {
            self.ensure_creation_policy_provider()?;
            // Never open a new provider request after a cancel. Several paths
            // `continue` this loop (compaction retry, incomplete/stranded
            // continuation, empty-response recovery, soft-interrupt injection),
            // and without this check an Esc that landed during a stream could
            // be followed by another full request, which looks to the user like
            // the interrupt was ignored (issue #732, regression of #428).
            if self.is_graceful_shutdown() {
                logging::info("Cancel observed at turn-loop head - not starting another request");
                break;
            }
            if let Some(block) = self.session.migration_lease_block() {
                logging::info(&format!(
                    "Session migrated mid-turn - stopping local turn loop: {block}"
                ));
                break;
            }
            if let Some(cap) = super::turn_execution::turn_usage::session_budget_cap_from_env() {
                if let jcode_swarm_core::BudgetStatus::Exceeded { reason, .. } =
                    super::turn_execution::turn_usage::evaluate_session_budget(
                        &self.session.messages,
                        cap,
                    )
                {
                    let notice = format!("[Budget cap reached] {reason}");
                    logging::warn(&notice);
                    let _ = event_tx.send(ServerEvent::TextDelta {
                        text: format!("{notice}\n"),
                    });
                    let _ = event_tx.send(ServerEvent::TextDone);
                    break 'turn_loop;
                }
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
            let credential_at_request_start = provider.active_resolved_credential();
            let oauth_account_label_at_request_start = provider.serving_oauth_account_label();
            let oauth_email_at_request_start =
                crate::server::provider_oauth_email(provider.as_ref());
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
            let mut keepalive = stream_keepalive_ticker();
            let mut stream = {
                provider.set_session_id(&self.session.id);
                provider.set_soft_interrupt_queue(self.soft_interrupt_queue());
                let mut complete_future = std::pin::pin!(provider.complete_split(
                    send_messages,
                    &tools,
                    &split_prompt.static_part,
                    &split_prompt.dynamic_part,
                    resume_session_id.as_deref(),
                ));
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
                                Err(e) if self.provider.owns_agent_loop() => return Err(e),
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

            // Successful API call - reset retry counter
            context_limit_retries = 0;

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
            let mut usage_input: Option<u64> = None;
            let mut usage_output: Option<u64> = None;
            let mut usage_cache_read: Option<u64> = None;
            let mut usage_cache_creation: Option<u64> = None;
            let mut usage_recorder = StreamUsageRecorder::new(&self.session.id);
            let mut saw_message_end = false;
            let mut executed_native_tool = false;
            let mut retry_after_network_recovery = false;
            let mut stop_reason: Option<String> = None;
            let mut sdk_tool_results: std::collections::HashMap<String, (String, bool)> =
                std::collections::HashMap::new();
            // Completed remote tool rounds (assistant text + tool_use, then
            // tool_result), kept so the local transcript matches the gateway's.
            let mut relayed_rounds: Vec<(Vec<ContentBlock>, Vec<ContentBlock>)> = Vec::new();
            let relays_remote = self.provider.relays_remote_agent_activity();
            let provider_name = self.provider.name().to_string();
            let store_reasoning_content =
                crate::provider::stores_reasoning_content_for_context(&provider_name);
            let mut reasoning_content = String::new();
            let mut reasoning_signature = String::new();
            // Whether a live reasoning region is currently streaming to the client.
            // Raw reasoning deltas are sent as `ReasoningDelta`; the client owns the
            // dim/italic styling and live partial-line rendering. We close the region
            // (via `ReasoningDone`) before real output or a tool call begins.
            let mut reasoning_open = false;
            // Last time hidden (non-displayed) reasoning activity was relayed
            // to clients as a keepalive; throttles issue #451 keepalives.
            let mut hidden_activity_last = Instant::now();
            let mut openai_reasoning_items: Vec<ContentBlock> = Vec::new();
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
                        || !reasoning_content.is_empty()
                        || !provider_native_items.is_empty();
                    if !saw_message_end
                        && !executed_native_tool
                        && !has_partial_output
                        && !self.is_graceful_shutdown()
                    {
                        match self
                            .wait_for_network_recovery_mpsc(
                                &mut network_recovery,
                                "stream ended unexpectedly without message completion",
                                "stream EOF before message_end",
                                true,
                                false,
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
                let event = match event {
                    Ok(event) => event,
                    Err(e) if self.provider.owns_agent_loop() => {
                        usage_recorder.finish();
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
                            let _ = event_tx.send(self.take_recovery_compaction_event());
                            break;
                        }
                        if !executed_native_tool
                            && !saw_message_end
                            && let Some(reason) =
                                crate::network_retry::classify_network_interruption(e.as_ref())
                        {
                            let has_partial_output = !text_content.is_empty()
                                || !tool_calls.is_empty()
                                || !streaming_tools.is_empty()
                                || reasoning_open
                                || !reasoning_content.is_empty()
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
                    StreamEvent::ThinkingEnd => {}
                    StreamEvent::ThinkingSignatureDelta(signature) => {
                        if store_reasoning_content {
                            reasoning_signature.push_str(&signature);
                        }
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
                        reasoning_content.push_str(&thinking_text);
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
                        // Render as a regular tool row: start, input, exec, done.
                        use jcode_message_types::provider_native::ProviderNativeToolEvent;
                        let already_open =
                            jcode_message_types::provider_native::provider_native_display(
                                &provider, &item,
                            )
                            .is_some_and(|display| provider_native_tracker.is_started(&display.id));
                        match provider_native_tracker.observe(&provider, &item) {
                            Some(ProviderNativeToolEvent::Started { id, name, input }) => {
                                let _ = event_tx.send(ServerEvent::ToolStart {
                                    id: id.clone(),
                                    name: name.clone(),
                                });
                                let _ = event_tx.send(ServerEvent::ToolInput {
                                    id: Some(id.clone()),
                                    delta: input.to_string(),
                                });
                                let _ = event_tx.send(ServerEvent::ToolExec { id, name });
                            }
                            Some(ProviderNativeToolEvent::Completed {
                                id,
                                name,
                                input,
                                output,
                                is_error,
                            }) => {
                                if already_open
                                    && provider == jcode_message_types::provider_native::PROVIDER_NATIVE_OPENAI
                                {
                                    // OpenAI only supplies action/query metadata in
                                    // the final snapshot, after execution started.
                                    let _ = event_tx.send(ServerEvent::ToolInput {
                                        id: Some(id.clone()),
                                        delta: input.to_string(),
                                    });
                                }
                                if !already_open {
                                    // Result without a start (e.g. OpenAI items
                                    // arrive whole): open the row first.
                                    let _ = event_tx.send(ServerEvent::ToolStart {
                                        id: id.clone(),
                                        name: name.clone(),
                                    });
                                    let _ = event_tx.send(ServerEvent::ToolInput {
                                        id: Some(id.clone()),
                                        delta: input.to_string(),
                                    });
                                    let _ = event_tx.send(ServerEvent::ToolExec {
                                        id: id.clone(),
                                        name: name.clone(),
                                    });
                                }
                                let _ = event_tx.send(ServerEvent::ToolDone {
                                    id,
                                    name,
                                    output,
                                    error: is_error.then(|| "Provider tool error".to_string()),
                                });
                            }
                            None => {}
                        }
                        if let Some(display) =
                            jcode_message_types::provider_native::provider_native_display(
                                &provider, &item,
                            )
                        {
                            tool_id_to_name.insert(display.id, display.name);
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
                        if relays_remote
                            && let Some(round) = take_relayed_round(
                                &mut text_content,
                                &mut tool_calls,
                                &mut sdk_tool_results,
                            )
                        {
                            relayed_rounds.push(round);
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
                        if relays_remote
                            && let Some(round) = take_relayed_round(
                                &mut text_content,
                                &mut tool_calls,
                                &mut sdk_tool_results,
                            )
                        {
                            relayed_rounds.push(round);
                        }
                        if streaming_tools.contains_key(&id)
                            || tool_calls.iter().any(|tool: &ToolCall| tool.id == id)
                        {
                            continue;
                        }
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
                        executed_native_tool = true;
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
                    StreamEvent::TokenUsage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    } => {
                        if let Some(input) = input_tokens {
                            usage_input = Some(input);
                        }
                        if let Some(output) = output_tokens {
                            usage_output = Some(output);
                        }
                        if cache_read_input_tokens.is_some() {
                            usage_cache_read = cache_read_input_tokens;
                        }
                        if cache_creation_input_tokens.is_some() {
                            usage_cache_creation = cache_creation_input_tokens;
                        }
                        // Publish observed counters immediately, not only when
                        // the response finishes. Do not manufacture a missing
                        // input or output count from context/session totals.
                        if let (Some(input), Some(output)) = (usage_input, usage_output) {
                            let _ = event_tx.send(ServerEvent::TokenUsage {
                                input,
                                output,
                                cache_read_input: usage_cache_read,
                                cache_creation_input: usage_cache_creation,
                                effective_budget: Some(self.effective_context_budget().await),
                            });
                        }
                        usage_recorder.observe(
                            provider.name(),
                            &provider.model(),
                            [
                                usage_input,
                                usage_output,
                                usage_cache_read,
                                usage_cache_creation,
                            ],
                        );
                        if let Some(input) = usage_input {
                            self.update_compaction_usage_from_stream(
                                input,
                                usage_cache_read,
                                usage_cache_creation,
                            );
                        }
                    }
                    StreamEvent::ConnectionType { connection } => {
                        crate::telemetry::record_connection_type(&connection);
                        self.last_connection_type = Some(connection.clone());
                        let _ = event_tx.send(ServerEvent::ConnectionType { connection });
                    }
                    StreamEvent::SoftInterruptRelayed {
                        content,
                        client_ids,
                    } => {
                        let event = self.record_relayed_soft_interrupt(content, client_ids);
                        let _ = event_tx.send(event);
                    }
                    StreamEvent::ConnectionPhase { phase } => {
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: phase.to_string(),
                        });
                    }
                    StreamEvent::StatusDetail { detail } => {
                        self.last_status_detail = Some(detail.clone());
                        let _ = event_tx.send(ServerEvent::StatusDetail { detail });
                    }
                    StreamEvent::ServiceTier { tier, requested } => {
                        let _ = event_tx.send(ServerEvent::ServiceTierReported { requested, tier });
                    }
                    StreamEvent::ResolvedModel { model } => {
                        usage_recorder.resolve_model(model);
                    }
                    StreamEvent::RetryRollback { attempt, max } => {
                        // Preserve reported usage from the failed attempt, but
                        // never let its model or counters bleed into the retry.
                        usage_recorder.finish();
                        usage_input = None;
                        usage_output = None;
                        usage_cache_read = None;
                        usage_cache_creation = None;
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
                        relayed_rounds.clear();
                        generated_image_contexts.clear();
                        reasoning_content.clear();
                        reasoning_signature.clear();
                        reasoning_open = false;
                        openai_reasoning_items.clear();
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
                            openai_reasoning_items.push(ContentBlock::OpenAIReasoning {
                                id,
                                summary,
                                encrypted_content,
                                status,
                            });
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
                        executed_native_tool = true;
                        // Execute native tool and send result back to SDK bridge
                        let ctx = ToolContext {
                            session_id: self.session.id.clone(),
                            message_id: self.session.id.clone(),
                            tool_call_id: request_id.clone(),
                            working_dir: self.working_dir().map(PathBuf::from),
                            stdin_request_tx: self.stdin_request_tx.clone(),
                            graceful_shutdown_signal: Some(self.graceful_shutdown.clone()),
                            execution_mode: ToolExecutionMode::AgentTurn,
                        };
                        crate::telemetry::record_tool_call();
                        let tool_result = super::turn_streaming_mpsc::execute_with_background(
                            self.registry.clone(),
                            tool_name.clone(),
                            ToolCall::normalize_input_to_object(input),
                            ctx,
                        )
                        .await;
                        if tool_result.is_err() {
                            crate::telemetry::record_tool_failure();
                        }
                        let native_result = match tool_result {
                            Ok(output) => NativeToolResult::success(request_id, output.output),
                            Err(e) => NativeToolResult::error(request_id, e.to_string()),
                        };
                        if let Some(sender) = self.provider.native_result_sender() {
                            // The provider can end its stream before the tool completes.
                            // Keep the completed tool result in history, but expose the delivery failure.
                            if let Err(error) = sender.send(native_result).await {
                                logging::warn(&format!(
                                    "Could not deliver native tool result to provider: {error}"
                                ));
                            }
                        }
                    }
                    StreamEvent::UpstreamProvider { provider } => {
                        self.last_upstream_provider = Some(provider.clone());
                        let _ = event_tx.send(ServerEvent::UpstreamProvider { provider });
                    }
                    StreamEvent::Error {
                        message,
                        retry_after_secs,
                    } => {
                        usage_recorder.finish();
                        if self.try_auto_compact_after_context_limit(&message) {
                            log_agent_provider_stream_lifecycle(
                                logging::LogLevel::Warn,
                                self,
                                "stream_event_retry_after_compaction",
                                api_start,
                                vec![
                                    ("mode", "mpsc".to_string()),
                                    ("error", message.clone()),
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
                            let _ = event_tx.send(self.take_recovery_compaction_event());
                            break;
                        }
                        if retry_after_secs.is_none()
                            && !executed_native_tool
                            && !saw_message_end
                            && let Some(reason) = crate::network_retry::classify_message(&message)
                        {
                            let has_partial_output = !text_content.is_empty()
                                || !tool_calls.is_empty()
                                || !streaming_tools.is_empty()
                                || reasoning_open
                                || !reasoning_content.is_empty()
                                || !provider_native_items.is_empty();
                            match self
                                .wait_for_network_recovery_mpsc(
                                    &mut network_recovery,
                                    &reason,
                                    &message,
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
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Error,
                            self,
                            "stream_event_error",
                            api_start,
                            vec![
                                ("mode", "mpsc".to_string()),
                                ("error", message.clone()),
                                (
                                    "retry_after_secs",
                                    retry_after_secs
                                        .map(|seconds| seconds.to_string())
                                        .unwrap_or_else(|| "none".to_string()),
                                ),
                            ],
                        );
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
            network_recovery.record_success();

            let api_elapsed = api_start.elapsed();
            logging::info(&format!(
                "API call complete in {:.2}s (input={} output={} cache_read={} cache_write={})",
                api_elapsed.as_secs_f64(),
                usage_input.unwrap_or(0),
                usage_output.unwrap_or(0),
                usage_cache_read.unwrap_or(0),
                usage_cache_creation.unwrap_or(0),
            ));
            log_agent_provider_stream_lifecycle(
                logging::LogLevel::Info,
                self,
                "stream_complete",
                api_start,
                vec![
                    ("mode", "mpsc".to_string()),
                    ("saw_message_end", saw_message_end.to_string()),
                    (
                        "stop_reason",
                        stop_reason.clone().unwrap_or_else(|| "none".to_string()),
                    ),
                    ("input_tokens", usage_input.unwrap_or(0).to_string()),
                    ("output_tokens", usage_output.unwrap_or(0).to_string()),
                    ("cache_read", usage_cache_read.unwrap_or(0).to_string()),
                    ("cache_write", usage_cache_creation.unwrap_or(0).to_string()),
                ],
            );

            if usage_input.is_some()
                || usage_output.is_some()
                || usage_cache_read.is_some()
                || usage_cache_creation.is_some()
            {
                crate::telemetry::record_token_usage(
                    usage_input.unwrap_or(0),
                    usage_output.unwrap_or(0),
                    usage_cache_read,
                    usage_cache_creation,
                );

                let input = usage_input.unwrap_or(0);
                let output = usage_output.unwrap_or(0);
                let total = self
                    .effective_context_tokens_from_usage(
                        input,
                        usage_cache_read,
                        usage_cache_creation,
                    )
                    .saturating_add(output);
                crate::session_metrics::record_token_usage(&self.session.id, total, output);
                if usage_input.is_some() {
                    crate::session_telemetry::save_context(
                        &self.session,
                        total.saturating_sub(output),
                        Some(self.effective_context_budget().await),
                        self.provider.name(),
                        self.provider.active_resolved_credential(),
                        self.provider.serving_oauth_account_label(),
                    );
                }
            }

            if usage_input.is_some()
                || usage_output.is_some()
                || usage_cache_read.is_some()
                || usage_cache_creation.is_some()
            {
                // Complete snapshots were already published live. Only flush here
                // for providers that never supplied both required counters.
                if usage_input.is_none() || usage_output.is_none() {
                    let _ = event_tx.send(ServerEvent::TokenUsage {
                        input: usage_input.unwrap_or(0),
                        output: usage_output.unwrap_or(0),
                        cache_read_input: usage_cache_read,
                        cache_creation_input: usage_cache_creation,
                        effective_budget: Some(self.effective_context_budget().await),
                    });
                }
                // Native compaction is applied and announced below, after
                // usage. Attribute this response's cache refresh now using
                // evidence from the completed stream, not the later event or
                // a heuristic based on a smaller prompt. RetryRollback clears
                // this item, so discarded attempts cannot explain a real miss.
                if openai_native_compaction.is_some() {
                    self.kv_cache_monitor.note_provider_compaction();
                }
                if let Some(miss) = self.finish_kv_cache_monitor_request(
                    usage_input.unwrap_or(0),
                    usage_cache_read,
                    usage_cache_creation,
                ) {
                    let _ = event_tx.send(miss);
                }
            }

            // Store usage for debug queries
            self.last_usage = TokenUsage {
                input_tokens: usage_input.unwrap_or(0),
                output_tokens: usage_output.unwrap_or(0),
                cache_read_input_tokens: usage_cache_read,
                cache_creation_input_tokens: usage_cache_creation,
            };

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
            let oauth_email_after_stream =
                crate::server::provider_oauth_email(self.provider.as_ref());
            let credential_after_stream = self.provider.active_resolved_credential();
            let oauth_account_label_after_stream = self.provider.serving_oauth_account_label();
            if model_after_stream != model_at_request_start
                || credential_after_stream != credential_at_request_start
                || oauth_email_after_stream != oauth_email_at_request_start
                || oauth_account_label_after_stream != oauth_account_label_at_request_start
            {
                let _ = event_tx.send(ServerEvent::ModelChanged {
                    id: 0,
                    model: model_after_stream,
                    provider_name: Some(self.provider.display_name()),
                    context_window: Some(self.provider.context_window() as u64),
                    error: None,
                    resolved_credential: credential_after_stream,
                    provider_oauth_email: oauth_email_after_stream,
                    provider_oauth_account_label: oauth_account_label_after_stream,
                    reasoning_effort: self.provider.reasoning_effort(),
                });
            }

            if relays_remote {
                if let Some(round) =
                    take_relayed_round(&mut text_content, &mut tool_calls, &mut sdk_tool_results)
                {
                    relayed_rounds.push(round);
                }
                for (assistant, results) in relayed_rounds.drain(..) {
                    self.add_message(Role::Assistant, assistant);
                    self.add_message(Role::User, results);
                }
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
            // Completed remote rounds were stored above. Any tool_use still
            // here has no result and would corrupt the next turn's history.
            if self.provider.relays_remote_agent_activity() {
                tool_calls.clear();
            } else {
                crate::message::push_reasoning_blocks(
                    &mut content_blocks,
                    &provider_name,
                    &reasoning_content,
                    Some(&reasoning_signature),
                    store_reasoning_content,
                );
                if store_reasoning_content {
                    content_blocks.extend(openai_reasoning_items.iter().cloned());
                }
            }
            for tc in &tool_calls {
                content_blocks.push(tc.to_tool_use_block());
            }

            let assistant_message_id = if !content_blocks.is_empty() {
                crate::telemetry::record_assistant_response();
                let token_usage = Some(crate::session::StoredTokenUsage {
                    prompt_tokens: Some(self.effective_context_tokens_from_usage(
                        self.last_usage.input_tokens,
                        self.last_usage.cache_read_input_tokens,
                        self.last_usage.cache_creation_input_tokens,
                    )),
                    input_tokens: self.last_usage.input_tokens,
                    output_tokens: self.last_usage.output_tokens,
                    cache_read_input_tokens: self.last_usage.cache_read_input_tokens,
                    cache_creation_input_tokens: self.last_usage.cache_creation_input_tokens,
                    request_elapsed_ms: Some(api_elapsed.as_millis() as u64),
                });
                let message_id =
                    self.add_message_ext(Role::Assistant, content_blocks, None, token_usage);
                self.push_embedding_snapshot_if_semantic(&text_content);
                self.session.save()?;
                self.record_model_turn_usage(&usage_turn_id);
                Some(message_id)
            } else {
                None
            };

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

            // If stop_reason indicates truncation (e.g. max_tokens), discard tool calls
            // with null/empty inputs since they were likely truncated mid-generation.
            self.filter_truncated_tool_calls(
                stop_reason.as_deref(),
                &mut tool_calls,
                assistant_message_id.as_ref(),
            );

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
                                !reasoning_content.trim().is_empty(),
                            )
                        {
                            logging::warn(&format!(
                                "{}: turn ended with no visible output (stop_reason={:?}, reasoning_chars={})",
                                Self::empty_turn_log_event(stop_reason.as_deref()),
                                stop_reason,
                                reasoning_content.len()
                            ));
                            let _ = event_tx.send(ServerEvent::ProviderGuardrail {
                                stop_reason: stop_reason.clone(),
                                message: notice,
                            });
                        }
                        break;
                    }
                    NoToolCallOutcome::ContinueWithoutEvent => continue,
                    NoToolCallOutcome::ContinueWithSoftInterrupt { injected, point } => {
                        for event in Self::build_soft_interrupt_events(injected, point, None) {
                            let _ = event_tx.send(event);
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

            if self.provider.handles_tools_internally() {
                tool_calls.retain(|tc| JCODE_NATIVE_TOOLS.contains(&tc.name.as_str()));
                if tool_calls.is_empty() {
                    // === INJECTION POINT D: After provider-handled tools, before next API call ===
                    let injected = self.inject_soft_interrupts();
                    if !injected.is_empty() {
                        for event in Self::build_soft_interrupt_events(injected, "D", None) {
                            let _ = event_tx.send(event);
                        }
                        // Don't break - continue loop to process injected message
                        continue;
                    }
                    break;
                }
            }

            // Execute tools and add results
            let tool_count = tool_calls.len();
            let mut malformed_calls: Vec<MalformedToolCallInfo> = Vec::new();
            let mut executed_valid_call = false;
            let mut tool_results_dirty = false;
            for tool_index in 0..tool_count {
                // === INJECTION POINT C (before): Check for urgent abort before each tool (except first) ===
                if tool_index > 0 && self.has_urgent_interrupt() {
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

                let is_native_tool = JCODE_NATIVE_TOOLS.contains(&tc.name.as_str());

                if let Some((sdk_content, sdk_is_error)) = sdk_tool_results.remove(&tc.id) {
                    // For native tools, ignore SDK errors and execute locally
                    if !(is_native_tool && sdk_is_error) {
                        let sdk_content = cap_sdk_tool_content_for_history(&tc.name, sdk_content);
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: tc.id.clone(),
                                content: sdk_content,
                                is_error: if sdk_is_error { Some(true) } else { None },
                            }],
                        );
                        tool_results_dirty = true;

                        // NOTE: No injection here - wait for Point D after all tools

                        continue;
                    }
                    // Fall through to local execution for native tools with SDK errors
                }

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

                // Spawn independently so automatic and Alt+B handoffs keep it running.
                let registry_clone = self.registry.clone();
                let tool_name_for_spawn = tc.name.clone();
                let tool_input_for_spawn = tc.input.clone();
                let tool_handle =
                    crate::runtime_activity::spawn_session(&self.session.id, async move {
                        registry_clone
                            .execute(&tool_name_for_spawn, tool_input_for_spawn, ctx)
                            .await
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!("Session transfer in progress; tool not accepted")
                    })?;

                // Reset background signal before waiting
                self.background_tool_signal.reset();

                // All tools share the same default foreground budget, including
                // tools without their own background execution support.
                let bg_signal = self.background_tool_signal.clone();
                let shutdown_signal = self.graceful_shutdown.clone();
                let foreground_budget = tool_handoff::foreground_budget();
                let allow_reload_handoff = tc.name == "bash";
                let tool_result;
                let mut automatic_background = false;
                let mut tool_handle = tool_handle;
                let running_tool_guard =
                    crate::running_tool_registry::register(self.session_id(), &tc.id, &tc.name);
                tokio::select! {
                    biased;
                    res = &mut tool_handle => {
                        tool_result = Some(match res {
                            Ok(r) => r,
                            Err(e) => Err(anyhow::anyhow!("Tool task panicked: {}", e)),
                        });
                    }
                    automatic = wait_for_tool_handoff(&bg_signal, &shutdown_signal, auto_background_allowed(&tc.name, &tc.input), foreground_budget) => {
                        automatic_background = automatic;
                        if self.is_graceful_shutdown() && allow_reload_handoff {
                            tool_result = match tokio::time::timeout(
                                Duration::from_millis(750),
                                &mut tool_handle,
                            )
                            .await
                            {
                                Ok(res) => Some(match res {
                                    Ok(r) => r,
                                    Err(e) => Err(anyhow::anyhow!("Tool task panicked: {}", e)),
                                }),
                                Err(_) => None,
                            };
                        } else {
                            tool_result = None;
                        }
                    }
                };
                drop(running_tool_guard);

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
                        Err(e) => {
                            let error_msg = format!("Error: {}", e);
                            let _ = event_tx.send(ServerEvent::ToolDone {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                output: error_msg.clone(),
                                error: Some(error_msg.clone()),
                            });

                            self.add_message_with_duration(
                                Role::User,
                                vec![ContentBlock::ToolResult {
                                    tool_use_id: tc.id.clone(),
                                    content: error_msg,
                                    is_error: Some(true),
                                }],
                                Some(tool_elapsed.as_millis() as u64),
                            );
                            tool_results_dirty = true;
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
                    // Foreground budget expired or user pressed Alt+B.
                    logging::info(&format!(
                        "Tool '{}' moved to background after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));

                    let bg_info = crate::background::global()
                        .adopt_with_options(
                            &tc.name,
                            tool_handoff::handoff_display_name(&tc.input),
                            &self.session.id,
                            true,
                            false,
                            tool_handle,
                        )
                        .await;

                    let reason = if automatic_background {
                        tool_handoff::automatic_handoff_reason(foreground_budget)
                    } else {
                        "by the user".to_string()
                    };
                    let bg_msg = format!(
                        "Tool '{}' was moved to background {} (task_id: {}).\n\n{}",
                        tc.name,
                        reason,
                        bg_info.task_id,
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

                // NOTE: We do NOT inject between tools (non-urgent) because that would
                // place user text between tool_results, which may violate API constraints.
                // All non-urgent injection happens at Point D after all tools are done.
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
                self.take_post_tool_soft_interrupt()
            {
                for event in Self::build_soft_interrupt_events(injected, point, None) {
                    let _ = event_tx.send(event);
                }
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
pub(super) fn take_relayed_round(
    text: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    results: &mut std::collections::HashMap<String, (String, bool)>,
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
        user.push(ContentBlock::ToolResult {
            tool_use_id: tc.id.clone(),
            content,
            is_error: is_error.then_some(true),
        });
    }
    Some((assistant, user))
}

#[cfg(test)]
mod relayed_round_tests {
    use super::*;

    #[test]
    fn completed_remote_round_is_split_with_its_text() {
        let mut text = "Looking.".to_string();
        let mut calls = vec![
            ToolCall {
                id: "a".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "ls"}),
                intent: None,
                thought_signature: None,
            },
            ToolCall {
                id: "b".into(),
                name: "bash".into(),
                input: serde_json::json!({}),
                intent: None,
                thought_signature: None,
            },
        ];
        let mut results = std::collections::HashMap::new();
        results.insert("a".to_string(), ("out".to_string(), false));
        let (assistant, user) =
            take_relayed_round(&mut text, &mut calls, &mut results).expect("round");
        assert!(text.is_empty());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "b");
        assert!(matches!(&assistant[0], ContentBlock::Text { text, .. } if text == "Looking."));
        assert!(matches!(&assistant[1], ContentBlock::ToolUse { id, .. } if id == "a"));
        assert!(
            matches!(&user[0], ContentBlock::ToolResult { tool_use_id, content, .. } if tool_use_id == "a" && content == "out")
        );
        assert!(take_relayed_round(&mut text, &mut calls, &mut results).is_none());
    }
}
