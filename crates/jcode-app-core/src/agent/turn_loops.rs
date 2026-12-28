use super::messages::AttemptUsage;
use super::response_recovery::MalformedToolCallInfo;
use super::streaming::StreamUsageRecorder;
use super::turn_streaming_mpsc::NetworkRecoveryAction;
use super::*;
use crate::{terminal_eprintln as eprintln, terminal_print as print, terminal_println as println};

#[path = "provider_prewarm.rs"]
mod provider_prewarm;

#[path = "turn_loop_policy.rs"]
mod turn_loop_policy;

#[path = "turn_network_recovery_blocking.rs"]
mod turn_network_recovery_blocking;

impl Agent {
    #[cfg(test)]
    pub(super) async fn run_turn(&mut self, print_output: bool) -> Result<String> {
        self.run_turn_observed(&self.claim_server_turn()?, print_output, None)
            .await
    }

    /// Run turns until no more tool calls.
    pub(super) async fn run_turn_observed(
        &mut self,
        lease: &TurnLease,
        print_output: bool,
        status: Option<&crate::server::CaptureStatus>,
    ) -> Result<String> {
        let _runtime_activity =
            crate::runtime_activity::global().try_enter_session(&self.session.id)?;
        self.ensure_session_lease()?;
        self.set_log_context();
        let usage_turn_id = self.model_usage_turn_id();
        crate::session_metrics::record_turn(&self.session.id);
        // Mark this session as actively streaming for presence UIs (e.g. the
        // macOS menu bar indicator). Cleared automatically on every exit path.
        let _streaming_guard = crate::session::StreamingGuard::new(self.session.id.clone());
        // Register this turn's cancel signal so session-level cancels reach
        // this in-flight turn even through stale control handles (issue #428).
        let _turn_cancel_guard = crate::turn_cancel_registry::register_active_turn(
            &self.session.id,
            self.graceful_shutdown.clone(),
        );
        let mut final_text = String::new();
        let mut preview_shown = false;
        let mut omission_shown = false;
        let trace = trace_enabled();
        let mut context_limit_retries = 0u32;
        let mut incomplete_continuations = 0u32;
        let mut empty_post_tool_continuations = 0u32;
        let mut fable_guardrail_reconsiderations = 0u32;
        let mut sequential_single_tool_rounds = 0u32;
        let mut batch_nudge_pending = false;
        let mut turn_tool_calls = 0usize;
        let mut todo_nudge_sent = false;
        let mut consecutive_malformed_tool_rounds = 0u32;
        let mut receipts = super::streaming::ToolReceipts::default();
        let mut network_recovery = crate::network_retry::NetworkRecoveryTracker::new();

        'turn_loop: loop {
            self.ensure_creation_policy_provider()?;
            // Do not start another provider request once a cancel has been
            // observed; the loop is re-entered by several recovery paths
            // (issue #732, regression of #428).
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
            let repaired = self.repair_missing_tool_outputs();
            if repaired > 0 {
                logging::warn(&format!(
                    "Recovered {} missing tool output(s) before API call",
                    repaired
                ));
            }
            self.bind_provider_workspace();
            let (tools, split_prompt, messages) = if self.provider.owns_agent_loop() {
                self.native_agent_request()
            } else {
                // Start provider transport setup before deriving and potentially
                // compacting the request history. This is the first point where the
                // stable request settings are available.
                let mut tools = self.tool_definitions().await;
                let mut split_prompt = self.build_system_prompt_split(None);
                self.provider
                    .prewarm(&tools, &split_prompt.static_part)
                    .await;
                let (messages, compaction_event) = self.messages_for_provider();
                if let Some(event) = compaction_event {
                    // Reset cache tracker and tool lock on compaction since the message history changes
                    self.cache_tracker.reset();
                    self.kv_cache_monitor.reset();
                    self.locked_tools = None;
                    if print_output {
                        let tokens_str = event
                            .pre_tokens
                            .map(|t| format!(" ({} tokens)", t))
                            .unwrap_or_default();
                        crate::terminal_println!(
                            "📦 Context compacted ({}){}",
                            event.trigger,
                            tokens_str
                        );
                    }
                    // Compaction clears the tool lock, so rebuild the foreground
                    // request metadata rather than relying on the pre-compaction snapshot.
                    tools = self.tool_definitions().await;
                    split_prompt = self.build_system_prompt_split(None);
                }

                (tools, split_prompt, messages)
            };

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
                self.build_memory_prompt_nonblocking_shared(std::sync::Arc::clone(&messages), None)
            };
            // Use split prompt for better caching - static content cached, dynamic not
            self.log_prompt_prefix_accounting(&split_prompt, &tools);

            // Check for client-side cache violations before memory injection.
            // Memory is an ephemeral suffix that changes each turn; tracking it would cause
            // false-positive violations every turn (prior turn's memory ≠ current history prefix).
            self.record_client_cache_request(&messages);

            // The request snapshot now owns everything the provider needs. Drop
            // the session's derived transcript copy before the network wait.
            self.session.release_provider_messages_cache();

            // Inject memory as a user message at the end (preserves cache prefix)
            let mut messages_with_memory: Vec<Message> = messages.iter().cloned().collect();
            if let Some(memory) = memory_pending.as_ref() {
                let memory_count = memory.count.max(1);
                let age_ms = memory.computed_at.elapsed().as_millis() as u64;
                crate::memory::record_injected_prompt(&memory.prompt, memory_count, age_ms);
                self.record_memory_injection_in_session(memory);
                logging::info(&format!(
                    "Memory injected as message ({} chars)",
                    memory.prompt.len()
                ));
                let (memory_msg, _persisted) = self.prepare_memory_injection_message(memory);
                messages_with_memory.push(memory_msg);
            }
            if Self::should_inject_batch_nudge(
                batch_nudge_pending,
                tools.iter().any(|tool| tool.name == "batch"),
            ) {
                messages_with_memory.push(Message::user(Self::BATCH_NUDGE));
                batch_nudge_pending = false;
                sequential_single_tool_rounds = 0;
            }
            if !todo_nudge_sent
                && turn_tool_calls > Self::TOOL_CALLS_BEFORE_TODO_NUDGE
                && tools.iter().any(|tool| tool.name == "todo")
                && crate::todo::load_todos(&self.session.id)
                    .map(|t| t.is_empty())
                    .unwrap_or(false)
            {
                messages_with_memory.push(Message::user(Self::TODO_NUDGE));
                todo_nudge_sent = true;
            }
            // Background features (memory recall) can hit a plan limit with no
            // visible failure. Surface it once through the agent so every UI
            // shows the upgrade prompt instead of silently degrading.
            // Agents without memory (auth smoke tests, headless probes) leave
            // the notice for a user-facing session.
            if let Some(notice) = (self.memory_enabled && !self.provider.owns_agent_loop())
                .then(crate::subscription_notice::take)
                .flatten()
            {
                crate::subscription_notice::show_upgrade_card(&notice, &self.session.id);
                messages_with_memory.push(Message::user(&Self::plan_limit_reminder(&notice)));
            }

            logging::info(&format!(
                "API call starting: {} messages, {} tools",
                messages_with_memory.len(),
                tools.len()
            ));
            let api_start = Instant::now();
            if let Some(status) = status {
                status.request();
            }

            // Publish status for TUI to show during Task execution
            Bus::global().publish(BusEvent::SubagentStatus(SubagentStatus {
                session_id: self.session.id.clone(),
                status: "calling API".to_string(),
                model: Some(self.provider.model()),
            }));

            let stamped = (crate::config::config().features.message_timestamps
                && !self.provider.owns_agent_loop())
            .then(|| Message::with_timestamps(&messages_with_memory));
            let send_messages = stamped.as_deref().unwrap_or(&messages_with_memory);
            let prompt_has_recent_tool_result = Self::messages_end_with_tool_result(send_messages);
            self.last_status_detail = None;
            self.provider.set_session_id(&self.session.id);
            self.provider
                .set_soft_interrupt_queue(self.soft_interrupt_queue());
            let mut usage = AttemptUsage::for_agent(self);
            let hosted = crate::serverless_client::continuity::Tracking::new(
                &self.session,
                self.provider.name(),
                lease.hosted.as_ref(),
            )?;
            let completion = tokio::select! {
                biased;
                _ = self.graceful_shutdown.notified() => break 'turn_loop,
                result = hosted.bind(self.provider.complete_split(
                    send_messages,
                    &tools,
                    &split_prompt.static_part,
                    &split_prompt.dynamic_part,
                    self.provider_session_id.as_deref(),
                )) => result,
            };
            self.sync_bound_account_route();
            let mut stream = match completion {
                Ok(stream) => stream,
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
                        Self::count_compaction_retry(&mut context_limit_retries)?;
                        continue 'turn_loop;
                    }
                    if let Some(reason) =
                        crate::network_retry::classify_network_interruption(e.as_ref())
                    {
                        match self
                            .wait_for_network_recovery_blocking(
                                &mut network_recovery,
                                &reason,
                                &err_chain,
                                false,
                                print_output,
                                false,
                            )
                            .await
                        {
                            NetworkRecoveryAction::Retry => continue 'turn_loop,
                            NetworkRecoveryAction::Cancelled => return Ok(final_text),
                            NetworkRecoveryAction::GiveUp => {}
                        }
                    }
                    self.record_failed_account_route(&err_chain);
                    return Err(e);
                }
            };

            // The provider returned an owned stream, so the request transcript
            // copies are no longer needed while the response is consumed.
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
                vec![("mode", "blocking".to_string())],
            );

            Bus::global().publish(BusEvent::SubagentStatus(SubagentStatus {
                session_id: self.session.id.clone(),
                status: "streaming".to_string(),
                model: Some(self.provider.model()),
            }));

            let mut text_content = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut current_tool: Option<String> = None;
            let mut streaming_tools: HashMap<String, (ToolCall, String)> = HashMap::new();
            let mut generated_image_contexts: Vec<Vec<ContentBlock>> = Vec::new();
            let mut usage_recorder = StreamUsageRecorder::new(&self.session.id);
            let mut saw_message_end = false;
            let mut stop_reason: Option<String> = None;
            let mut _thinking_start: Option<Instant> = None;
            let provider_name = self.provider.name().to_string();
            let store_reasoning_content =
                crate::provider::stores_reasoning_content_for_context(&provider_name);
            let mut reasoning =
                crate::message::StreamedReasoning::new(&provider_name, store_reasoning_content);
            // Provider-executed tool items (e.g. native web search), stored
            // verbatim at their position in the response for exact replay.
            let mut provider_native_items =
                jcode_message_types::provider_native::ProviderNativeItems::default();
            // Track tool results from provider (already executed by Claude Code CLI)
            let mut sdk_tool_results: std::collections::HashMap<String, (String, bool)> =
                std::collections::HashMap::new();
            let mut openai_native_compaction: Option<(String, usize)> = None;

            let mut retry_after_compaction = false;
            let mut retry_after_network_recovery = false;
            let mut executed_native_tool = false;
            while let Some(event) = tokio::select! {
                biased;
                _ = self.graceful_shutdown.notified() => None,
                event = stream.next() => event,
            } {
                let event = match self.prepare_stream_item(
                    event,
                    executed_native_tool || saw_message_end,
                    &mut text_content,
                    &mut tool_calls,
                    &mut sdk_tool_results,
                    None,
                ) {
                    Ok(event) => event,
                    Err(e) if self.provider.owns_agent_loop() => {
                        self.checkpoint_relay_error(&crate::util::format_error_chain(&e));
                        return Err(e);
                    }
                    Err(e) => {
                        let err_str = crate::util::format_error_chain(&e);
                        usage_recorder.finish();
                        if self.try_auto_compact_after_context_limit(&err_str) {
                            self.record_failed_account_route(&err_str);
                            log_agent_provider_stream_lifecycle(
                                logging::LogLevel::Warn,
                                self,
                                "stream_error_retry_after_compaction",
                                api_start,
                                vec![
                                    ("mode", "blocking".to_string()),
                                    ("error", err_str.clone()),
                                    (
                                        "context_limit_retries",
                                        (context_limit_retries + 1).to_string(),
                                    ),
                                ],
                            );
                            Self::count_compaction_retry(&mut context_limit_retries)?;
                            retry_after_compaction = true;
                            break;
                        }
                        if let Some(reason) = self.stream_interruption(&e) {
                            match self
                                .wait_for_network_recovery_blocking(
                                    &mut network_recovery,
                                    &reason,
                                    &err_str,
                                    false,
                                    print_output,
                                    !text_content.is_empty(),
                                )
                                .await
                            {
                                NetworkRecoveryAction::Retry => {
                                    retry_after_network_recovery = true;
                                    break;
                                }
                                NetworkRecoveryAction::Cancelled => return Ok(final_text),
                                NetworkRecoveryAction::GiveUp => {}
                            }
                        }
                        self.record_failed_account_route(&err_str);
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Error,
                            self,
                            "stream_error",
                            api_start,
                            vec![("mode", "blocking".to_string()), ("error", err_str)],
                        );
                        return Err(e);
                    }
                };

                receipts.observe(&event, saw_message_end)?;
                if let Some(status) = status
                    && !matches!(event, StreamEvent::TokenUsage { .. })
                {
                    status.observe(&event);
                }
                executed_native_tool |= crate::network_retry::stream_event_commits_work(&event);
                let input_tool_id = match &event {
                    StreamEvent::ToolInputDeltaFor { id, .. }
                    | StreamEvent::ToolUseEndFor { id } => Some(id.clone()),
                    _ => current_tool.clone(),
                };
                match event {
                    StreamEvent::ThinkingStart => {
                        // Track start but don't print - wait for ThinkingDone
                        _thinking_start = Some(Instant::now());
                    }
                    StreamEvent::ThinkingDelta(thinking_text) => {
                        // Display reasoning content only if enabled
                        if print_output && crate::config::config().display.show_thinking {
                            crate::terminal_println!("💭 {}", thinking_text);
                        }
                        // Always capture reasoning text so it can be persisted as a
                        // history-only trace, regardless of provider replay support.
                        reasoning.push_text(&thinking_text);
                    }
                    StreamEvent::ThinkingSignatureDelta(signature) => {
                        reasoning.push_signature(&signature);
                    }
                    StreamEvent::ThinkingEnd => {
                        reasoning.end_block(text_content.len(), &mut provider_native_items);
                        // Don't print here - ThinkingDone has accurate timing
                        _thinking_start = None;
                    }
                    StreamEvent::ThinkingDone { duration_secs } => {
                        // Bridge provides accurate wall-clock timing
                        if print_output {
                            println!("Thought for {:.1}s\n", duration_secs);
                        }
                    }
                    StreamEvent::TextDelta(text) => {
                        if print_output {
                            crate::terminal_print!("{}", text);
                            io::stdout().flush()?;
                        }
                        text_content.push_str(&text);
                    }
                    StreamEvent::TextSuffixReplace { old_text, new_text } => {
                        if provider_native_items.replace_text_suffix(
                            &mut text_content,
                            &old_text,
                            &new_text,
                        ) && print_output
                        {
                            // Plain stdout cannot retract already printed deltas.
                            // Still surface the real source links to CLI users.
                            crate::terminal_print!("\n{}", new_text);
                            io::stdout().flush()?;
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
                        if trace {
                            eprintln!("\n[trace] tool_use_start name={} id={}", name, id);
                        }
                        if print_output {
                            print!("\n[{}] ", name);
                            io::stdout().flush()?;
                        }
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
                            // Parse the accumulated JSON
                            let tool_input =
                                ToolCall::parse_streamed_input_to_object(&current_tool_input);
                            tool.input = tool_input.clone();
                            tool.intent = ToolCall::intent_from_input(&tool_input);

                            if trace {
                                if current_tool_input.trim().is_empty() {
                                    eprintln!("[trace] tool_input {} (empty)", tool.name);
                                } else if tool_input == serde_json::Value::Null {
                                    eprintln!(
                                        "[trace] tool_input {} (raw) {}",
                                        tool.name, current_tool_input
                                    );
                                } else {
                                    let pretty = serde_json::to_string_pretty(&tool_input)
                                        .unwrap_or_else(|_| tool_input.to_string());
                                    eprintln!("[trace] tool_input {} {}", tool.name, pretty);
                                }
                            }

                            if print_output {
                                // Show brief tool info
                                print_tool_summary(&tool);
                            }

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
                        // SDK already executed this tool, store the result
                        if trace {
                            eprintln!(
                                "[trace] sdk_tool_result id={} is_error={} content_len={}",
                                tool_use_id,
                                is_error,
                                content.len()
                            );
                        }
                        sdk_tool_results.insert(tool_use_id, (content, is_error));
                        self.checkpoint_receipts(
                            &mut text_content,
                            &mut tool_calls,
                            &mut sdk_tool_results,
                            None,
                        )?;
                    }
                    StreamEvent::GeneratedImage {
                        id,
                        path,
                        metadata_path,
                        output_format,
                        revised_prompt,
                    } => {
                        if trace {
                            eprintln!(
                                "[trace] generated_image id={} format={} path={} metadata={}",
                                id,
                                output_format,
                                path,
                                metadata_path.as_deref().unwrap_or("none")
                            );
                        }
                        if print_output {
                            let summary = crate::message::generated_image_summary(
                                &path,
                                metadata_path.as_deref(),
                                &output_format,
                                revised_prompt.as_deref(),
                            );
                            eprintln!(
                                "\n[{}] {}",
                                crate::message::GENERATED_IMAGE_TOOL_NAME,
                                summary
                            );
                        }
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
                    }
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
                        if accepted && let Some(status) = status {
                            let [input, output, ..] = usage.counters();
                            status.usage(
                                usage.prompt_tokens.or(input),
                                output,
                                usage.pricing()
                                    == Some(crate::protocol::UsagePricingStatus::Partial),
                                usage.mirror,
                            );
                        }
                        if accepted && trace {
                            let [input, output, read, write] = usage.counter_labels();
                            eprintln!(
                                "[trace] token_usage input={input} output={output} cache_read={read} cache_write={write}"
                            );
                        }
                    }
                    StreamEvent::ConnectionType { connection } => {
                        if trace {
                            eprintln!("[trace] connection_type={}", connection);
                        }
                        crate::telemetry::record_connection_type(&connection);
                        self.last_connection_type = Some(connection);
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
                        if print_output
                            && let ServerEvent::SoftInterruptInjected {
                                content,
                                display_role: Some(role),
                                ..
                            } = event
                            && role == "system"
                            && let Some(summary) = crate::todo::auto_poke_display_summary(&content)
                        {
                            eprintln!("{summary}");
                        }
                    }
                    StreamEvent::ConnectionPhase { phase } => {
                        if trace {
                            eprintln!("[trace] connection_phase={}", phase);
                        }
                    }
                    StreamEvent::StatusDetail { detail } => {
                        let notice = match detail.as_str() {
                            crate::message::video::PREVIEW => Some(&mut preview_shown),
                            crate::message::video::PREVIEW_OMITTED => Some(&mut omission_shown),
                            _ => None,
                        };
                        if print_output
                            && let Some(shown) = notice
                            && !*shown
                        {
                            eprintln!("{detail}");
                            *shown = true;
                        }
                        if trace {
                            eprintln!("[trace] status_detail={}", detail);
                        }
                        self.last_status_detail = Some(detail);
                    }
                    // The provider already applied the serving identity. The
                    // non-interactive loop has no attached header to refresh.
                    StreamEvent::CacheObservation(_)
                    | StreamEvent::CacheWriteTtls(_)
                    | StreamEvent::ServingAccount { .. } => {}
                    StreamEvent::ServingRoute { model, auth_method } => {
                        usage.observe_mobile_model(&model, Some(auth_method));
                    }
                    StreamEvent::ServiceTier { tier, .. } => {
                        if trace {
                            eprintln!("[trace] provider_service_tier={tier}");
                        }
                    }
                    StreamEvent::ResolvedModel { model } => {
                        usage.observe_mobile_model(&model, None);
                        usage_recorder.resolve_model(model);
                    }
                    StreamEvent::RetryRollback { attempt, max } => {
                        // Preserve reported usage from the failed attempt, but
                        // never let its model, counters or cost bleed into the retry.
                        usage_recorder.finish();
                        usage.rollback();
                        // Transient transport fault mid-stream; the provider is
                        // replaying the request. Discard this attempt's partial
                        // output so the replay doesn't duplicate it in history.
                        logging::warn(&format!(
                            "Mid-stream retry rollback (attempt {}/{}): discarding partial output ({} text chars, {} tool calls)",
                            attempt,
                            max,
                            text_content.len(),
                            tool_calls.len(),
                        ));
                        if print_output && !text_content.is_empty() {
                            // Already-printed text can't be unprinted on a plain
                            // stdout stream; mark the discontinuity instead.
                            println!("\n[connection interrupted, retrying response from the top]");
                            io::stdout().flush()?;
                        }
                        text_content.clear();
                        tool_calls.clear();
                        current_tool = None;
                        streaming_tools.clear();
                        sdk_tool_results.clear();
                        generated_image_contexts.clear();
                        reasoning.clear();
                        provider_native_items.clear();
                        openai_native_compaction = None;
                        saw_message_end = false;
                        stop_reason = None;
                    }
                    StreamEvent::ProviderNative { provider, item } => {
                        if print_output
                            && let Some(display) =
                                jcode_message_types::provider_native::provider_native_display(
                                    &provider, &item,
                                )
                        {
                            match display.output {
                                None => print!("\n[{}] ", display.name),
                                Some(output) => println!(
                                    "\n[{}] {}",
                                    display.name,
                                    crate::util::truncate_str(&output, 200)
                                ),
                            }
                            io::stdout().flush()?;
                        }
                        provider_native_items.push(text_content.len(), provider, item);
                    }
                    StreamEvent::TextDone => {}
                    StreamEvent::MessageEnd {
                        stop_reason: reason,
                    } => {
                        saw_message_end = true;
                        if reason.is_some() {
                            stop_reason = reason;
                        }
                        // A provider may still send accounting and tool receipts.
                    }
                    StreamEvent::SessionId(sid) => {
                        if trace {
                            eprintln!("[trace] session_id {}", sid);
                        }
                        self.provider_session_id = Some(sid.clone());
                        self.session.provider_session_id = Some(sid);
                    }
                    StreamEvent::UpstreamProvider { provider } => {
                        // Log upstream provider for local trace output
                        if trace {
                            eprintln!("[trace] upstream_provider={}", provider);
                        }
                        self.last_upstream_provider = Some(provider);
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
                                .get_or_insert((encrypted_content, self.session.messages.len()));
                        }
                        if print_output {
                            let tokens_str = pre_tokens
                                .map(|t| format!(" ({} tokens)", t))
                                .unwrap_or_default();
                            crate::terminal_println!(
                                "📦 Context compacted ({}){}",
                                trigger,
                                tokens_str
                            );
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
                    // prepare_stream_item normalizes both error representations.
                    StreamEvent::Error {
                        message,
                        retry_after_secs,
                    } => {
                        return Err(StreamError::new(message, retry_after_secs).into());
                    }
                }
            }

            usage_recorder.finish();
            if retry_after_compaction {
                log_agent_provider_stream_lifecycle(
                    logging::LogLevel::Info,
                    self,
                    "retry_after_compaction",
                    api_start,
                    vec![("mode", "blocking".to_string())],
                );
                continue 'turn_loop;
            }
            if !retry_after_network_recovery
                && !self.provider.owns_agent_loop()
                && !saw_message_end
                && !executed_native_tool
                && !self.is_graceful_shutdown()
                && !self.provider.handles_tools_internally()
            {
                match self
                    .wait_for_network_recovery_blocking(
                        &mut network_recovery,
                        "stream ended unexpectedly without message completion",
                        "stream EOF before message_end",
                        true,
                        print_output,
                        !text_content.is_empty(),
                    )
                    .await
                {
                    NetworkRecoveryAction::Retry => {
                        retry_after_network_recovery = true;
                    }
                    NetworkRecoveryAction::Cancelled => return Ok(final_text),
                    NetworkRecoveryAction::GiveUp => {}
                }
            }
            if retry_after_network_recovery {
                log_agent_provider_stream_lifecycle(
                    logging::LogLevel::Info,
                    self,
                    "retry_after_network_recovery",
                    api_start,
                    vec![("mode", "blocking".to_string())],
                );
                continue 'turn_loop;
            }
            self.checkpoint_receipts(
                &mut text_content,
                &mut tool_calls,
                &mut sdk_tool_results,
                None,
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
                    ("mode", "blocking".to_string()),
                    ("saw_message_end", saw_message_end.to_string()),
                ],
            );

            self.record_attempt_metrics(&usage).await;

            if print_output && !usage.is_empty() {
                print!("\n{}\n", usage.token_summary());
                io::stdout().flush()?;
            }

            self.last_usage = usage.snapshot();

            let visible_text_is_empty = text_content.trim().is_empty();

            // Add assistant message to history. Avoid persisting whitespace-only text as a
            // successful visible answer: some OpenRouter/Kimi tool continuations can finish
            // cleanly with only spaces despite non-zero output tokens. Persisting that makes the
            // UI look like the agent stopped after tools with no explanation.
            let mut content_blocks = Vec::new();
            if !provider_native_items.is_empty() {
                content_blocks.extend(provider_native_items.interleave(&text_content));
            } else if !text_content.is_empty() && !visible_text_is_empty {
                content_blocks.push(ContentBlock::Text {
                    text: text_content.clone(),
                    cache_control: None,
                });
            }
            reasoning.append_remaining(&mut content_blocks);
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

            if let Some((encrypted_content, compacted_count)) = openai_native_compaction.take() {
                let _ = self.apply_openai_native_compaction(encrypted_content, compacted_count)?;
            }

            if self.provider.owns_agent_loop()
                || (tool_calls.is_empty() && self.provider.handles_tools_internally())
            {
                final_text = text_content;
                break;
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

            // If no tool calls, we're done
            if tool_calls.is_empty() {
                if self.maybe_reconsider_fable_guardrail(
                    stop_reason.as_deref(),
                    &mut fable_guardrail_reconsiderations,
                )? {
                    continue;
                }
                if self.maybe_continue_empty_post_tool_response(
                    visible_text_is_empty,
                    prompt_has_recent_tool_result,
                    stop_reason.as_deref(),
                    &mut empty_post_tool_continuations,
                )? {
                    continue;
                }
                if self.maybe_continue_incomplete_response(
                    stop_reason.as_deref(),
                    &mut incomplete_continuations,
                )? {
                    continue;
                }
                // Surface silent guardrail/refusal stops instead of returning
                // an empty final answer with no explanation.
                if let Some(notice) = Self::provider_guardrail_notice(
                    stop_reason.as_deref(),
                    visible_text_is_empty,
                    !reasoning.text().trim().is_empty(),
                ) {
                    logging::warn(&format!(
                        "{}: turn ended with no visible output (stop_reason={:?})",
                        Self::empty_turn_log_event(stop_reason.as_deref()),
                        stop_reason
                    ));
                    if print_output {
                        use std::io::IsTerminal;
                        let terminal = std::io::stdout().is_terminal();
                        if let Some(block) = crate::output_style::terminal_provider_block(
                            stop_reason.as_deref(),
                            &notice,
                            terminal,
                        ) {
                            println!("\n{block}");
                        } else if terminal {
                            // An ordinary empty response is not a refusal.
                            println!("\n{notice}");
                        } else {
                            println!("\n[provider guardrail] {notice}");
                        }
                    }
                    if text_content.trim().is_empty() {
                        text_content = format!("[provider guardrail] {}", notice);
                    }
                }
                logging::info("Turn complete - no tool calls, returning");
                if print_output {
                    println!();
                }
                final_text = text_content;
                break;
            }

            logging::info(&format!(
                "Turn has {} tool calls to execute",
                tool_calls.len()
            ));

            turn_tool_calls += tool_calls.len();
            let used_batch = tool_calls.iter().any(|tc| tc.name == "batch");
            sequential_single_tool_rounds = Self::update_sequential_tool_rounds(
                sequential_single_tool_rounds,
                tool_calls.len(),
                used_batch,
            );
            if sequential_single_tool_rounds >= Self::SEQUENTIAL_TOOL_ROUNDS_BEFORE_BATCH_NUDGE {
                batch_nudge_pending = true;
            }

            // Execute tools and add results
            let mut malformed_calls: Vec<MalformedToolCallInfo> = Vec::new();
            let mut executed_valid_call = false;
            let mut tool_results_dirty = false;
            for (index, tc) in tool_calls.iter().enumerate() {
                if self.is_graceful_shutdown() {
                    self.checkpoint_stopped_tools()?;
                    break 'turn_loop;
                }
                if index > 0
                    && super::turn_streaming_mpsc::has_user_prompt(&self.soft_interrupt_queue)
                {
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: "[Skipped: user interrupted]".into(),
                            is_error: Some(true),
                        }],
                    );
                    tool_results_dirty = true;
                    continue;
                }
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| self.session.id.clone());

                if let Some(error_msg) = tc.validation_error() {
                    malformed_calls.push(MalformedToolCallInfo {
                        name: tc.name.clone(),
                        error: error_msg.clone(),
                    });
                    logging::warn(&error_msg);
                    Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                        session_id: self.session.id.clone(),
                        message_id: message_id.clone(),
                        tool_call_id: tc.id.clone(),
                        tool_name: tc.name.clone(),
                        status: ToolStatus::Error,
                        intent: tc.intent.clone(),
                        title: None,
                    }));
                    if print_output {
                        println!("\n  → {}", error_msg);
                    }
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

                // SDK didn't execute this tool, run it locally
                if print_output {
                    print!("\n  → ");
                    io::stdout().flush()?;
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
                Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                    session_id: self.session.id.clone(),
                    message_id: message_id.clone(),
                    tool_call_id: tc.id.clone(),
                    tool_name: tc.name.clone(),
                    status: ToolStatus::Running,
                    intent: tc.intent.clone(),
                    title: None,
                }));

                logging::info(&format!("Tool starting: {}", tc.name));
                let tool_start = Instant::now();

                // Publish status for TUI to show during Task execution
                Bus::global().publish(BusEvent::SubagentStatus(SubagentStatus {
                    session_id: self.session.id.clone(),
                    status: format!("running {}", tc.name),
                    model: Some(self.provider.model()),
                }));

                let result = super::turn_streaming_mpsc::execute_with_background(
                    self.registry.clone(),
                    tc.name.clone(),
                    tc.input.clone(),
                    ctx,
                    self.soft_interrupt_queue(),
                )
                .await;
                crate::telemetry::record_tool_call();
                self.unlock_tools_if_needed(&tc.name);
                let tool_elapsed = tool_start.elapsed();
                logging::info(&format!(
                    "Tool finished: {} in {:.2}s",
                    tc.name,
                    tool_elapsed.as_secs_f64()
                ));

                match result {
                    Ok(output) => {
                        let output =
                            cap_tool_output_for_history(&self.session.id, &tc.name, output);
                        Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                            session_id: self.session.id.clone(),
                            message_id: message_id.clone(),
                            tool_call_id: tc.id.clone(),
                            tool_name: tc.name.clone(),
                            status: ToolStatus::Completed,
                            intent: tc.intent.clone(),
                            title: output.title.clone(),
                        }));

                        if trace {
                            eprintln!(
                                "[trace] tool_exec_done name={} id={}\n{}",
                                tc.name, tc.id, output.output
                            );
                        }
                        if print_output {
                            let preview = if output.output.len() > 200 {
                                format!("{}...", crate::util::truncate_str(&output.output, 200))
                            } else {
                                output.output.clone()
                            };
                            println!("{}", preview.lines().next().unwrap_or("(done)"));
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
                        crate::telemetry::record_tool_failure();
                        Bus::global().publish(BusEvent::ToolUpdated(ToolEvent {
                            session_id: self.session.id.clone(),
                            message_id: message_id.clone(),
                            tool_call_id: tc.id.clone(),
                            tool_name: tc.name.clone(),
                            status: ToolStatus::Error,
                            intent: tc.intent.clone(),
                            title: None,
                        }));

                        let (error_msg, blocks) =
                            tool_error_result(&self.session.id, &tc.id, &mut e);
                        if trace {
                            eprintln!(
                                "[trace] tool_exec_error name={} id={} {}",
                                tc.name, tc.id, error_msg
                            );
                        }
                        if print_output {
                            println!("{}", error_msg);
                        }
                        self.add_message_with_duration(
                            Role::User,
                            blocks,
                            Some(tool_elapsed.as_millis() as u64),
                        );
                        tool_results_dirty = true;
                        if e.is::<crate::tool::remote_exec::UnknownToolOutcome>() {
                            self.finish_uncertain_round(e, &tool_calls[index + 1..], None)?;
                            break;
                        }
                    }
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
            // retrying the same malformed round forever.
            self.handle_malformed_tool_round(
                &malformed_calls,
                executed_valid_call,
                &mut consecutive_malformed_tool_rounds,
                &tools,
            )?;

            if print_output {
                println!();
            }

            // Check for soft interrupts (e.g. Telegram messages) and inject them for the next turn
            self.maybe_queue_swarm_nudge(&lease.swarm_nudge, &tools);
            let injected = self.inject_soft_interrupts();
            if print_output {
                for item in &injected {
                    if let Some(summary) = crate::todo::auto_poke_display_summary(&item.content) {
                        eprintln!("{summary}");
                    }
                }
            }
            if !injected.is_empty() {
                let total_chars: usize = injected.iter().map(|item| item.content.len()).sum();
                logging::info(&format!(
                    "Soft interrupt injected into headless turn ({} message(s), {} chars)",
                    injected.len(),
                    total_chars
                ));
            }
        }

        Ok(final_text)
    }
}

#[cfg(test)]
#[path = "turn_loops_tests.rs"]
mod tests;
