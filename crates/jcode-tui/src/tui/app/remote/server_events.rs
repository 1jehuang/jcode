use super::auto_reload_loop_guard::{auto_reload_loop_guard_tripped, clear_auto_reload_loop_guard};
use super::*;
#[path = "server_events_event_dispatch.rs"]
mod event_dispatch;
pub(in crate::tui::app) use event_dispatch::handle_server_event;
#[cfg(test)]
use event_dispatch::should_defer_history_for_runtime_identity_with_allow;

#[cfg(test)]
#[path = "turn_identity_tests.rs"]
mod turn_identity_tests;

use event_dispatch::{hosted_route_rejection, should_defer_history_for_runtime_identity};

use crate::tool::selfdev::ReloadContext;
use crate::tui::TuiState;
use crate::tui::app as app_mod;
use crate::tui::app::remote::input_dispatch::restore_pending_startup_prompt_echo;
use crate::tui::app::remote::swarm_plan_core::RemoteSwarmPlanSnapshot;
use crate::tui::app::remote::swarm_status_core::swarm_status_transition_notice;
use crate::tui::app::{KvCacheMissReason, KvCacheMissSample};

#[path = "release_comparison.rs"]
mod release_comparison;
#[cfg(test)]
use release_comparison::parse_release_semver;
use release_comparison::{client_release_version, server_release_is_older_than_client};

#[cfg(test)]
#[path = "kv_cache_miss_tests.rs"]
mod kv_cache_miss_tests;

#[path = "server_events/cache_miss.rs"]
mod cache_miss;
use cache_miss::handle_kv_cache_miss;
#[cfg(test)]
#[path = "runtime_identity_tests.rs"]
mod runtime_identity_tests;

#[path = "server_events/history_fingerprint.rs"]
mod history_fingerprint;
#[cfg(test)]
use history_fingerprint::AppliedHistoryFingerprint;
use history_fingerprint::{
    history_images_match_retained, history_payload_fingerprint, last_applied_history_fingerprint,
    record_applied_history_fingerprint, should_skip_identical_history_payload,
};
#[cfg(test)]
#[path = "server_events/history_dedup_tests.rs"]
mod history_dedup_tests;

fn handle_server_event_inner(
    app: &mut App,
    event: ServerEvent,
    remote: &mut impl RemoteEventState,
) -> bool {
    if let Some(reason) = event_dispatch::wake_reason(&event) {
        app.wake_idle_hibernation_for(reason);
    }
    if let ServerEvent::Done { id } = &event
        && app.usage_reset.invalidate_requests.remove(id).is_some()
    {
        app.usage_reset.refresh_usage = true;
        return true;
    }

    if let ServerEvent::Error { id, message, .. } = &event
        && app.usage_reset.invalidate_requests.remove(id).is_some()
    {
        app.push_display_message(DisplayMessage::error(format!(
            "Reset result is unchanged, but the daemon usage cache could not be refreshed: {message}. Reconnect to refresh daemon state."
        )));
        return true;
    }

    // Control failures use the shared Error wire shape, but must not end an
    // unrelated active turn, trigger rate-limit retry, or discard draft input.
    if let ServerEvent::Error { id, message, .. } = &event
        && remote.finish_runtime_command(*id)
    {
        app.push_display_message(DisplayMessage::error(message.clone()));
        return true;
    }

    // Control responses are transcript notices, never conversation-turn activity.
    if let ServerEvent::RuntimeCommandResult {
        id,
        command,
        data,
        message,
    } = event
    {
        remote.finish_runtime_command(id);
        if command == "poke"
            && let Some(enabled) = data["poke_enabled"].as_bool()
        {
            app.auto_poke_incomplete_todos = enabled;
            app.auto_poke_default_on = enabled;
        }
        app.push_display_message(DisplayMessage::system(message));
        return true;
    }

    // Request-scoped terminals cannot settle a different locally owned turn.
    // Resumed observer turns have no request ID and retain legacy settlement.
    if let ServerEvent::Done { id } | ServerEvent::Error { id, .. } = &event
        && app.current_message_id.is_some_and(|current| current != *id)
        && app.pending_agent_model_request_id != Some(*id)
    {
        crate::logging::debug(&format!(
            "Ignoring unrelated terminal id={} while current_message_id={:?}",
            id, app.current_message_id
        ));
        return false;
    }

    let eager_stream_redraw = !crate::perf::tui_policy().enable_decorative_animations;
    if app.is_processing {
        app.last_stream_activity = Some(Instant::now());
    }

    let had_remote_resume_activity = app.remote_resume_activity.is_some();

    // A turn can start in this session without this client sending a message:
    // swarm wake delivery, background-task wakes, scheduled tasks, resume-all,
    // or another window attached to the same session. When live turn-stream
    // events arrive while this client thinks the session is idle, adopt the
    // turn so the status line/spinner reflect the in-progress work and the
    // terminal Done/Error event can settle it like a resumed remote turn.
    let externally_started_turn_event = app.current_message_id.is_none()
        && !app.is_processing
        && matches!(
            &event,
            ServerEvent::TextDelta { .. }
                | ServerEvent::TextReplace { .. }
                | ServerEvent::TextSuffixReplace { .. }
                | ServerEvent::ReasoningDelta { .. }
                | ServerEvent::ReasoningDone { .. }
                | ServerEvent::ToolStart { .. }
                | ServerEvent::ToolInput { .. }
                | ServerEvent::ToolExec { .. }
                | ServerEvent::ToolDone { .. }
                | ServerEvent::BatchProgress { .. }
                | ServerEvent::ConnectionPhase { .. }
                | ServerEvent::StatusDetail { .. }
        );
    if app.restored_failed_input.is_some()
        && matches!(
            &event,
            ServerEvent::TextDelta { .. }
                | ServerEvent::TextReplace { .. }
                | ServerEvent::TextSuffixReplace { .. }
                | ServerEvent::ReasoningDelta { .. }
                | ServerEvent::ToolStart { .. }
                | ServerEvent::ToolInput { .. }
                | ServerEvent::ToolExec { .. }
                | ServerEvent::ToolDone { .. }
                | ServerEvent::BatchProgress { .. }
        )
    {
        app.withdraw_restored_failed_input_on_resume();
    }
    if externally_started_turn_event {
        // Legacy servers may start the next turn without TurnStarted or
        // KvCacheRequest. A reconnect to an open call is not a new request.
        if app.cost.remote_call.closed {
            app.mark_stream_usage_call_boundary();
            remote.reset_call_output_tokens_seen();
        }
        app.streaming.response_output.reset();
        crate::logging::info(
            "Adopting externally started turn: stream event received while idle with no current_message_id",
        );
        app.is_processing = true;
        if app.processing_started.is_none() {
            app.processing_started = Some(Instant::now());
        }
        app.last_stream_activity = Some(Instant::now());
    }

    if matches!(
        &event,
        ServerEvent::TextDelta { .. }
            | ServerEvent::TextReplace { .. }
            | ServerEvent::TextSuffixReplace { .. }
            | ServerEvent::ReasoningDelta { .. }
            | ServerEvent::ReasoningDone { .. }
            | ServerEvent::ToolStart { .. }
            | ServerEvent::ToolInput { .. }
            | ServerEvent::ToolExec { .. }
            | ServerEvent::ToolDone { .. }
            | ServerEvent::SidePaneImages { .. }
            | ServerEvent::GeneratedImage { .. }
            | ServerEvent::BatchProgress { .. }
            | ServerEvent::TokenUsage { .. }
            | ServerEvent::KvCacheRequest { .. }
            | ServerEvent::ConnectionType { .. }
            | ServerEvent::ConnectionPhase { .. }
            | ServerEvent::StatusDetail { .. }
            | ServerEvent::MessageEnd { .. }
            | ServerEvent::RetryRollback { .. }
            | ServerEvent::UpstreamProvider { .. }
            | ServerEvent::Interrupted
            | ServerEvent::Done { .. }
            | ServerEvent::Error { .. }
    ) {
        app.remote_resume_activity = None;
    }

    let call_output_tokens_seen = remote.call_output_tokens_seen();

    match event {
        ServerEvent::TextDelta { text } => {
            if !text.is_empty() {
                app.usage_reset.openai_quota_rejected = false;
            }
            if let Some(thought_line) = App::extract_thought_line(&text) {
                let ops = app.stream_buffer.flush();
                app.apply_stream_ops(ops);
                app.insert_thought_line(thought_line);
                return eager_stream_redraw;
            }
            app.stream_message_ended = false;
            app.note_output_for_cost(&text);
            app.streaming.response_output.text(&text);
            let mut needs_redraw = false;
            if matches!(
                app.status,
                ProcessingStatus::Sending
                    | ProcessingStatus::Connecting(_)
                    | ProcessingStatus::Thinking(_)
            ) || (app.is_processing && matches!(app.status, ProcessingStatus::Idle))
            {
                app.status = ProcessingStatus::Streaming;
                needs_redraw = true;
            }
            app.resume_streaming_tps();
            let ops = app.stream_buffer.push_text(&text);
            if app.apply_stream_ops(ops) {
                needs_redraw = true;
            }
            app.last_stream_activity = Some(Instant::now());
            eager_stream_redraw && needs_redraw
        }
        ServerEvent::TextReplace { text } => {
            app.streaming.response_output.replace_text(&text);
            let ops = app.stream_buffer.flush();
            app.apply_stream_ops(ops);
            app.replace_streaming_text(text);
            app.resume_streaming_tps();
            true
        }
        ServerEvent::TextSuffixReplace { old_text, new_text } => {
            // Flush paced deltas first, otherwise they would append the old
            // marker again. Preserve retained reasoning and earlier messages.
            let ops = app.stream_buffer.flush();
            app.apply_stream_ops(ops);
            let mut corrected = app.streaming.streaming_text.clone();
            if crate::message::replace_text_suffix(&mut corrected, &old_text, &new_text).is_some() {
                app.replace_streaming_text(corrected);
            }
            true
        }
        ServerEvent::ReasoningDelta { text } => {
            app.note_output_for_cost(&text);
            // Reasoning streams live (dim+italic) before the answer, paced through
            // the same segment-aware StreamBuffer as normal text so provider
            // bursts trickle in smoothly and ordering is preserved without
            // flushing the backlog.
            // Surface active reasoning in the status line. The server emits a
            // `ConnectionPhase::Streaming` when reasoning starts (to kick off the
            // client TPS timer), so the status arrives here as `Streaming`; flip it
            // to `Thinking` while reasoning deltas flow. The next `TextDelta` moves
            // it back to `Streaming`.
            app.stream_message_ended = false;
            if !matches!(app.status, ProcessingStatus::RunningTool(_)) {
                let thinking_start = *app.thinking_start.get_or_insert_with(Instant::now);
                if !matches!(app.status, ProcessingStatus::Thinking(_)) {
                    app.status = ProcessingStatus::Thinking(thinking_start);
                }
            }
            app.resume_streaming_tps();
            // The server always streams reasoning; whether to *render* it is
            // this client's choice (mirroring the local-turn path, which gates
            // on the same config). Hidden reasoning still drives the status
            // line and stall-guard activity above.
            if crate::config::config().display.reasoning_enabled() {
                let ops = app.stream_buffer.push_reasoning(&text);
                app.apply_stream_ops(ops);
            }
            app.last_stream_activity = Some(Instant::now());
            eager_stream_redraw
        }
        ServerEvent::ReasoningDone { .. } => {
            app.thinking_start = None;
            // Queue the region close behind any still-buffered reasoning so it
            // lands exactly after the final reasoning character reveals.
            let ops = app.stream_buffer.push_close_reasoning();
            app.apply_stream_ops(ops);
            eager_stream_redraw
        }
        ServerEvent::ToolStart { id, name } => {
            app.streaming.response_output.tool();
            app.usage_reset.openai_quota_rejected = false;
            // Tool-call JSON is provider-generated output and is included in output-token
            // usage. Keep the TPS timer running until the server reports ToolExec; actual
            // tool execution time is excluded after that point.
            app.resume_streaming_tps();
            app.clear_active_experimental_feature_notice();
            remote.handle_tool_start(&id, &name);
            app.commit_pending_streaming_assistant_message();
            if matches!(name.as_str(), "memory") {
                crate::memory::set_state(crate::tui::info_widget::MemoryState::Embedding);
            }
            app.status = ProcessingStatus::RunningTool(name.clone());
            app.streaming_tool_calls.push(ToolCall {
                id,
                name,
                input: serde_json::Value::Null,
                intent: None,
                thought_signature: None,
            });
            eager_stream_redraw
        }
        ServerEvent::ToolInput { id, delta } => {
            app.note_output_for_cost(&delta);
            remote.handle_tool_input(id.as_deref(), &delta);
            if let Some(id) = id.as_deref() {
                let input = remote.get_tool_input(id);
                if !input.is_null()
                    && let Some(tc) = app.streaming_tool_calls.iter_mut().find(|tc| tc.id == id)
                {
                    tc.input = input;
                    tc.refresh_intent_from_input();
                }
            }
            false
        }
        ServerEvent::ToolExec { id, name } => {
            // A reconnect can resume during execution, without replaying the
            // ToolStart event that normally marks this response as tool work.
            app.streaming.response_output.tool();
            // Provider output generation for this tool call is complete, but final usage
            // snapshots often arrive later. Keep collecting deltas while excluding tool
            // runtime from the elapsed TPS denominator.
            app.pause_streaming_tps(true);
            let parsed_input = remote.get_tool_input(&id);
            let tool_call = ToolCall {
                id: id.clone(),
                name: name.clone(),
                input: parsed_input.clone(),
                intent: ToolCall::intent_from_input(&parsed_input),
                thought_signature: None,
            };
            app.note_tool_exec_features(&tool_call);
            if let Some(tc) = app.streaming_tool_calls.iter_mut().find(|tc| tc.id == id) {
                tc.input = parsed_input;
                tc.refresh_intent_from_input();
            }
            remote.handle_tool_exec(&id, &name);
            // ToolExec is authoritative: a late phase event must not leave long tools looking post-response.
            app.status = ProcessingStatus::RunningTool(name.clone());
            app.observe_tool_call(&tool_call);
            eager_stream_redraw
                || app.side_panel.focused_page_id.as_deref()
                    == Some(app_mod::observe::OBSERVE_PAGE_ID)
        }
        ServerEvent::ToolDone {
            id,
            name,
            output,
            error,
        } => super::server_event_handlers::handle_tool_done(app, remote, id, name, output, error),
        ServerEvent::GeneratedImage {
            id,
            path,
            metadata_path,
            output_format,
            revised_prompt,
        } => super::server_event_handlers::handle_generated_image(
            app,
            id,
            path,
            metadata_path,
            output_format,
            revised_prompt,
        ),
        ServerEvent::BatchProgress { progress } => {
            // A `batch` parent swallows its sub-calls' `ToolDone` events, so
            // a timed-out ask_user otherwise leaves its dead chooser open
            // locking the input until the turn ends; retire it by request id
            // (the server already auto-picked the answer).
            for subcall in progress.subcalls.iter().filter(|subcall| {
                matches!(
                    subcall.state,
                    crate::bus::BatchSubcallState::Succeeded
                        | crate::bus::BatchSubcallState::Failed
                )
            }) {
                if subcall.tool_call.name == "ask_user" {
                    // ask_user request ids embed the subcall's full
                    // ToolContext id (length-prefixed parent + subcall id);
                    // compose the same id or this lookup never matches.
                    app.retire_decision_by_request_id(&format!(
                        "decision-{}:{}:{}",
                        progress.tool_call_id.len(),
                        progress.tool_call_id,
                        subcall.tool_call.id
                    ));
                }
            }
            app.batch_progress = Some(progress);
            false
        }
        ServerEvent::KvCacheMiss {
            reason,
            missed_tokens,
            message,
            ..
        } => handle_kv_cache_miss(
            app,
            &reason,
            missed_tokens,
            message,
            crate::config::config().features.kv_cache_miss_notices,
        ),
        ServerEvent::TokenUsage {
            input,
            output,
            cache_read_input,
            cache_creation_input,
            ..
        } => {
            let was_recorded = app.kv_cache.current_api_usage_recorded;
            let call = &mut app.cost.remote_call;
            let previous = &call.usage;
            let previous_input = previous.input_tokens.unwrap_or(0);
            let previous_output = previous.output_tokens.unwrap_or(0);
            let previous_cache_read = previous.cache_read_input_tokens;
            let previous_cache_creation = previous.cache_creation_input_tokens;
            if call.closed
                || !app_mod::misc_ui::observe_call_usage(
                    &mut call.usage,
                    Some(input),
                    Some(output),
                    cache_read_input,
                    cache_creation_input,
                )
            {
                return false;
            }
            let input = call.usage.input_tokens.unwrap_or(0);
            let output = call.usage.output_tokens.unwrap_or(0);
            let cache_read_input = call.usage.cache_read_input_tokens;
            let cache_creation_input = call.usage.cache_creation_input_tokens;
            app.accumulate_streaming_output_tokens(output, call_output_tokens_seen);
            // Compaction invalidates context, not the request. Supply all
            // fields even if the latest report omitted its cache counters.
            app.apply_stream_usage_input_report(
                Some(input),
                cache_read_input,
                cache_creation_input,
            );
            app.streaming.streaming_output_tokens = output;
            // Only the cache monitor needs a prompt. Price output immediately
            // even if the provider hasn't supplied any input count yet.
            let input_delta = input.saturating_sub(previous_input);
            let output_delta = output.saturating_sub(previous_output);
            app.token_accounting.total_input_tokens = app
                .token_accounting
                .total_input_tokens
                .saturating_add(input_delta);
            app.token_accounting.total_output_tokens = app
                .token_accounting
                .total_output_tokens
                .saturating_add(output_delta);
            app.reprice_remote_call();
            let effective_prompt = |app: &App| {
                crate::tui::info_widget::effective_prompt_tokens(
                    &app.kv_cache_provider_name(),
                    input,
                    app.streaming.streaming_cache_read_tokens.unwrap_or(0),
                    app.streaming.streaming_cache_creation_tokens.unwrap_or(0),
                )
            };
            if app.record_completed_stream_cache_usage() {
                app.last_api_completed = Some(Instant::now());
                app.last_api_completed_provider = Some(<App as TuiState>::provider_name(app));
                app.last_api_completed_model = Some(<App as TuiState>::provider_model(app));
                // Effective prompt (input + read + creation), matching the
                // local push_turn_footer path: this feeds the cache
                // countdown/cold indicators as "what gets resent".
                let effective = effective_prompt(app);
                app.last_turn_input_tokens = (effective > 0).then_some(effective);
            } else if was_recorded && app.kv_cache.current_api_usage_recorded {
                let had_cache_telemetry =
                    previous_cache_read.is_some() || previous_cache_creation.is_some();
                let has_cache_telemetry = app.streaming.streaming_cache_read_tokens.is_some()
                    || app.streaming.streaming_cache_creation_tokens.is_some();
                if has_cache_telemetry {
                    let prompt = effective_prompt(app);
                    let previous_prompt = if had_cache_telemetry {
                        app.token_accounting.last_cache_prompt_tokens.unwrap_or(0)
                    } else {
                        0
                    };
                    app.token_accounting.total_cache_prompt_tokens = app
                        .token_accounting
                        .total_cache_prompt_tokens
                        .saturating_sub(previous_prompt)
                        .saturating_add(prompt);
                    app.token_accounting.last_cache_prompt_tokens = Some(prompt);
                    let reported_delta = if had_cache_telemetry {
                        input_delta
                    } else {
                        input
                    };
                    app.token_accounting.total_cache_reported_input_tokens = app
                        .token_accounting
                        .total_cache_reported_input_tokens
                        .saturating_add(reported_delta);
                    app.token_accounting.total_cache_read_tokens = app
                        .token_accounting
                        .total_cache_read_tokens
                        .saturating_sub(previous_cache_read.unwrap_or(0))
                        .saturating_add(cache_read_input.unwrap_or(0));
                    app.token_accounting.total_cache_creation_tokens = app
                        .token_accounting
                        .total_cache_creation_tokens
                        .saturating_sub(previous_cache_creation.unwrap_or(0))
                        .saturating_add(cache_creation_input.unwrap_or(0));
                    app.token_accounting.last_cache_reported_input_tokens = Some(input);
                    app.token_accounting.last_cache_read_tokens =
                        app.streaming.streaming_cache_read_tokens;
                    app.token_accounting.last_cache_creation_tokens =
                        app.streaming.streaming_cache_creation_tokens;
                }

                let effective_prompt_tokens = crate::tui::info_widget::effective_prompt_tokens(
                    &app.kv_cache_provider_name(),
                    input,
                    app.streaming.streaming_cache_read_tokens.unwrap_or(0),
                    app.streaming.streaming_cache_creation_tokens.unwrap_or(0),
                );
                let reusable_tokens = crate::compaction::reusable_cache_tokens_from_usage(
                    &app.kv_cache_provider_name(),
                    input,
                    app.streaming.streaming_cache_read_tokens,
                    app.streaming.streaming_cache_creation_tokens,
                );
                if let Some(baseline) = app.kv_cache.kv_cache_baseline.as_mut()
                    && baseline.cache_generation == app.kv_cache.cache_generation
                {
                    // Late snapshots refine the written boundary, not the
                    // uncached tail. Never recreate an invalidated baseline.
                    baseline.input_tokens = reusable_tokens;
                    baseline.completed_at = Instant::now();
                    app.token_accounting.cache_next_optimal_input_tokens = Some(reusable_tokens);
                }
                app.last_api_completed = Some(Instant::now());
                app.last_api_completed_provider = Some(<App as TuiState>::provider_name(app));
                app.last_api_completed_model = Some(<App as TuiState>::provider_model(app));
                app.last_turn_input_tokens =
                    (effective_prompt_tokens > 0).then_some(effective_prompt_tokens);
            }
            eager_stream_redraw && matches!(app.status, ProcessingStatus::Streaming)
        }
        ServerEvent::KvCacheRequest {
            system_static_hash,
            tools_hash,
            messages_hash,
            message_hashes,
            message_count,
            tool_count,
            system_static_chars,
            tools_json_chars,
            messages_json_chars,
            ephemeral_hash,
            ephemeral_chars,
            ephemeral_message_count,
        } => {
            remote.reset_call_output_tokens_seen();
            app.begin_remote_kv_cache_request(app_mod::KvCacheRequestSignature {
                wire: Default::default(),
                system_static_hash,
                tools_hash,
                messages_hash,
                message_hashes,
                message_count,
                tool_count,
                system_static_chars,
                tools_json_chars,
                messages_json_chars,
                ephemeral_hash,
                ephemeral_chars,
                ephemeral_message_count,
            });
            false
        }
        ServerEvent::ConnectionType { connection, cache } => {
            app.note_cache_connection(&connection, cache);
            app.connection_type = Some(connection);
            app.update_terminal_title();
            false
        }
        ServerEvent::Pong { .. } => false,
        ServerEvent::ConnectionPhase { phase } => {
            if let Some(listener) =
                crate::network_retry::parse_waiting_for_network_connection_phase(&phase)
            {
                app.connection_phase_started = None;
                app.status = ProcessingStatus::WaitingForNetwork { listener };
                return true;
            }
            let cp = match phase.as_str() {
                "authenticating" => crate::message::ConnectionPhase::Authenticating,
                "connecting" => crate::message::ConnectionPhase::Connecting,
                "sending request" => crate::message::ConnectionPhase::SendingRequest,
                "waiting for response" => crate::message::ConnectionPhase::WaitingForResponse,
                "streaming" => crate::message::ConnectionPhase::Streaming,
                _ if phase.starts_with("retrying (") && phase.ends_with(')') => {
                    let inner = &phase[10..phase.len() - 1];
                    let (attempt, max) = inner
                        .split_once('/')
                        .and_then(|(a, m)| Some((a.parse::<u32>().ok()?, m.parse::<u32>().ok()?)))
                        .unwrap_or((1, 1));
                    crate::message::ConnectionPhase::Retrying { attempt, max }
                }
                _ => crate::message::ConnectionPhase::Connecting,
            };
            app.stream_message_ended = false;
            app.status = if matches!(cp, crate::message::ConnectionPhase::Streaming) {
                app.resume_streaming_tps();
                app.connection_phase_started = None;
                ProcessingStatus::Streaming
            } else {
                // Start the "suspiciously long" timer when we first enter the
                // connecting group so later round-trips in a turn don't inherit
                // the whole-turn elapsed and immediately render yellow.
                if !matches!(app.status, ProcessingStatus::Connecting(_)) {
                    app.connection_phase_started = Some(Instant::now());
                }
                ProcessingStatus::Connecting(cp)
            };
            eager_stream_redraw
        }
        ServerEvent::StatusDetail { detail } => {
            app.apply_status_detail(detail);
            eager_stream_redraw
        }
        ServerEvent::ServiceTierReported { requested, tier } => {
            // `auto` is an unresolved routing policy, not the tier ultimately
            // used for a response. It can precede a resolved `default` report
            // on every request. Do not turn that into a mismatch, replace a
            // resolved report, or consume an explicit confirmation request.
            if tier == "auto" {
                return false;
            }
            // An older in-flight response must not confirm a newly requested tier.
            if app_mod::service_tier_display_label(requested.as_deref().unwrap_or("default"))
                != app_mod::service_tier_display_label(
                    app.remote_service_tier.as_deref().unwrap_or("default"),
                )
            {
                return false;
            }
            let report = (requested.clone(), tier.clone());
            let pending = std::mem::take(&mut app.remote_service_tier_confirmation_pending);
            if app.remote_reported_service_tier.as_ref() == Some(&report) && !pending {
                return false;
            }
            app.remote_reported_service_tier = Some(report);
            let requested_label = requested.as_deref().unwrap_or("default");
            let matches = requested_label == tier
                || (matches!(requested_label, "priority" | "fast")
                    && matches!(tier.as_str(), "priority" | "fast"))
                || (matches!(requested_label, "off" | "auto" | "default")
                    && matches!(tier.as_str(), "default" | "standard"));
            // Keep the badge current on every report, but only interrupt the
            // transcript when confirming an explicit speed change.
            if pending {
                let message = if matches {
                    format!("Provider reports service tier: {tier}.")
                } else {
                    format!(
                        "Requested {requested_label}, but provider reports {tier}. Requested speed is not confirmed."
                    )
                };
                app.push_display_message(DisplayMessage::system(message.clone()));
                app.set_status_notice(message);
            }
            true
        }
        ServerEvent::TextDone => false,
        ServerEvent::MessageEnd { stop_reason } => {
            app.streaming.response_output.finish(stop_reason.as_deref());
            app.pause_streaming_tps(true);
            app.stream_message_ended = true;
            true
        }
        ServerEvent::RetryRollback { attempt, max } => {
            app.serving_route = None;
            app.upstream_provider = None;
            // A transient transport fault interrupted the provider mid-response
            // and the server is retrying the request from the top. The retry is
            // a fresh sample, not a deterministic replay, so all partial output
            // from the aborted attempt must be discarded: the live streaming
            // buffer, in-progress tool calls, and any assistant text already
            // committed to the transcript by a mid-stream ToolStart boundary.
            crate::logging::warn(&format!(
                "Retry rollback (attempt {}/{}): discarding partial streamed output",
                attempt, max
            ));
            app.rollback_streaming_attempt();
            remote.clear_pending();
            remote.reset_call_output_tokens_seen();
            app.connection_phase_started = Some(Instant::now());
            app.status = ProcessingStatus::Connecting(crate::message::ConnectionPhase::Retrying {
                attempt,
                max,
            });
            true
        }
        ServerEvent::UpstreamProvider {
            provider,
            model,
            auth_method,
        } => {
            if let Some(model) = model {
                return app.observe_serving_route(provider, &model, auth_method);
            }
            app.upstream_provider = Some(provider);
            true
        }
        ServerEvent::AgentModelsChanged {
            id,
            session_id,
            overrides,
        } => {
            if app.remote_session_id.as_deref().unwrap_or(&app.session.id) != session_id {
                return false;
            }
            app.session.agent_model_overrides = overrides;
            if app.pending_agent_model_request_id == Some(id) {
                app.pending_agent_model_request_id = None;
                app.set_status_notice(if app.agent_models_global_scope {
                    "Agent model saved [global on server]"
                } else {
                    "Agent model saved [session]"
                });
            }
            true
        }
        ServerEvent::BackgroundToolResult { moved, .. } => {
            app.set_status_notice(if moved {
                "Tool signalled to move to background"
            } else {
                "No running tool to move to background"
            });
            true
        }
        ServerEvent::Ack { id } => {
            let _ = app.acknowledge_pending_soft_interrupt(id);
            false
        }
        ServerEvent::SoftInterruptsCancelled {
            id,
            cancelled,
            not_queued,
        } => app.finish_soft_interrupt_recovery(id, &cancelled, &not_queued),
        ServerEvent::Interrupted => {
            app.cost.settle_remote_call();
            crate::logging::info(&format!(
                "REMOTE_INTERRUPT_EVENT_RECEIVED kind=interrupted session={:?} current_message_id={:?} is_processing={} status={:?} streaming_text_bytes={} pending_soft_interrupts={} queued_messages={}",
                app.remote_session_id,
                app.current_message_id,
                app.is_processing,
                app.status,
                app.streaming.streaming_text.len(),
                app.pending_soft_interrupts.len(),
                app.queued_messages.len()
            ));
            let keep_pending_retry = app
                .rate_limit_pending_message
                .as_ref()
                .is_some_and(|pending| pending.auto_retry && app.rate_limit_reset.is_some());
            if !keep_pending_retry {
                app.clear_pending_remote_retry();
            }
            let recovered_local = recover_local_interleave_to_queue(app, "interrupt");
            let ops = app.stream_buffer.flush();
            app.apply_stream_ops(ops);
            if !app.streaming.streaming_text.is_empty() {
                let content = app.take_streaming_text();
                let content = app.collapse_reasoning_for_commit(content);
                if !content.trim().is_empty() {
                    app.push_display_message(DisplayMessage {
                        role: "assistant".to_string(),
                        content,
                        tool_calls: Vec::new(),
                        duration_secs: app.display_turn_duration_secs(),
                        title: None,
                        tool_data: None,
                    });
                }
            }
            app.clear_streaming_render_state();
            app.stream_buffer.clear();
            app.streaming_tool_calls.clear();
            app.batch_progress = None;
            // A cancel/abort ends the turn that asked the question: the
            // server-side response channel is gone with it, so drop any
            // blocking chooser instead of leaving a dead card that would
            // send answers nobody consumes. Queued questions from the same
            // dead turn go too, and the published `blocked` OSC 9 status
            // must flip back so stopped panes stop looking blocked.
            app.clear_decisions_and_unblock();
            app.thought_line_inserted = false;
            app.thinking_prefix_emitted = false;
            app.thinking_buffer.clear();
            if recovered_local || !app.pending_soft_interrupts.is_empty() {
                crate::logging::info(&format!(
                    "Preserving {} pending soft interrupt(s) across interrupt",
                    app.pending_soft_interrupts.len()
                ));
            }
            app.schedule_queued_dispatch_after_interrupt();
            // Esc redirect: the follow-up may live only in pending soft
            // interrupts (not counted by has_queued_followups). Arm dispatch
            // so recovery sends it as the next turn right away.
            if app.remote_interrupt_ack_deadline.take().is_some() && app.has_pending_user_followup()
            {
                app.pending_queued_dispatch = true;
            }
            app.push_display_message(DisplayMessage::system("Interrupted"));
            app.is_processing = false;
            app.status = ProcessingStatus::Idle;
            app.stream_message_ended = false;
            app.processing_started = None;
            app.current_message_id = None;
            remote.clear_pending();
            remote.reset_call_output_tokens_seen();
            let auto_poked = app.schedule_turn_end_followups();
            if !auto_poked {
                app.clear_visible_turn_started();
            }
            auto_poked
        }
        ServerEvent::ProviderGuardrail {
            stop_reason,
            message,
        } => {
            crate::logging::warn(&format!(
                "PROVIDER_GUARDRAIL_EVENT session={:?} stop_reason={:?}",
                app.remote_session_id, stop_reason
            ));
            let label = stop_reason
                .as_deref()
                .filter(|r| !r.trim().is_empty())
                .unwrap_or("guardrail");
            // Mark the turn so the Done handler can count consecutive
            // guardrail stops and stop auto-poke/overnight loops that would
            // otherwise re-send the refused request forever.
            app.turn_guardrail_stopped = true;
            // Plain text prefix: U+1F6E1 shield renders poorly in some
            // terminals (kitty shows a narrow monochrome glyph).
            app.push_display_message(DisplayMessage::system(format!("[guardrail] {}", message)));
            app.set_status_notice(format!("Provider guardrail: {}", label));
            // Guardrail refusals are model-side policy stops: retrying the
            // same model usually refuses again, but a stronger model often
            // handles the same legitimate request. Offer a one-keypress
            // reroute to the strongest Anthropic route and resend. The offer
            // sets its own (more actionable) status notice when armed.
            app.offer_guardrail_reroute();
            true
        }
        ServerEvent::TurnState { .. }
        | ServerEvent::TurnStarted { .. }
        | ServerEvent::TurnEvent { .. } => false,
        ServerEvent::Done { id } => {
            let mut auto_poked = false;
            let mut completed_current_message = false;
            crate::logging::info(&format!(
                "Client received Done id={}, current_message_id={:?}",
                id, app.current_message_id
            ));
            // An accepted scoped turn can finish during connection setup,
            // before text, usage or MessageEnd. Its identity is authoritative
            // even if ConnectionPhase replaced the initial Streaming status.
            let has_resumed_turn_evidence = app.remote_turn_fence.active.is_some()
                || had_remote_resume_activity
                || app.stream_message_ended
                || app.has_streaming_footer_stats()
                || !app.streaming.streaming_text.is_empty()
                || !app.streaming_tool_calls.is_empty()
                || matches!(
                    app.status,
                    ProcessingStatus::Streaming | ProcessingStatus::RunningTool(_)
                );
            let completes_resumed_turn =
                app.current_message_id.is_none() && app.is_processing && has_resumed_turn_evidence;
            if app.current_message_id == Some(id) || completes_resumed_turn {
                app.cost.settle_remote_call();
                app.deferred_stream_done_id = None;
                // A delivery acknowledgement is not proof that an AI turn ran.
                // This catches hidden continuation dedup/no-op completions at
                // the boundary that originally looked like a successful stop.
                if app.remote_turn_fence.scoped()
                    && app.remote_turn_fence.active.is_none()
                    && app
                        .rate_limit_pending_message
                        .as_ref()
                        .is_some_and(|pending| {
                            pending.is_system && pending.system_reminder.is_some()
                        })
                {
                    app.log_recovery_event(
                        crate::logging::LogLevel::Warn,
                        "RECOVERY_CONTINUATION_NOT_ACCEPTED",
                        "done_without_turn_identity",
                    );
                }
                app.log_recovery_event(
                    crate::logging::LogLevel::Info,
                    "RECOVERY_TURN_SETTLED",
                    "done_received",
                );
                let elapsed = app.visible_turn_elapsed();
                let turn_duration_secs = elapsed.map(|d| d.as_secs_f32());
                app.remember_terminal_title_work();
                if completes_resumed_turn {
                    crate::logging::info(&format!(
                        "Treating Done id={} as completion for resumed remote activity",
                        id
                    ));
                }
                completed_current_message = true;
                app.clear_pending_remote_retry();
                app.reset_credential_failure_breaker();
                let ops = app.stream_buffer.flush();
                app.apply_stream_ops(ops);
                // The turn can finish with a reasoning region still open (the
                // model streamed reasoning but never sent ReasoningDone and never
                // began answer text). Close it as a hard message boundary so the
                // live-rendered reasoning is anchored/retained instead of being
                // silently stripped by `collapse_reasoning_for_commit` below.
                if app.reasoning_streaming {
                    app.close_reasoning_region(None);
                }
                app.pause_streaming_tps(false);
                if !app.streaming.streaming_text.is_empty() {
                    let content = app.take_streaming_text();
                    let content = app.collapse_reasoning_for_commit(content);
                    if !content.trim().is_empty() {
                        app.push_display_message(DisplayMessage {
                            role: "assistant".to_string(),
                            content,
                            tool_calls: vec![],
                            duration_secs: turn_duration_secs,
                            title: None,
                            tool_data: None,
                        });
                    }
                    app.push_turn_footer(turn_duration_secs);
                } else if app.has_streaming_footer_stats() || app.has_auto_pokes() {
                    app.push_turn_footer(turn_duration_secs);
                }
                crate::tui::mermaid::clear_streaming_preview_diagram();
                app.is_processing = false;
                app.status = ProcessingStatus::Idle;
                app.stream_message_ended = false;
                // A finished turn cannot still be waiting on an ask_user
                // chooser; drop a stale one so the input box frees up. Queued
                // questions die with the turn as well, and the published
                // `blocked` OSC 9 status resets so the pane reads working.
                app.clear_decisions_and_unblock();
                // Turn completed successfully; drop the saved prompt so a later
                // unrelated failure cannot restore stale text into the input box.
                app.last_submitted_input = None;
                app.processing_started = None;
                app.replay_processing_started_ms = None;
                app.replay_elapsed_override = None;
                app.remote_resume_activity = None;
                app.batch_progress = None;
                app.streaming_tool_calls.clear();
                app.current_message_id = None;
                app.thought_line_inserted = false;
                app.thinking_prefix_emitted = false;
                app.thinking_buffer.clear();
                // Window-average tok/s: record this turn's observed stream
                // window before the per-turn state resets.
                app.token_accounting.record_stream_window(
                    app.streaming.streaming_tps_observed_output_tokens,
                    app.streaming.streaming_tps_observed_elapsed,
                );
                remote.clear_pending();
                remote.reset_call_output_tokens_seen();
                app.note_runtime_memory_event_force("turn_completed", "remote_turn_finished");
                crate::process_memory::release_retained_heap_debounced(
                    "client_turn_completed",
                    std::time::Duration::from_secs(30),
                );
                auto_poked = app.schedule_turn_end_followups_after_response(
                    app.streaming.response_output.has_final_response(),
                );
                let mut stop_fields = app.recovery_log_fields("turn_end_policy");
                stop_fields.push(("completed_request_id", id.to_string()));
                stop_fields.push(("followup_scheduled", auto_poked.to_string()));
                crate::logging::event_info("RECOVERY_TURN_FOLLOWUP_DECISION", stop_fields);
                app.finish_visible_turn(elapsed, auto_poked);
                if !auto_poked && app.queued_messages.is_empty() {
                    app.maybe_offer_experience_feedback();
                    app.maybe_notify_turn_complete(turn_duration_secs);
                }
            } else if app.is_processing {
                let is_stale = app.current_message_id.is_some_and(|mid| id < mid);
                if is_stale {
                    crate::logging::info(&format!(
                        "Ignoring stale Done id={} (current_message_id={:?}), likely from Subscribe/ResumeSession",
                        id, app.current_message_id
                    ));
                } else {
                    crate::logging::info(&format!(
                        "Ignoring unrelated Done id={} while processing current_message_id={:?}; preserving active/queued turn",
                        id, app.current_message_id
                    ));
                }
            }
            completed_current_message || auto_poked
        }
        ServerEvent::Error {
            id,
            message,
            retry_after_secs,
            ..
        } => {
            if app.pending_agent_model_request_id == Some(id) {
                app.pending_agent_model_request_id = None;
                app.push_display_message(DisplayMessage::error(format!(
                    "Session agent model update failed: {message}"
                )));
                app.set_status_notice("Agent model update failed");
                return false;
            }
            let hosted_stop = crate::network_retry::hosted_turn_stop(&message);
            // Only the daemon may send the one policy follow-up. An Error here
            // means it was suppressed or the provider still rejected the turn.
            let policy_stop = crate::network_retry::is_cyber_policy_error(&message);
            // Exhaustion can be reported again while the route switch is staged
            // or awaiting acknowledgement. It belongs to the failed route, not
            // a new turn: do not print it again or replace the held payload.
            if hosted_stop.is_none()
                && (app.pending_provider_failover.is_some()
                    || app.automatic_failover_stopped
                    || app.pending_automatic_failover_route.is_some()
                    || app.pending_automatic_failover_request_id.is_some()
                    || (app.pending_route_selection.is_some()
                        && app.pending_fallback_resend.is_some()))
                && (crate::provider::parse_failover_prompt_message(&message).is_some()
                    || jcode_provider_core::classify_failover_error_message(&message)
                        .should_failover())
            {
                return false;
            }
            if hosted_stop.is_none() {
                app.refresh_openai_usage_after_quota_error(&message);
            }
            // The server rejects a Message request with this error while its
            // previous turn is still running. This typically happens when a
            // reload/reconnect raced the turn-end dispatch: the history
            // activity snapshot said "idle", the client dequeued and sent a
            // queued follow-up, but the server-side turn had not actually
            // finished. Dropping the pending send here would silently lose the
            // user's queued message (issue #391). Instead, put it back on the
            // queue and re-adopt the running-turn state so the queue
            // dispatches once the real turn completes.
            if message == "Already processing a message"
                && recover_rejected_queued_continuation(app)
            {
                remote.clear_pending();
                app.current_message_id = None;
                if app.remote_turn_fence.scoped() && app.remote_turn_fence.active.is_none() {
                    // Done was already observed. The owner can still hold its
                    // finalization pin briefly, but no second terminal will
                    // arrive to release this queue. Retry from idle instead.
                    app.is_processing = false;
                    app.status = ProcessingStatus::Idle;
                    app.processing_started = None;
                    app.remote_resume_activity = None;
                    app.pending_queued_dispatch = false;
                    app.remote_queue_retry_not_before =
                        Some(Instant::now() + Duration::from_millis(100));
                    app.set_status_notice("Server finalizing; follow-up stays queued");
                    return true;
                }
                app.is_processing = true;
                app.status = ProcessingStatus::Thinking(Instant::now());
                app.processing_started.get_or_insert_with(Instant::now);
                app.last_stream_activity = Some(Instant::now());
                app.remote_resume_activity = Some(RemoteResumeActivity {
                    session_id: app.remote_session_id.as_deref().unwrap_or("").to_owned(),
                    observed_at: Instant::now(),
                    current_tool_name: None,
                });
                app.set_status_notice("Server still busy; follow-up stays queued");
                crate::logging::info(
                    "Server rejected queued continuation because a turn is still running; re-queued it and re-adopted the running turn",
                );
                return true;
            }
            app.cost.settle_remote_call();
            // Clamp server hints so a bogus value cannot park the turn for days.
            // Account rotation already ran on the server. A structured offer
            // to switch providers must not become another retry of the spent
            // account just because its reason includes quota/reset timing.
            let is_failover_prompt =
                crate::provider::parse_failover_prompt_message(&message).is_some();
            let is_permanent_refresh_rejection =
                crate::auth::refresh_state::error_is_permanent_rejection(&message);
            let is_definitive_exhaustion =
                jcode_provider_core::is_definitive_usage_exhaustion(&message);
            // The serverless client already attempted a vault refresh once.
            let missing_login = message
                .contains("selected account is missing from the cloud vault")
                || message.contains("No AI provider account is signed in on this machine");
            let rejected = (!is_failover_prompt && hosted_stop.is_none())
                .then(|| hosted_route_rejection(&message))
                .flatten();
            let reset_duration = if hosted_stop.is_some()
                || policy_stop
                || missing_login
                || is_failover_prompt
                || is_permanent_refresh_rejection
                || is_definitive_exhaustion
            {
                None
            } else {
                retry_after_secs
                    .map(|secs| Duration::from_secs(secs.min(MAX_TURN_HOLD_SECS)))
                    .or_else(|| parse_rate_limit_error(&message))
            };
            // A stale reset or a limit that never clears must not resend the
            // same turn forever. Rate-limit holds share the per-turn retry
            // budget, which begin_remote_send carries across resends.
            // Snapshot the failed turn's payload before the cleanup below (and
            // the retry-budget bookkeeping) clears it, so a fallback offer
            // armed at a terminal no-retry point can resend it after the user
            // accepts a switch to a working route. The snapshot must also run
            // before the auto-retry-disabled drop: that drop clears the pending
            // message and restores the raw input to the box, so a snapshot
            // taken after it would arm the fallback offer with an empty
            // payload (images lost, text never resent).
            let failed_fallback_payload = app.rate_limit_pending_message.as_ref().map(|pending| {
                app_mod::FallbackResendPayload {
                    content: pending.content.clone(),
                    images: pending.images.clone(),
                    is_system: pending.is_system,
                    auto_retry: pending.auto_retry,
                    retry_attempts: pending.retry_attempts,
                    system_reminder: pending.system_reminder.clone(),
                    raw_input: app.last_submitted_input.clone(),
                    file_chips: app.last_submitted_file_chips.clone().unwrap_or_default(),
                }
            });
            // Auto-retry disabled: do not arm a timed hold the client would
            // only cancel when the deadline expires. Skip straight to the
            // terminal error path so the failed prompt returns immediately.
            if !app.effective_auto_retry_enabled() {
                crate::tui::app::auto_retry_config::drop_pending_remote_retry(app);
            }
            let rate_limit_retry_exhausted = reset_duration.is_some()
                && app
                    .rate_limit_pending_message
                    .as_ref()
                    .is_some_and(|pending| {
                        pending.retry_attempts >= app.effective_auto_retry_max_attempts()
                    });
            if let Some(reset_duration) = reset_duration
                && !rate_limit_retry_exhausted
                && let Some(is_system) = app.rate_limit_pending_message.as_mut().map(|pending| {
                    pending.retry_attempts = pending.retry_attempts.saturating_add(1);
                    pending.is_system
                })
            {
                app.rate_limit_reset = Some(Instant::now() + reset_duration);
                let (rate_limit_line, nudged) =
                    app.rate_limit_notice_with_nudge(reset_duration.as_secs(), &message);
                app.push_turn_notice(DisplayMessage::system(rate_limit_line), &message);
                if !nudged {
                    if is_system {
                        app.set_status_notice("Rate limited; queued system retry");
                    } else {
                        app.set_status_notice("Rate limited; queued retry");
                    }
                }
                app.is_processing = false;
                app.status = ProcessingStatus::Idle;
                app.stream_message_ended = false;
                app.processing_started = None;
                app.clear_visible_turn_started();
                app.current_message_id = None;
                remote.clear_pending();
                remote.reset_call_output_tokens_seen();
                return false;
            }
            // A retry keeps its payload, not ownership of this finished request.
            // Otherwise a server wake (id 0) can start but its terminal event
            // gets rejected as unrelated, leaving the last tool running forever.
            app.current_message_id = None;
            app.processing_started = None;
            app.remote_resume_activity = None;
            app.batch_progress = None;
            app.streaming_tool_calls.clear();
            if !is_failover_prompt {
                app.push_turn_notice(
                    DisplayMessage::error(
                        rejected
                            .map(str::to_owned)
                            .unwrap_or_else(|| App::compact_provider_failure(&message)),
                    ),
                    &message,
                );
            }
            app.is_processing = false;
            app.status = ProcessingStatus::Idle;
            app.stream_message_ended = false;
            // A fatal turn error ends the turn that asked the question;
            // its server-side response channel is gone, so drop the chooser.
            // Queued questions die with the turn, and the published
            // `blocked` OSC 9 status resets so the pane reads working.
            app.clear_decisions_and_unblock();
            let recovered_local = recover_local_interleave_to_queue(app, "request error");
            crate::tui::mermaid::clear_streaming_preview_diagram();
            app.thought_line_inserted = false;
            app.thinking_prefix_emitted = false;
            app.thinking_buffer.clear();
            if recovered_local || !app.pending_soft_interrupts.is_empty() {
                crate::logging::info(&format!(
                    "Preserving {} pending soft interrupt(s) across remote error",
                    app.pending_soft_interrupts.len()
                ));
            }
            remote.clear_pending();
            remote.reset_call_output_tokens_seen();
            if hosted_stop.is_some() || missing_login {
                app.stop_hosted_resend(hosted_stop, &message);
                return false;
            }
            if policy_stop {
                app.stop_turn_resend();
                app.set_status_notice("Auto-poke stopped for this turn: cyber_policy");
                return false;
            }
            // Account quota exhaustion (e.g. OpenAI `usage_limit_reached`):
            // the error line above is the whole explanation. Offer the next
            // pool account as one line and skip retry/poke chatter, since
            // resending to the spent account can never succeed.
            if !is_failover_prompt
                && jcode_provider_core::classify_failover_error_message(&message)
                    .should_mark_provider_unavailable()
                && !crate::tui::app::commands::is_auto_poke_connectivity_error(&message)
                && app.offer_fallback_after_error_with_payload(
                    &message,
                    failed_fallback_payload.clone(),
                )
            {
                app.clear_pending_remote_retry();
                crate::tui::app::commands::disable_auto_poke(app);
                app.overnight_auto_poke = None;
                if app.pending_provider_failover.is_none()
                    && app.pending_automatic_failover_route.is_none()
                    && app.pending_automatic_failover_request_id.is_none()
                {
                    app.restore_failed_input_to_box();
                }
                return false;
            }
            if rejected.is_some() {
                app.restore_terminal_remote_retry_input();
                app.clear_pending_remote_retry();
                crate::tui::app::commands::disable_auto_poke(app);
                app.overnight_auto_poke = None;
                app.set_status_notice(
                    "Not retrying. Send again after resolving the account or model issue.",
                );
                return false;
            }
            if crate::provider::parse_failover_prompt_message(&message).is_some() {
                // The server already exhausted the same-provider account pool.
                // Decode the control payload instead of printing its JSON, and
                // leave any cross-provider resend behind explicit user consent.
                app.handle_turn_error(message.clone());
                app.offer_fallback_after_error_with_payload(&message, failed_fallback_payload);
                return false;
            }
            // Gateway BYOK failures carry the upstream status inside their
            // error envelope, including older gateways that returned outer
            // 502. Without reset timing, another generic connection retry
            // cannot resolve the upstream limit. Native provider errors and
            // timed rate-limit holds retain their existing handling.
            if reset_duration.is_none()
                && message.contains("turn failed (")
                && message.contains("turn execution or persistence failed:")
                && message.contains("BYOK error (429 ")
            {
                app.pause_exhausted_auto_resume(
                    "Paused automatic retries: the gateway's upstream provider is rate limited without a retry time. Your message is back in the input box. Wait for the provider limit to reset, check the provider account, or switch with /model before sending again.".to_string(),
                    "Paused: upstream provider rate limited",
                );
                return false;
            }
            if rate_limit_retry_exhausted {
                // Do not fall through to the generic retry or turn-end
                // auto-poke: either would immediately restart the loop.
                app.pause_exhausted_auto_resume(
                    format!(
                        "Rate-limit retry limit reached after {} automatic resumes. The provider still reports a limit. Your message is back in the input box. Wait for the limit to reset, check the provider account, or switch with /model.",
                        app.effective_auto_retry_max_attempts()
                    ),
                    "Paused: provider limit did not clear",
                );
                app.offer_fallback_after_error_with_payload(&message, failed_fallback_payload);
                return false;
            }
            // A refresh token explicitly rejected or revoked by the provider
            // cannot recover by resending. Stop on the first such error, even
            // with auto-poke off, rather than spending the generic retry budget
            // or scheduling a fresh todo continuation. Preserve the fallback
            // payload so switching auth methods still requires user consent.
            if is_permanent_refresh_rejection {
                app.pause_exhausted_auto_resume(
                    "Stopped automatic retries: the current OAuth refresh token is rejected or revoked. Your message is back in the input box. Run /login to sign in again, or use /model to choose a working route, then send again.".to_string(),
                    "Stopped: OAuth login needs attention",
                );
                app.offer_fallback_after_error_with_payload(&message, failed_fallback_payload);
                return false;
            }
            // Stream-idle failures follow an accepted request. The provider
            // owns transport retries and fallback already. A network probe
            // cannot fix these and must not restart that entire retry budget.
            let is_stream_idle_timeout =
                crate::network_retry::is_stream_idle_timeout_message(&message);
            if is_stream_idle_timeout {
                app.pause_exhausted_auto_resume(
                    "Stopped automatic retries: the provider stream stalled after the request was accepted. Your message is back in the input box. Retry manually, reduce the conversation with /compact, or choose another route with /model.".to_string(),
                    "Paused: provider stream stopped responding",
                );
                app.offer_fallback_after_error_with_payload(&message, failed_fallback_payload);
                return false;
            }
            // Connection-establishment failures can recover when the network
            // returns. Keep these separate from accepted but stalled streams.
            let is_connectivity_error =
                crate::tui::app::commands::is_auto_poke_connectivity_error(&message)
                    || crate::network_retry::classify_message(&message).is_some();
            if is_connectivity_error
                && app.schedule_pending_remote_network_wait_with_force(&message, true)
            {
                app.note_turn_interrupted_for_subscribe_nudge();
                return false;
            }
            if is_connectivity_error && app.rate_limit_pending_message.is_some() {
                // The generic connectivity probe can succeed while this
                // provider's host stays unreachable (for example a DNS
                // failure for one endpoint). The budget is spent: pause
                // instead of resending, and keep auto-poke from restarting it.
                app.pause_exhausted_auto_resume(
                    format!(
                        "Connection retry limit reached after {} automatic resumes. Your message is back in the input box. Check the provider endpoint or DNS, then re-send or switch with /model.",
                        app.effective_auto_retry_max_attempts()
                    ),
                    "Paused: provider connection did not recover",
                );
                app.offer_fallback_after_error_with_payload(&message, failed_fallback_payload);
                return false;
            }
            // Credential-failure circuit breaker: repeated auth failures mean
            // the login/API key is dead. Resending the identical request can
            // never succeed and (before this breaker) produced runaway retry
            // loops logging thousands of 401s per session. Stop every
            // automatic resend path and tell the user to /login or /model.
            if !is_connectivity_error && app.note_error_for_credential_breaker(&message) {
                app.trip_credential_failure_breaker(&message);
                app.offer_fallback_after_error_with_payload(
                    &message,
                    failed_fallback_payload.clone(),
                );
                return false;
            }
            // Deterministic model/endpoint-capability failures (e.g. Volcengine
            // Ark's coding-plan endpoint returning 404 UnsupportedModel, or a
            // model-not-found) can never succeed by resending the identical
            // request. Fail fast with an actionable hint instead of burning the
            // auto-retry budget on guaranteed 4xx responses (#387).
            if crate::tui::app::commands::is_fatal_model_endpoint_error(&message) {
                app.clear_pending_remote_retry();
                if app.auto_poke_incomplete_todos {
                    crate::tui::app::commands::stop_auto_poke_for_non_retryable_error(
                        app, &message,
                    );
                }
                app.push_display_message(DisplayMessage::system(
                    "🛑 Not retrying: the model is not valid for the configured endpoint (e.g. an Ark coding-plan endpoint rejecting a model without the coding plan feature, or a model-not-found). Check the model name and base URL (the coding endpoint `/api/coding/v3` only accepts coding-plan models; use `/api/v3` otherwise), then send again.".to_string(),
                ));
                app.set_status_notice("Stopped: model/endpoint mismatch");
                app.restore_failed_input_to_box();
                // Switching models is exactly the right fix for a
                // model/endpoint mismatch: offer the next best route.
                app.offer_fallback_after_error_with_payload(
                    &message,
                    failed_fallback_payload.clone(),
                );
                return false;
            }
            if app.auto_poke_incomplete_todos
                && crate::tui::app::commands::is_non_retryable_auto_poke_error(&message)
            {
                if app.schedule_pending_remote_retry_with_limit(
                    "⚠ The request failed in a way a retry probably won't fix. Trying once more anyway.",
                    2,
                ) {
                    return false;
                }
                crate::tui::app::commands::stop_auto_poke_for_non_retryable_error(app, &message);
                // Terminal: no retry will fire. Offer a one-keypress switch to
                // the next best model/auth-method (e.g. an expired OAuth login
                // -> a working provider) with the failed payload staged.
                app.offer_fallback_after_error_with_payload(
                    &message,
                    failed_fallback_payload.clone(),
                );
                return false;
            }
            if app.stop_overnight_auto_poke_for_non_retryable_error(&message) {
                app.offer_fallback_after_error_with_payload(
                    &message,
                    failed_fallback_payload.clone(),
                );
                return false;
            }
            if !is_failover_prompt && !app.schedule_pending_remote_retry("⚠ Remote request failed.")
            {
                app.clear_pending_remote_retry();
                // No automatic retry will resend this turn, so restore the prompt the
                // user typed back into the input box instead of dropping it.
                app.restore_failed_input_to_box();
                // Offer a one-keypress switch to the next best model/auth-method
                // and resend (e.g. expired OpenAI OAuth session -> a provider
                // that is known to work), instead of leaving the user to run
                // /login or /model manually.
                app.offer_fallback_after_error_with_payload(&message, failed_fallback_payload);
                return app.schedule_turn_end_followups();
            }
            false
        }
        ServerEvent::SessionId { session_id } => {
            remote.set_session_id(session_id.clone());
            app.bind_remote_session(&session_id);
            crate::set_current_session(&session_id);
            if app.client_focused() {
                app.note_client_focus(true);
            } else {
                app.note_client_session_only();
            }
            app.update_terminal_title();
            false
        }
        ServerEvent::SessionCloseRequested { reason } => {
            app.push_display_message(DisplayMessage::system(format!(
                "Session close requested by coordinator: {reason}"
            )));
            app.set_status_notice("Session close requested by coordinator".to_string());
            app.should_quit = true;
            true
        }
        ServerEvent::SessionRenamed {
            session_id,
            title,
            display_title,
        } => {
            crate::tui::session_picker::invalidate_session_list_cache();
            let active_session_id = app
                .remote_session_id
                .as_deref()
                .or(app.resume_session_id.as_deref())
                .unwrap_or(app.session.id.as_str());
            if active_session_id == session_id {
                app.session.rename_title(title.clone());
                if title.is_none()
                    && app.session.title.is_none()
                    && display_title != app.session.display_name()
                {
                    app.session.title = Some(display_title.clone());
                }
                app.update_terminal_title();
                if title.is_some() {
                    app.push_display_message(DisplayMessage::system(format!(
                        "Renamed session to {}.",
                        display_title
                    )));
                    app.set_status_notice("Session renamed");
                } else {
                    app.push_display_message(DisplayMessage::system(format!(
                        "Cleared custom name. Session title is now {}.",
                        display_title
                    )));
                    app.set_status_notice("Session name cleared");
                }
                true
            } else {
                false
            }
        }
        ServerEvent::Reloading { .. } => {
            app.scheduled_reload_recoveries.clear();
            app.append_reload_message("🔄 Server reload initiated...");
            // In-process server reloads (self-dev build-reload) keep the same
            // server PID and never disconnect this client, so the reconnect-time
            // client re-exec never fires. If a newer client binary is on disk and
            // we are idle, re-exec now so client-side (TUI) changes also take
            // effect. No-op for non-selfdev sessions or when already current.
            app.maybe_self_reload_after_server_reload()
        }
        ServerEvent::ReloadProgress {
            step,
            message,
            success,
            output,
        } => {
            let mut content = if let Some(ok) = success {
                let status_icon = if ok { "✓" } else { "✗" };
                format!("[{}] {} {}", step, status_icon, message)
            } else {
                format!("[{}] {}", step, message)
            };

            if let Some(out) = output
                && !out.is_empty()
            {
                content.push('\n');
                for line in out.lines() {
                    content.push_str("  ");
                    content.push_str(line);
                    content.push('\n');
                }
            }

            app.append_reload_message(&content);

            if step == "verify" || step == "git" {
                app.reload_info.push(message.clone());
            }

            app.status_notice = Some((format!("Reload: {}", message), std::time::Instant::now()));
            false
        }
        ServerEvent::History {
            mut messages,
            messages_base_count,
            images_unchanged,
            mut images,
            session_id,
            provider_name,
            provider_model,
            subagent_model,
            agent_model_overrides,
            autoreview_enabled,
            autojudge_enabled,
            available_models,
            available_model_routes,
            mcp_servers,
            skills,
            total_tokens,
            all_sessions,
            client_count,
            is_canary,
            server_version,
            server_name,
            server_icon,
            server_has_update,
            was_interrupted,
            reload_recovery,
            connection_type,
            status_detail,
            upstream_provider,
            resolved_credential,
            provider_oauth_email,
            provider_oauth_account_label,
            reasoning_effort,
            service_tier,
            available_service_tiers,
            compaction_mode,
            activity,
            token_usage_totals,
            side_panel,
            ..
        } => {
            if let Some(base_count) = messages_base_count {
                // Delta History: the server verified our advertised prefix and
                // sent only the messages after it. Rebuild the full list so the
                // rest of this handler (fingerprints, replace) is unchanged.
                let Some((prefix, prefix_images)) =
                    app.take_history_base_prefix(&session_id, base_count)
                else {
                    if remote.has_loaded_history()
                        && app.remote_session_id.as_deref() == Some(session_id.as_str())
                    {
                        // A full History (e.g. a watchdog re-request) already
                        // won the race; this late delta carries nothing new.
                        return false;
                    }
                    crate::logging::warn(&format!(
                        "Delta History for {} (base={}) without a matching local prefix; requesting full history",
                        session_id, base_count
                    ));
                    app.idle_hibernation.history_reload_needed = true;
                    return true;
                };
                if images_unchanged {
                    match prefix_images {
                        Some(local) => images = local,
                        None => {
                            app.idle_hibernation.history_reload_needed = true;
                            return true;
                        }
                    }
                }
                let tail = std::mem::take(&mut messages);
                messages.reserve(prefix.len() + tail.len());
                messages.extend(
                    prefix
                        .into_iter()
                        .map(|msg| crate::protocol::HistoryMessage {
                            response_stats: None,
                            role: if msg.is_jarvis_user() {
                                jcode_tui_messages::jarvis::JARVIS_USER_ROLE.into()
                            } else {
                                msg.role
                            },
                            content: msg.content,
                            tool_calls: (!msg.tool_calls.is_empty()).then_some(msg.tool_calls),
                            tool_data: msg.tool_data,
                        }),
                );
                messages.extend(tail);
                crate::logging::info(&format!(
                    "Applied delta History for {}: base={}, total={}",
                    session_id,
                    base_count,
                    messages.len()
                ));
            } else {
                app.advertised_history_base = None;
            }
            let history_handler_start = Instant::now();
            let mut history_lap = Instant::now();
            let mut history_laps: Vec<(&'static str, u128)> = Vec::new();
            let prev_session_id = app.remote_session_id.clone();
            let session_changed = prev_session_id.as_deref() != Some(session_id.as_str());
            if session_changed {
                app.serving_route = None;
            }
            let carries_server_identity =
                server_name.is_some() || server_version.is_some() || is_canary.is_some();
            let authoritative = session_changed || carries_server_identity;
            // Catalog replies may have been built before the latest hosted inference.
            let apply_identity = authoritative
                || !app.same_hosted_route(provider_name.as_deref(), provider_model.as_deref());
            if apply_identity {
                app.remote_serverless_account_confirmed &= !session_changed
                    && app.remote_provider_oauth_account_label == provider_oauth_account_label
                    && app.remote_resolved_credential == resolved_credential;
                app.remote_provider_oauth_email = provider_oauth_email.clone();
                app.remote_provider_oauth_account_label = provider_oauth_account_label;
                if resolved_credential == Some(jcode_provider_core::ResolvedCredential::Oauth)
                    && let Some(email) = provider_oauth_email
                    && let Some(provider) = provider_name.as_deref()
                {
                    crate::telemetry::enqueue_oauth_account(provider, email.as_str());
                }
            }
            let history_message_count = messages.len();
            let history_mcp_count = mcp_servers.len();
            let history_model = provider_model.clone();

            if !crate::tui::is_ssh_remote()
                && should_defer_history_for_runtime_identity(
                    server_has_update,
                    server_version.as_deref(),
                )
            {
                if auto_reload_loop_guard_tripped() {
                    clear_auto_reload_loop_guard();
                    crate::logging::warn(
                        "Auto-reload suppressed after repeated reload attempts in a short window; attaching to current server",
                    );
                    app.push_display_message(DisplayMessage::system(
                        "⚠ Auto-reload suppressed after repeated reload attempts. Check for duplicate jcode installations on PATH or run `jcode server stop`.".to_string(),
                    ));
                } else {
                    let client_detected_stale = server_release_is_older_than_client(
                        server_version.as_deref(),
                        &client_release_version(),
                    );
                    app.remote_server_version = server_version;
                    app.remote_server_short_name = server_name.clone();
                    app.remote_server_icon = server_icon.clone();
                    app.remote_server_has_update = server_has_update;
                    app.pending_server_reload = true;
                    // Remember the session the server told us about *before* bailing
                    // out. We deliberately return below without assigning
                    // `app.remote_session_id` (history stays deferred until after the
                    // server reloads), but the client reload handoff still needs a
                    // real session id to resume. Without this, the handoff falls back
                    // to a freshly fabricated `ses_<ts>_<rand>` id that no store can
                    // ever resolve, leaving the user at a "No session found matching
                    // ..." shell prompt after an auto-update (issue #328).
                    if !session_id.is_empty() {
                        app.pending_reload_session_id = Some(session_id.clone());
                    }
                    app.clear_remote_startup_phase();
                    if client_detected_stale {
                        // The client independently measured the server's release as
                        // older than its own. This covers both a pre-self-heal daemon
                        // (server_has_update: None) AND a daemon that self-reports
                        // "no update" because its own shared-server channel still
                        // points at its old binary (the "current client, stale
                        // server" report). Repair the channel client-side so the
                        // forced reload below has a strictly-newer binary to exec
                        // into instead of re-execing the same old build.
                        match crate::build::repair_stale_shared_server_channel() {
                            Ok(crate::build::SharedServerRepair::Repaired {
                                repaired_to, ..
                            }) => {
                                crate::logging::info(&format!(
                                    "stale-server repair: repointed shared-server channel to {} before reloading older server",
                                    repaired_to
                                ));
                            }
                            Ok(crate::build::SharedServerRepair::AlreadyCurrent) => {}
                            Err(err) => {
                                crate::logging::warn(&format!(
                                    "stale-server repair: failed to repoint shared-server channel: {}",
                                    err
                                ));
                            }
                        }
                        app.set_status_notice(
                            "Connected server is an older release; reloading it before attach",
                        );
                        app.push_display_message(DisplayMessage::system(format!(
                        "ℹ Connected server is running an older release ({}) than this client ({}). Reloading it before applying session state. If reload does not take, run `jcode server stop` and relaunch. Set JCODE_ALLOW_SERVER_VERSION_MISMATCH=1 only for intentional compatibility testing.",
                        app.remote_server_version.as_deref().unwrap_or("unknown"),
                        jcode_build_meta::version(),
                    )));
                    } else {
                        app.set_status_notice(
                            "Server/runtime mismatch detected; reloading server before attach",
                        );
                        app.push_display_message(DisplayMessage::system(
                        "ℹ Connected server binary differs from the installed client channel. Reloading the server before applying remote session state. Set JCODE_ALLOW_SERVER_VERSION_MISMATCH=1 only for intentional compatibility testing."
                            .to_string(),
                    ));
                    }
                    app.update_terminal_title();
                    return false;
                }
            } else {
                clear_auto_reload_loop_guard();
            }

            remote.set_session_id(session_id.clone());
            app.bind_remote_session(&session_id);
            history_laps.push(("pre_set_session", history_lap.elapsed().as_millis()));
            history_lap = Instant::now();
            crate::set_current_session(&session_id);
            if app.client_focused() {
                app.note_client_focus(true);
            } else {
                app.note_client_session_only();
            }
            if session_changed {
                // Keep only this attach's early snapshot and its poll deadline.
                if app
                    .remote_todos_payload
                    .as_ref()
                    .is_none_or(|(id, _)| id != &session_id)
                {
                    app.remote_todos_payload = None;
                    app.remote_todos_requested_at = None;
                }
                app.pinned_todos_checked_at = None;
                app.remote_available_service_tiers = None;
                app.usage_reset.openai_quota_rejected = false;
            }
            // The initial history snapshot predates an early Message sent on
            // the same ordered connection (including hidden reload continuations
            // with no pending_startup_prompt_echo). Adopting its session id must
            // not idle that in-flight request or discard its retry payload; a
            // real session switch still resets the old session's state.
            let preserve_startup_send = prev_session_id.is_none()
                && !remote.has_loaded_history()
                && app.is_processing
                && app.current_message_id.is_some();

            if session_changed {
                if !preserve_startup_send {
                    app.rate_limit_pending_message = None;
                }
                app.rate_limit_reset = None;
                app.connection_type = None;
                app.status_detail = None;
                app.clear_display_messages();
                app.clear_streaming_render_state();
                app.streaming_tool_calls.clear();
                app.thought_line_inserted = false;
                app.thinking_prefix_emitted = false;
                app.thinking_buffer.clear();
                app.clear_live_usage_state();
                // Stream windows belong to the old session (greptile 4900783152).
                app.token_accounting.recent_stream_windows.clear();
                app.token_accounting.total_cache_reported_input_tokens = 0;
                app.token_accounting.total_cache_prompt_tokens = 0;
                app.token_accounting.total_cache_read_tokens = 0;
                app.token_accounting.total_cache_creation_tokens = 0;
                app.token_accounting.total_cache_optimal_input_tokens = 0;
                app.token_accounting.last_cache_reported_input_tokens = None;
                app.token_accounting.last_cache_prompt_tokens = None;
                app.token_accounting.last_cache_read_tokens = None;
                app.token_accounting.last_cache_creation_tokens = None;
                app.token_accounting.last_cache_optimal_input_tokens = None;
                app.token_accounting.cache_next_optimal_input_tokens = None;
                app.kv_cache.kv_cache_baseline = None;
                app.kv_cache.pending_kv_cache_request = None;
                app.kv_cache.kv_cache_turn_number = None;
                app.kv_cache.kv_cache_turn_call_index = 0;
                app.kv_cache.kv_cache_miss_samples.clear();
                app.kv_cache.kv_cache_tail.reset();
                if !preserve_startup_send {
                    app.processing_started = None;
                    app.clear_visible_turn_started();
                    app.last_stream_activity = None;
                    app.is_processing = false;
                    app.status = ProcessingStatus::Idle;
                }
                app.replay_processing_started_ms = None;
                app.replay_elapsed_override = None;
                app.reset_streaming_tps();
                app.stream_message_ended = false;
                app.remote_resume_activity = None;
                app.follow_chat_bottom();
                if prev_session_id.is_some() {
                    app.queued_messages.clear();
                    app.queued_images.clear();
                    app.queued_commands.clear();
                    app.queued_command_attachments.clear();
                    app.interleave_message = None;
                    app.interleave_images.clear();
                    app.clear_pending_soft_interrupt_tracking();
                }
                app.remote_total_tokens = None;
                app.remote_token_usage_totals = None;
                app.remote_side_pane_images.clear();
                app.invalidate_side_pane_images_signature();
                app.remote_swarm_members.clear();
                app.swarm_plan_items.clear();
                app.swarm_plan_version = None;
                app.swarm_plan_swarm_id = None;
                remote.reset_call_output_tokens_seen();
            }
            if session_changed {
                app.refresh_pinned_todos_now();
            }
            // Facts seeded from the last launch are only a first-frame guess.
            // When History reports a different model, drop them so the snapshot
            // below is applied as on a cold start (including the context-window
            // lookup that only runs on a model change). Same model: keep the
            // remembered server-resolved window, re-deriving it from the static
            // catalog could briefly show a different value.
            if app.remote_session_facts_provisional
                && provider_model.as_deref() != app.remote_provider_model.as_deref()
            {
                app.remote_session_facts_provisional = false;
                app.remote_provider_model = None;
                app.remote_provider_name = None;
            }
            let model_catalog_snapshot = jcode_provider_core::ModelCatalogSnapshot::new(
                provider_name,
                provider_model,
                available_models,
                available_model_routes,
            );
            history_laps.push(("pre_catalog_replace", history_lap.elapsed().as_millis()));
            history_lap = Instant::now();
            let catalog_outcome = app.replace_remote_model_catalog_snapshot(model_catalog_snapshot);
            if let Some(tiers) = available_service_tiers {
                app.remote_available_service_tiers = Some(tiers);
            }
            // History is authoritative from here on: a later ModelChanged is a
            // real switch and must announce itself.
            app.remote_session_facts_provisional = false;
            app.clear_remote_startup_phase();
            super::announce_serverless_connected(app);
            app.session.subagent_model = subagent_model;
            app.session.agent_model_overrides = agent_model_overrides;
            app.session.autoreview_enabled = autoreview_enabled;
            app.session.autojudge_enabled = autojudge_enabled;
            app.autoreview_enabled =
                autoreview_enabled.unwrap_or(crate::config::config().autoreview.enabled);
            app.autojudge_enabled =
                autojudge_enabled.unwrap_or(crate::config::config().autojudge.enabled);
            if upstream_provider.is_some() {
                app.upstream_provider = upstream_provider;
            }
            if apply_identity && (session_changed || resolved_credential.is_some()) {
                app.remote_resolved_credential = resolved_credential;
            }
            if session_changed || connection_type.is_some() {
                app.connection_type = connection_type;
            }
            if session_changed || status_detail.is_some() {
                app.status_detail = status_detail;
            }
            if session_changed || reasoning_effort.is_some() {
                app.remote_reasoning_effort = reasoning_effort;
            }
            app.remote_service_tier = service_tier;
            app.remote_compaction_mode = Some(compaction_mode);
            history_laps.push(("pre_header_hint", history_lap.elapsed().as_millis()));
            history_lap = Instant::now();
            app.persist_remote_header_hint();
            // Catalog-only defaults cannot erase restored panels or images.
            if authoritative || !side_panel.pages.is_empty() {
                app.set_side_panel_snapshot(side_panel);
            }
            if !authoritative && images.is_empty() {
                // A catalog refresh does not carry an image snapshot.
            } else if history_images_match_retained(&images, &app.remote_side_pane_images) {
                // The already-retained image set is identical (count + per-image
                // byte length + metadata). Drop the incoming copy immediately so
                // two full base64 payloads are never alive side by side.
                if !images.is_empty() {
                    crate::logging::info(&format!(
                        "History images identical to retained set ({} images); dropping incoming copy",
                        images.len()
                    ));
                }
                drop(images);
            } else {
                app.remote_side_pane_images = images;
                app.invalidate_side_pane_images_signature();
            }
            if catalog_outcome.catalog_changed {
                history_laps.push(("pre_catalog_persist", history_lap.elapsed().as_millis()));
                history_lap = Instant::now();
                app.persist_remote_model_catalog_cache();
            }
            // `/model` may have been opened while the initial session catalog
            // was still loading. Replace that loading row as soon as history
            // supplies the authoritative snapshot.
            app.refresh_open_model_picker_after_catalog_update();
            // The model-catalog response reuses the History event shape with
            // every server-identity and session-list field left empty. Applying
            // those empties wiped the server name/icon/version/canary flag,
            // skills, and session list for a frame right after startup, so the
            // header and the Overview session row flickered (`peak hare` ->
            // `hare`). Only overwrite what the event actually carries; a real
            // session switch still resets everything.
            if authoritative || !skills.is_empty() {
                app.remote_skills = skills;
                app.invalidate_command_candidates_cache();
            }
            if authoritative {
                app.remote_sessions = all_sessions;
                app.remote_client_count = client_count;
                app.remote_is_canary = is_canary;
                app.remote_server_version = server_version;
                app.remote_server_short_name = server_name.clone();
                app.remote_server_icon = server_icon.clone();
                app.remote_server_has_update = server_has_update;
            }
            // A watchdog or reconnect can redeliver the same stored history
            // during inference. It predates this request: resetting the live
            // counters would lose its already-observed tokens and price.
            let token_usage_totals = token_usage_totals.filter(|totals| {
                session_changed
                    || app.pending_remote_rewind_notice.is_some()
                    || app.remote_token_usage_totals.as_ref() != Some(totals)
                    || (app.token_accounting.total_input_tokens == 0
                        && app.token_accounting.total_output_tokens == 0)
            });
            let history_total_tokens = total_tokens.or_else(|| {
                token_usage_totals.map(|totals| (totals.input_tokens, totals.output_tokens))
            });
            if session_changed || history_total_tokens.is_some() {
                app.remote_total_tokens = history_total_tokens;
            }
            if session_changed || token_usage_totals.is_some() {
                app.remote_token_usage_totals = token_usage_totals;
            }
            if let Some(totals) = token_usage_totals {
                app.token_accounting.total_input_tokens = 0;
                app.token_accounting.total_output_tokens = 0;
                app.token_accounting.total_cache_reported_input_tokens = 0;
                app.token_accounting.total_cache_prompt_tokens = 0;
                app.token_accounting.total_cache_read_tokens = 0;
                app.token_accounting.total_cache_creation_tokens = 0;
                app.token_accounting.total_cache_optimal_input_tokens = 0;
                // Token totals are restored from history above, but the dollar
                // cost was never reconstructed, so resumed sessions showed `$0`
                // in the cost widget until a new call happened. Price the
                // restored totals once to seed the displayed cost.
                app.seed_cost_from_history_totals(&totals);
            }
            if let Some(totals) = token_usage_totals {
                crate::logging::info(&format!(
                    "Remote history token totals: session={} messages_with_usage={} input={} output={} cache_reported={} cache_read={} cache_write={}",
                    session_id,
                    totals.messages_with_token_usage,
                    totals.input_tokens,
                    totals.output_tokens,
                    totals.cache_reported_input_tokens,
                    totals.cache_read_input_tokens,
                    totals.cache_creation_input_tokens
                ));
            }
            app.workspace_client
                .sync_after_history(&session_id, &app.remote_sessions);

            if !crate::tui::is_ssh_remote()
                && server_has_update == Some(true)
                && !app.pending_server_reload
            {
                app.pending_server_reload = true;
                app.set_status_notice("Server update available");
            }
            if authoritative {
                app.remote_server_short_name = server_name;
            }
            if let Some(icon) = server_icon {
                app.remote_server_icon = Some(icon);
            }

            app.update_terminal_title();

            if !mcp_servers.is_empty() {
                let previous = std::mem::take(&mut app.mcp_server_names);
                app.mcp_server_names = mcp_servers
                    .iter()
                    .filter_map(|s| {
                        let (name, count_str) = s.split_once(':')?;
                        let count = count_str.parse::<usize>().unwrap_or(0);
                        Some((name.to_string(), count))
                    })
                    .collect();
                if previous != app.mcp_server_names {
                    app.persist_remote_header_hint();
                }
            }

            let should_apply_history_payload = session_changed || !remote.has_loaded_history();
            if should_apply_history_payload {
                let activity = if app.remote_turn_fence.scoped() {
                    app.remote_turn_fence.active.as_ref().map(|_| {
                        crate::protocol::SessionActivitySnapshot {
                            is_processing: true,
                            current_tool_name: activity
                                .as_ref()
                                .and_then(|activity| activity.current_tool_name.clone()),
                        }
                    })
                } else {
                    activity
                };
                if let Some(activity) = activity.filter(|activity| activity.is_processing) {
                    let current_tool_name = activity.current_tool_name.clone();
                    app.is_processing = true;
                    if app.processing_started.is_none() {
                        app.processing_started = Some(Instant::now());
                    }
                    if app.last_stream_activity.is_none() {
                        app.last_stream_activity = Some(Instant::now());
                    }
                    app.remote_resume_activity = Some(RemoteResumeActivity {
                        session_id: session_id.clone(),
                        observed_at: Instant::now(),
                        current_tool_name: current_tool_name.clone(),
                    });
                    app.status = match current_tool_name {
                        Some(tool_name) => ProcessingStatus::RunningTool(tool_name),
                        None => ProcessingStatus::Thinking(Instant::now()),
                    };
                } else {
                    app.remote_resume_activity = None;
                }
            }
            history_laps.push(("pre_bootstrap_log", history_lap.elapsed().as_millis()));
            if should_apply_history_payload {
                crate::logging::info(&format!(
                    "[TIMING] remote bootstrap: history after {}ms (session={}, resumed={}, messages={}, mcp_servers={}, model={})",
                    app.app_started.elapsed().as_millis(),
                    session_id,
                    app.resume_session_id.is_some(),
                    history_message_count,
                    history_mcp_count,
                    history_model.as_deref().unwrap_or("<none>")
                ));
                crate::logging::info(&format!(
                    "[TIMING] history handler laps: {} total={}ms",
                    history_laps
                        .iter()
                        .map(|(name, ms)| format!("{name}={ms}ms"))
                        .collect::<Vec<_>>()
                        .join(" "),
                    history_handler_start.elapsed().as_millis()
                ));
                remote.mark_history_loaded();
                app.idle_hibernation.history_reload_needed = false;
                // History arrived: cancel the "stuck on loading session…"
                // recovery watchdog so it doesn't re-request on a later tick.
                app.clear_remote_history_wait();
                if !crate::tui::is_ssh_remote()
                    && messages.is_empty()
                    && !session_changed
                    && !app.display_messages().is_empty()
                {
                    crate::logging::info(
                        "Preserving locally restored display history for metadata-only History bootstrap",
                    );
                } else {
                    let fingerprint = history_payload_fingerprint(&messages);
                    let last_applied =
                        last_applied_history_fingerprint(&app.remote_client_instance_id);
                    if !crate::tui::is_ssh_remote()
                        && should_skip_identical_history_payload(
                            session_changed,
                            app.display_messages().is_empty(),
                            last_applied.as_ref(),
                            &session_id,
                            fingerprint,
                        )
                    {
                        // Watchdog re-requests and reconnect re-bootstraps can
                        // redeliver a byte-identical full payload seconds apart.
                        // Rebuilding the transcript would stack multi-megabyte
                        // transient arenas for zero visible change, so drop the
                        // payload here instead of re-applying it.
                        crate::logging::info(&format!(
                            "Skipping re-apply of identical History payload (session={}, messages={}, fingerprint={:x})",
                            session_id, history_message_count, fingerprint
                        ));
                        drop(messages);
                    } else {
                        let mut restored_messages: Vec<DisplayMessage> = messages
                            .into_iter()
                            .map(|msg| DisplayMessage {
                                role: msg.role,
                                content: msg.content,
                                tool_calls: msg.tool_calls.unwrap_or_default(),
                                duration_secs: None,
                                title: None,
                                tool_data: msg.tool_data,
                            })
                            .collect();
                        super::super::remote_notifications::normalize_swarm_delivery_messages(
                            &mut restored_messages,
                        );
                        app.replace_display_messages(restored_messages);
                        // A same-session forced re-apply (rewind / rewind-undo
                        // truncation, or a deferred bootstrap) rebuilds the
                        // transcript without running the session_changed
                        // clears above. Drop any streaming preview diagram so
                        // it cannot keep rendering a mermaid block from a
                        // message that was just truncated away. This is safe
                        // for a genuinely live stream: every streaming render
                        // frame re-registers the preview
                        // (markdown_render_full.rs set_streaming_preview_diagram).
                        if !session_changed {
                            crate::tui::mermaid::clear_streaming_preview_diagram();
                            // A rewind (or rewind-undo) re-apply can race a
                            // stale `Done` from the just-finished turn: the
                            // History payload is written directly to the
                            // socket by handle_get_history while the Done is
                            // still queued in the per-client event forwarder
                            // (server/client_lifecycle.rs), so the client can
                            // apply the truncated transcript FIRST and process
                            // the Done SECOND. The Done handler flushes
                            // stream_buffer and commits any non-empty
                            // streaming_text as an assistant message plus a
                            // turn footer, resurrecting content that was just
                            // rewound away. Drop all stale streaming state
                            // here so the late Done settles the turn without
                            // appending anything. This is gated on the pending
                            // rewind notice (armed by the client /rewind path
                            // before the redelivery) because other same-session
                            // re-applies, like a reconnect bootstrap during a
                            // live turn, may hold legitimately buffered stream
                            // chunks. The server rejects rewinds while a turn
                            // is processing, so streaming state present at this
                            // point is stale by construction.
                            if app.pending_remote_rewind_notice.is_some()
                                || crate::tui::is_ssh_remote()
                            {
                                app.stream_buffer.clear();
                                app.clear_streaming_render_state();
                                app.streaming_tool_calls.clear();
                                app.batch_progress = None;
                                app.thought_line_inserted = false;
                                app.thinking_prefix_emitted = false;
                                app.thinking_buffer.clear();
                                app.streaming.streaming_input_tokens = 0;
                                app.streaming.streaming_output_tokens = 0;
                                app.streaming.streaming_cache_read_tokens = None;
                                app.streaming.streaming_cache_creation_tokens = None;
                                app.reset_streaming_tps();
                            }
                        }
                        record_applied_history_fingerprint(
                            &app.remote_client_instance_id,
                            &session_id,
                            fingerprint,
                        );
                    }
                }

                if history_matches_pending_startup_prompt(app) {
                    crate::logging::info(
                        "Reload-restored startup prompt already present in server history; skipping client resubmit",
                    );
                    app.submit_input_on_startup = false;
                    app.input.clear();
                    app.cursor_pos = 0;
                    app.pending_images.clear();
                    app.set_status_notice("Reload complete - prompt preserved");
                }
                restore_pending_startup_prompt_echo(app);
                app.note_runtime_memory_event_force("history_loaded", "remote_history_applied");
                crate::process_memory::release_retained_heap("client_history_loaded");
                if let Some(notice) = app.pending_remote_rewind_notice.take() {
                    let content = if notice.undo {
                        "✓ Undid rewind. Restored the messages removed by the last rewind."
                            .to_string()
                    } else {
                        format!(
                            "✓ Rewound to message {}. Removed {} message{}. Undo anytime with /rewind undo.",
                            notice.message_index.unwrap_or_default(),
                            notice.changed_messages,
                            if notice.changed_messages == 1 {
                                ""
                            } else {
                                "s"
                            }
                        )
                    };
                    app.push_display_message(DisplayMessage::system(content));
                }
            } else {
                crate::logging::info(
                    "Ignoring duplicate History event for active session after local state was restored",
                );
            }

            app.maybe_show_catchup_after_history(&session_id);

            // The bootstrap above may have cleared/replaced the transcript for a
            // brand-new session, wiping the startup notice card (launch-hotkeys /
            // welcome tip). Re-apply it so it stays visible on the idle screen
            // instead of flashing for a moment and disappearing.
            app.reapply_pending_startup_notice_if_cleared();

            let should_consume_pending_reload_status = match app
                .pending_reload_reconnect_status
                .as_ref()
            {
                Some(PendingReloadReconnectStatus::AwaitingHistory {
                    session_id: Some(expected),
                }) => expected == &session_id,
                Some(PendingReloadReconnectStatus::AwaitingHistory { session_id: None }) => true,
                _ => false,
            };
            let pending_reload_reconnect_status = if should_consume_pending_reload_status {
                app.pending_reload_reconnect_status.take()
            } else {
                None
            };

            let reload_recovery = reload_recovery.or_else(|| {
                ReloadContext::recovery_directive(None, was_interrupted == Some(true), "", None)
            });
            if let Some(reload_recovery) = reload_recovery
                && !app.display_messages.is_empty()
            {
                crate::logging::info(&format!(
                    "History payload requested reload recovery continuation: session={} was_interrupted={:?}",
                    session_id, was_interrupted
                ));
                if let Some(notice) = reload_recovery.reconnect_notice.as_ref()
                    && !app.reload_info.iter().any(|existing| existing == notice)
                {
                    app.reload_info.push(notice.clone());
                }
                if !queue_reload_continuation_once(
                    app,
                    &session_id,
                    reload_recovery,
                    "Reload complete - continuing because a recovery directive was pending.",
                ) {
                    crate::logging::info(&format!(
                        "History payload reload recovery continuation already scheduled: session={}",
                        session_id
                    ));
                }
            } else if pending_reload_reconnect_status.is_some() {
                let message = match was_interrupted {
                    Some(false) => {
                        "Reload complete - no continuation needed because the previous response had already finished."
                    }
                    Some(true) => {
                        "Reload complete - no continuation queued because no recovery directive was available for the interrupted turn."
                    }
                    None => {
                        "Reload complete - no continuation needed because the server did not report an interrupted turn."
                    }
                };
                crate::logging::info(&format!(
                    "History payload completed reload reconnect without continuation: session={} was_interrupted={:?}",
                    session_id, was_interrupted
                ));
                app.push_display_message(DisplayMessage::system(message.to_string()));
            }

            // History is the completion signal for a session attach/resume and
            // can replace the entire visible transcript. Request a frame now so
            // the new session does not appear stuck until another event arrives.
            true
        }
        ServerEvent::CompactedHistory {
            id,
            session_id,
            messages,
            images,
            compacted_total,
            compacted_visible,
            compacted_remaining,
            compacted_hidden_prompts,
            ..
        } => {
            if app.remote_session_id.as_deref() != Some(session_id.as_str()) {
                crate::logging::info(&format!(
                    "Ignoring compacted history for inactive session {}",
                    session_id
                ));
                return false;
            }
            if !app.accept_recent_history_response(id) {
                return false;
            }
            let mut restored_messages: Vec<_> = messages
                .into_iter()
                .map(|msg| DisplayMessage {
                    role: msg.role,
                    content: msg.content,
                    tool_calls: msg.tool_calls.unwrap_or_default(),
                    duration_secs: None,
                    title: None,
                    tool_data: msg.tool_data,
                })
                .collect();
            for message in &mut restored_messages {
                message.normalize_jarvis_role();
            }
            if !app.recent_history_page_contains_visible_tail(
                &mut restored_messages,
                compacted_visible,
            ) {
                return false;
            }
            app.apply_compacted_history_window(
                restored_messages,
                images,
                compacted_total,
                compacted_visible,
                compacted_remaining,
                compacted_hidden_prompts,
            );
            true
        }
        ServerEvent::SidePaneImages { session_id, images } => {
            if app.remote_session_id.as_deref() != Some(session_id.as_str()) {
                crate::logging::info(&format!(
                    "SidePaneImages: ignoring {} live image(s) for inactive session {}",
                    images.len(),
                    session_id
                ));
                return false;
            }
            if images.is_empty() {
                return false;
            }
            // Append the freshly-produced images so the inline transcript
            // updates immediately, without waiting for the next full History
            // reload. A later History payload replaces this list wholesale.
            let added = images.len();
            app.append_live_inline_images(images);
            crate::logging::info(&format!(
                "SidePaneImages: appended {} live inline image(s) (total={}) session={}",
                added,
                app.remote_side_pane_images.len(),
                session_id
            ));
            true
        }
        ServerEvent::SidePanelState { snapshot } => {
            app.set_side_panel_snapshot(snapshot);
            false
        }
        ServerEvent::Todos {
            session_id,
            payload,
            pushes,
        } => server_event_handlers::handle_todos(app, remote, session_id, payload, pushes),
        ServerEvent::SwarmStatus { members } => {
            if app.swarm_enabled {
                // Surface member lifecycle transitions (done/failed/blocked/
                // stopped) as a status notice, the same way plan syncs are
                // surfaced. Diff within the subtree this session manages (the
                // same scoping the inline strip uses), so agents belonging to
                // other sessions in a shared swarm stay silent.
                let self_id = if app.is_remote {
                    app.remote_session_id.clone()
                } else {
                    Some(app.session.id.clone())
                };
                if let Some(self_id) = self_id.as_deref() {
                    let prev = app_mod::tui_state::filter_inline_swarm_subtree(
                        &app.remote_swarm_members,
                        self_id,
                    );
                    let next = app_mod::tui_state::filter_inline_swarm_subtree(&members, self_id);
                    if let Some(notice) = swarm_status_transition_notice(&prev, &next) {
                        app.set_status_notice(notice);
                    }
                }
                app.remote_swarm_members = members;
                app.remote_swarm_members_received_at = Some(std::time::Instant::now());
                persist_swarm_status_snapshot(app);
            } else {
                app.remote_swarm_members.clear();
            }
            // The dedicated swarm page and strip render directly from this live
            // snapshot. The transcript uses its own stable summary signature, so
            // do not bump the global message version for output-tail, timer, todo,
            // or tool-progress updates.
            true
        }
        ServerEvent::SwarmPlan {
            swarm_id,
            version,
            items,
            participants,
            reason,
            summary,
            ..
        } => {
            // Drop stale out-of-order broadcasts. Server-side plan mutations
            // snapshot under the lock but send after releasing it, so two
            // racing mutations can deliver an older version after a newer
            // one; applying it would regress both the snapshot state and the
            // inline diagram. Same-swarm version regressions are ignored,
            // except near v1 (a deleted-and-recreated plan restarts its
            // version counter and must still render).
            let stale_regression = app.swarm_plan_swarm_id.as_deref() == Some(swarm_id.as_str())
                && app
                    .swarm_plan_version
                    .is_some_and(|current| version < current)
                && version > 2;
            if !stale_regression {
                let snapshot = RemoteSwarmPlanSnapshot {
                    swarm_id: swarm_id.clone(),
                    version,
                    items: items.clone(),
                    participants: participants.clone(),
                    reason: reason.clone(),
                    summary,
                };
                let notice = snapshot.status_notice();
                app.swarm_plan_swarm_id = Some(snapshot.swarm_id.clone());
                app.swarm_plan_version = Some(snapshot.version);
                app.swarm_plan_items = snapshot.items.clone();
                persist_swarm_plan_snapshot(
                    app,
                    snapshot.swarm_id,
                    snapshot.version,
                    snapshot.items,
                    snapshot.participants,
                    snapshot.reason,
                );
                app.set_status_notice(notice);
            }
            false
        }
        ServerEvent::SwarmPlanProposal {
            swarm_id,
            proposer_session,
            proposer_name,
            summary,
            ..
        } => {
            let proposer =
                proposer_name.unwrap_or_else(|| proposer_session.chars().take(8).collect());
            let message = format!(
                "Plan proposal received in swarm {}\nFrom: {}\nSummary: {}",
                swarm_id, proposer, summary
            );
            app.push_display_message(DisplayMessage::system(message.clone()));
            persist_replay_display_message(app, "system", None, &message);
            app.set_status_notice("Plan proposal received");
            false
        }
        ServerEvent::McpReady { .. } => false,
        ServerEvent::McpStatus { servers } => {
            app.mcp_server_names = servers
                .iter()
                .filter_map(|s| {
                    let (name, count_str) = s.split_once(':')?;
                    let count = count_str.parse::<usize>().unwrap_or(0);
                    Some((name.to_string(), count))
                })
                .collect();
            app.mcp_config = crate::mcp::McpConfig::load_for_dir(
                app.session.working_dir.as_deref().map(std::path::Path::new),
            );
            app.command_suggestions_cache.replace(None);
            // Keep MCP readiness non-intrusive. The footer/tool indicator reads
            // `mcp_server_names` directly, so avoid a transient status notice here:
            // status notices render near the prompt and can cover text while the
            // user is typing during startup.
            false
        }
        ServerEvent::ModelChanged {
            id,
            model,
            provider_name,
            error,
            resolved_credential,
            provider_oauth_email,
            provider_oauth_account_label,
            reasoning_effort,
            context_window,
            ..
        } => {
            // A resume/catalog acknowledgement can arrive before the staged
            // route request has even been sent. It cannot authorize a resend.
            if app.pending_automatic_failover_request_id.is_none()
                && (app.pending_automatic_failover_route.is_some()
                    || (app.pending_route_selection.is_some()
                        && app.pending_fallback_resend.is_some()))
            {
                return false;
            }
            if app
                .pending_automatic_failover_request_id
                .is_some_and(|expected| expected != id)
            {
                return false;
            }
            app.pending_automatic_failover_request_id = None;
            app.pending_automatic_failover_started = None;
            app.remote_model_switch_in_flight = false;
            let automatic_route = app.pending_automatic_failover_route.take();
            let error = error.or_else(|| {
                let selection = automatic_route.as_ref()?;
                use jcode_provider_core::{ResolvedCredential, RuntimeKey};
                let expected_credential = match selection.runtime_key {
                    RuntimeKey::ClaudeOAuth | RuntimeKey::OpenAIOAuth => {
                        Some(ResolvedCredential::Oauth)
                    }
                    RuntimeKey::AnthropicApiKey | RuntimeKey::OpenAIApiKey => {
                        Some(ResolvedCredential::ApiKey)
                    }
                    _ => None,
                };
                let expected_provider =
                    jcode_provider_core::parse_provider_hint(&selection.provider_label);
                let actual_provider = provider_name
                    .as_deref()
                    .and_then(jcode_provider_core::parse_provider_hint);
                let matches = selection.model == model
                    && selection.account_label().is_none_or(|label| {
                        provider_oauth_account_label.as_deref() == Some(label)
                    })
                    && expected_credential.is_none_or(|credential| {
                        resolved_credential == Some(credential)
                    })
                    && expected_provider.is_none_or(|provider| actual_provider == Some(provider));
                (!matches).then(|| {
                    "The server did not confirm the requested failover model/account. Automatic resend stopped. Use /model to choose a route and resend.".to_string()
                })
            });
            if let Some(err) = error {
                let account_switch_failed = app.pending_account_switch_target.take().is_some();
                if let Some(prepared) = app.pending_prompt_after_model_switch.take() {
                    super::input_dispatch::restore_prepared_remote_input(app, prepared);
                }
                // A fallback-offer resend cannot go out on the failed switch;
                // drop it and put the prompt back in the input box instead.
                if let Some(payload) = app.pending_fallback_resend.take() {
                    app.restore_failover_payload(payload);
                }
                app.push_display_message(DisplayMessage::error(
                    crate::tui::app::model_context::model_switch_failure_message(&err, true),
                ));
                app.set_status_notice(if account_switch_failed {
                    "Account switch failed"
                } else {
                    "Model switch failed"
                });
            } else {
                // ModelChanged predates capability metadata. Fetch the typed
                // History catalog after a successful model/account switch.
                app.model_catalog_after_history = true;
                let identity_changed = app.remote_provider_oauth_account_label
                    != provider_oauth_account_label
                    || app.remote_provider_oauth_email != provider_oauth_email
                    || app.remote_resolved_credential != resolved_credential;
                let account_actually_changed = !app.remote_session_facts_provisional
                    && app.remote_provider_model.is_some()
                    && identity_changed;
                if app.remote_provider_model.as_deref() != Some(model.as_str())
                    || identity_changed
                    || provider_name
                        .as_ref()
                        .is_some_and(|name| app.remote_provider_name.as_ref() != Some(name))
                {
                    app.remote_available_service_tiers = None;
                    app.usage_reset.openai_quota_rejected = false;
                    app.remote_serverless_account_confirmed = false;
                    app.serving_route = None;
                }
                app.remote_provider_oauth_email = provider_oauth_email;
                app.remote_provider_oauth_account_label = provider_oauth_account_label;
                // Neither a resume nor a first-frame hint is a model switch.
                let had_provisional_facts =
                    std::mem::take(&mut app.remote_session_facts_provisional);
                let model_actually_changed = !had_provisional_facts
                    && app.remote_provider_model.as_deref() != Some(model.as_str());
                app.update_context_limit_for_model(&model, context_window);
                app.remote_provider_model = Some(model.clone());
                app.clear_remote_startup_phase();
                if let Some(ref pname) = provider_name {
                    app.remote_provider_name = Some(pname.clone());
                }
                let automatic_failover = automatic_route.is_some();
                if let Some(selection) = automatic_route {
                    app.session.route_api_method = Some(selection.api_method);
                }
                let acknowledged_provider = app
                    .remote_provider_name
                    .as_deref()
                    .and_then(jcode_provider_core::parse_provider_hint);
                let account_switch_acknowledged = matches!(
                    app.pending_account_switch_target.as_ref(),
                    Some(crate::tui::AccountPickerAction::Switch { provider_id, label })
                        if app.remote_provider_oauth_account_label.as_ref() == Some(label)
                            && acknowledged_provider.is_some()
                            && jcode_provider_core::parse_provider_hint(provider_id)
                                == acknowledged_provider
                );
                if account_switch_acknowledged {
                    app.pending_account_switch_target = None;
                }
                // Persist the confirmed label, not the next queued cycle target.
                if resolved_credential == Some(jcode_provider_core::ResolvedCredential::Oauth) {
                    let method = match acknowledged_provider {
                        Some(jcode_provider_core::ActiveProvider::Claude) => Some("claude-oauth"),
                        Some(jcode_provider_core::ActiveProvider::OpenAI) => Some("openai-oauth"),
                        _ => None,
                    };
                    if let Some(method) = method {
                        let route = app
                            .remote_provider_oauth_account_label
                            .as_deref()
                            .map(|label| format!("{method}@{label}"))
                            .filter(|route| {
                                jcode_provider_core::oauth_account_label(route).is_some()
                            })
                            .unwrap_or_else(|| method.to_string());
                        app.session.route_api_method = Some(route);
                    }
                }
                // Always replace: a switch to a provider with no OAuth/API
                // distinction must clear the previous route's credential too.
                app.remote_resolved_credential = resolved_credential;
                // Always replace: the server reports the effort the new model
                // runs with (`None` = cleared), so the chip must not keep the
                // previous model's level.
                app.remote_reasoning_effort = reasoning_effort;
                app.invalidate_model_picker_cache();
                app.persist_remote_header_hint();
                if model_actually_changed && !app.auth_catalog_refresh_pending {
                    let is_oauth = app.remote_resolved_credential
                        == Some(jcode_provider_core::ResolvedCredential::Oauth);
                    let suffix = crate::tui::app::helpers::switched_model_account_suffix(
                        app.remote_resolved_credential
                            .map(|credential| credential.auth_method_label()),
                        app.remote_provider_oauth_email
                            .as_ref()
                            .filter(|_| is_oauth)
                            .map(|email| email.as_str()),
                    );
                    // One line for an automatic failover: the confirmed route
                    // replaces the in-flight "Switching to" line and absorbs
                    // a usage-limit error as its cause.
                    let message = if automatic_failover {
                        app.confirmed_failover_message(&model, &suffix)
                    } else {
                        format!("✓ Switched to model: {}{}", model, suffix)
                    };
                    app.push_display_message(DisplayMessage::system(message));
                }
                if model_actually_changed {
                    app.set_status_notice(format!("Model → {}", model));
                } else if account_actually_changed || account_switch_acknowledged {
                    let label = crate::tui::TuiState::startup_oauth_account_label(app);
                    app.set_status_notice(match label {
                        Some(label) => format!("Account → {}", label),
                        None => "Account updated".to_string(),
                    });
                }
            }
            // Same-model account acknowledgements change header identity too.
            // Clear cached header preparation and request a frame even when no
            // transcript announcement was added (including switch failures).
            crate::tui::ui::prepare::invalidate_header_prep_cache();
            true
        }
        ServerEvent::AccountUsage {
            anthropic, openai, ..
        } => {
            if app.is_remote && !app.is_replay {
                crate::tui::ui::header::startup_limits::remember(&anthropic, &openai);
            }
            crate::usage::set_remote_account_usage(anthropic, openai);
            crate::tui::ui::prepare::invalidate_header_prep_cache();
            true
        }
        ServerEvent::ModelUsageUpdated { route } => {
            for cached in &mut app.remote_model_options {
                if cached.model == route.model
                    && cached.provider == route.provider
                    && cached.api_method == route.api_method
                {
                    cached.usage = route.usage.clone();
                }
            }
            app.invalidate_model_picker_cache();
            true
        }
        ServerEvent::AvailableModelsUpdated {
            provider_name,
            provider_model,
            available_models,
            available_model_routes,
        } => {
            // Prefetch can hydrate account capabilities after initial History.
            // This legacy event has no tiers, so request authoritative metadata.
            app.model_catalog_after_history = true;
            let model_catalog_snapshot = jcode_provider_core::ModelCatalogSnapshot::new(
                provider_name,
                provider_model,
                available_models,
                available_model_routes,
            );
            let mut explicit_refresh_summary_shown = false;
            if let Some((before_models, before_routes)) =
                app.pending_remote_model_refresh_snapshot.take()
            {
                let summary = crate::provider::summarize_model_catalog_refresh(
                    before_models,
                    model_catalog_snapshot.available_models.clone(),
                    before_routes,
                    model_catalog_snapshot.model_routes.clone(),
                );
                app.push_display_message(DisplayMessage::system(
                    app_mod::model_context::format_model_refresh_summary(&summary),
                ));
                app.set_status_notice(format!(
                    "Model list refreshed: +{} models, +{} routes, ~{} changed",
                    summary.models_added, summary.routes_added, summary.routes_changed
                ));
                explicit_refresh_summary_shown = true;
            }
            let outcome = app.replace_remote_model_catalog_snapshot(model_catalog_snapshot);
            if !outcome.catalog_changed {
                // Exact duplicate of the catalog we already hold. Shared-server
                // bus chatter rebroadcasts this frequently; skip the cache
                // rewrite, picker refresh, and full-frame redraw so idle
                // catalog noise cannot stall the input line. An explicit
                // user-requested refresh still repaints so its summary message
                // appears immediately.
                return explicit_refresh_summary_shown;
            }
            app.remote_model_catalog_generation =
                app.remote_model_catalog_generation.saturating_add(1);
            app.persist_remote_model_catalog_cache();
            if outcome.provider_meta_changed {
                app.update_terminal_title();
            }
            // A picker opened before the catalog landed is showing placeholder
            // rows; rebuild it in place now that real routes exist.
            app.refresh_open_model_picker_after_catalog_update();
            // The catalog event can arrive while the client is otherwise idle.
            // Returning false here leaves the updated picker, refresh summary,
            // and status notice invisible until an unrelated input or periodic
            // redraw happens.
            true
        }
        ServerEvent::ReasoningEffortChanged {
            effort,
            model,
            error,
            ..
        } => {
            if let Some(err) = error {
                app.push_display_message(DisplayMessage::error(format!(
                    "Failed to set effort: {}",
                    err
                )));
                false
            } else {
                app.remote_reasoning_effort = effort.clone();
                let model_changed = if let Some(new_model) = model {
                    let changed = app.remote_provider_model.as_deref() != Some(new_model.as_str());
                    app.remote_provider_model = Some(new_model.clone());
                    app.session.model = Some(new_model);
                    changed
                } else {
                    false
                };
                app.invalidate_model_picker_cache();
                app.persist_remote_header_hint();
                if model_changed {
                    crate::tui::ui::prepare::invalidate_header_prep_cache();
                }
                let label = effort
                    .as_deref()
                    .map(app_mod::effort_display_label)
                    .unwrap_or("default");
                if !std::mem::take(&mut app.suppress_next_reasoning_effort_message) {
                    app.push_display_message(DisplayMessage::system(format!(
                        "✓ Reasoning effort → {}",
                        label
                    )));
                }
                app.set_status_notice(format!("Effort: {}", label));
                true
            }
        }
        ServerEvent::ServiceTierChanged {
            service_tier,
            error,
            pending,
            ..
        } => {
            if pending {
                app.push_display_message(DisplayMessage::system(
                    "Speed change requested. Waiting for session configuration access.",
                ));
                app.set_status_notice("Speed: change requested (waiting)");
            } else if let Some(err) = error {
                app.push_display_message(DisplayMessage::error(format!(
                    "Failed to set fast mode: {}",
                    err
                )));
            } else {
                let tier_changed = app.remote_service_tier != service_tier;
                app.remote_service_tier = service_tier.clone();
                if tier_changed {
                    app.remote_reported_service_tier = None;
                    app.remote_service_tier_confirmation_pending = true;
                }
                let enabled = app_mod::service_tier_is_fast(service_tier.as_deref());
                let label = service_tier
                    .as_deref()
                    .map(app_mod::service_tier_display_label)
                    .unwrap_or("Standard");
                let applies_next_request = app.is_processing;
                // Duplicate acknowledgements should not flood the transcript or
                // discard a provider confirmation for the unchanged tier.
                if tier_changed {
                    app.push_display_message(DisplayMessage::system(
                        app_mod::fast_mode_success_message(enabled, label, applies_next_request),
                    ));
                }
                app.set_status_notice(app_mod::fast_mode_status_notice(
                    service_tier.as_deref(),
                    applies_next_request,
                ));
            }
            true
        }
        ServerEvent::TransportChanged {
            transport, error, ..
        } => {
            if let Some(err) = error {
                app.push_display_message(DisplayMessage::error(format!(
                    "Failed to set transport: {}",
                    err
                )));
            } else {
                app.remote_transport = transport.clone();
                let label = transport.as_deref().unwrap_or("unknown");
                app.push_display_message(DisplayMessage::system(format!(
                    "✓ Transport → {}",
                    label
                )));
                app.set_status_notice(format!("Transport: {}", label));
            }
            false
        }
        ServerEvent::CompactionModeChanged { mode, error, .. } => {
            if let Some(err) = error {
                app.push_display_message(DisplayMessage::error(format!(
                    "Failed to set compaction mode: {}",
                    err
                )));
            } else {
                let label = mode.as_str();
                app.remote_compaction_mode = Some(mode);
                app.push_display_message(DisplayMessage::system(format!(
                    "✓ Compaction mode → {}",
                    label
                )));
                app.set_status_notice(format!("Compaction: {}", label));
            }
            false
        }
        ServerEvent::SoftInterruptInjected {
            content,
            display_role,
            point,
            tools_skipped,
            ..
        } => {
            crate::logging::info(&format!(
                "REMOTE_INTERRUPT_EVENT_RECEIVED kind=soft_interrupt_injected session={:?} point={} display_role={:?} tools_skipped={:?} content_bytes={} content_chars={} pending_soft_interrupts={}",
                app.remote_session_id,
                point,
                display_role,
                tools_skipped,
                content.len(),
                content.chars().count(),
                app.pending_soft_interrupts.len()
            ));
            let ops = app.stream_buffer.flush();
            app.apply_stream_ops(ops);
            if !app.streaming.streaming_text.is_empty() {
                let duration = app.display_turn_duration_secs();
                let flushed = app.take_streaming_text();
                let flushed = app.collapse_reasoning_for_commit(flushed);
                if !flushed.trim().is_empty() {
                    app.push_display_message(DisplayMessage {
                        role: "assistant".to_string(),
                        content: flushed,
                        tool_calls: vec![],
                        duration_secs: duration,
                        title: None,
                        tool_data: None,
                    });
                }
                app.push_turn_footer(duration);
            }
            let role = display_role.unwrap_or_else(|| {
                crate::message::legacy_display_role(&content)
                    .map_or("user", |role| role.as_str())
                    .to_owned()
            });
            let injected_images = if jcode_session_types::transcript::is_human(&role) {
                app.mark_soft_interrupt_injected(&content)
            } else {
                Vec::new()
            };
            // A swarm delivery may still carry the provider-facing `user` role.
            if matches!(role.as_str(), "user" | "system" | "background_task")
                && let Some(swarm) =
                    super::super::remote_notifications::swarm_delivery_display_message(&content)
            {
                app.push_display_message(swarm);
            } else if role == "background_task" {
                if let Some(completed) =
                    crate::message::parse_background_task_notification_markdown(&content)
                {
                    let status = if completed.status.contains("completed") {
                        crate::tui::BackgroundTaskRowStatus::Completed
                    } else {
                        crate::tui::BackgroundTaskRowStatus::Failed
                    };
                    let label = crate::message::background_task_display_label(
                        &completed.tool_name,
                        completed.display_name.as_deref(),
                    );
                    app.finish_background_task(completed.task_id, label, status);
                }
                // Task chrome does not replace a chronological delivery entry.
                app.push_display_message(DisplayMessage::background_task(content.clone()));
            } else if role == "file_activity"
                || (role == "system" && content.starts_with("⚠ File activity: "))
            {
                // The stacked file-activity row already shows these edits.
                // Add a row only when this client never received them.
                if app.file_activity_stack.is_none() {
                    let row =
                        super::super::remote_notifications::typed_file_activity_display_message(
                            &content,
                        )
                        .unwrap_or_else(|| DisplayMessage::system(content.clone()));
                    app.push_display_message(row);
                }
            } else if matches!(role.as_str(), "system" | "user")
                && let Some(summary) = crate::todo::auto_poke_display_summary(&content)
            {
                // Older servers can omit the role. Recognize tagged reminders
                // before the generic context renderer exposes their instructions.
                app.push_display_message(DisplayMessage::system(summary.to_owned()));
            } else if let Some(reminder) =
                super::super::turn::system_reminder::system_reminder_body(&content)
            {
                // A reminder that follows a swarm delivery only tells the model
                // how to reply to the row above it. Other reminders get their
                // own row, without the model-facing tags.
                let annotates_swarm_row = app
                    .display_messages()
                    .last()
                    .is_some_and(|message| message.role == "swarm");
                if !annotates_swarm_row && !reminder.is_empty() {
                    // The late MCP announcement lists every tool with its
                    // schema for the model. Show only a one-line summary.
                    let shown = super::super::turn::system_reminder::late_mcp_announcement_summary(
                        reminder,
                    )
                    .unwrap_or_else(|| reminder.to_string());
                    app.push_display_message(
                        DisplayMessage::system(shown).with_title("Context notification"),
                    );
                }
            } else if role == jcode_tui_messages::jarvis::JARVIS_USER_ROLE {
                app.push_display_message(DisplayMessage::jarvis_user(content.clone()));
                if !injected_images.is_empty() {
                    app.publish_user_image_previews(&injected_images);
                }
            } else {
                // Do not coalesce repeated system injections: each delivery is
                // its own event in the conversation timeline.
                let is_user = role == "user";
                let title = (role == "system").then(|| "Context notification".to_string());
                app.push_display_message(DisplayMessage {
                    role,
                    content,
                    tool_calls: vec![],
                    duration_secs: None,
                    title,
                    tool_data: None,
                });
                if is_user && !injected_images.is_empty() {
                    app.publish_user_image_previews(&injected_images);
                }
            }
            if let Some(n) = tools_skipped {
                app.set_status_notice(format!("⚡ {} tool(s) skipped", n));
            }
            false
        }
        ServerEvent::MemoryInjected {
            count,
            prompt,
            display_prompt,
            prompt_chars: _,
            computed_age_ms,
            entries: _,
        } => {
            // The server confirms actual context injection. A stale local
            // toggle must not hide what the model received.
            let plural = if count == 1 { "memory" } else { "memories" };
            let display_prompt = if let Some(display_prompt) = display_prompt {
                display_prompt.clone()
            } else if prompt.trim().is_empty() {
                "# Memory\n\n## Notes\n1. (content unavailable from server event)".to_string()
            } else {
                prompt.clone()
            };
            crate::memory::record_injected_prompt(&prompt, count, computed_age_ms);
            let summary = if count == 1 {
                "🧠 auto-recalled 1 memory".to_string()
            } else {
                format!("🧠 auto-recalled {} memories", count)
            };
            app.push_display_message(DisplayMessage::memory(summary, display_prompt));
            app.set_status_notice(format!("🧠 {} relevant {} injected", count, plural));
            false
        }
        ServerEvent::MemoryActivity { activity } => {
            if app.memory_enabled {
                crate::memory::apply_remote_activity_snapshot(&activity);
            }
            false
        }
        ServerEvent::Notification {
            from_session,
            from_name,
            notification_type,
            message,
        } => {
            // The daemon emits one progress notification per dispatched
            // follow-up, not a Done/TurnStarted pair. A skipped poke, worker
            // message or sync-wait notice is not a turn boundary.
            if from_session == "runtime"
                && from_name.as_deref() == Some("daemon continuation")
                && matches!(&notification_type, crate::protocol::NotificationType::Message {
                    scope: Some(scope), ..
                } if scope == "runtime")
            {
                app.note_daemon_poke();
            }
            let sender = from_name
                .clone()
                .or_else(|| crate::id::extract_session_name(&from_session).map(str::to_string))
                .unwrap_or_else(|| from_session[..8.min(from_session.len())].to_string());

            let background_task_scope = matches!(
                &notification_type,
                crate::protocol::NotificationType::Message {
                    scope: Some(scope),
                    ..
                } if scope == "background_task"
            );

            let runtime_activity_scope = match &notification_type {
                crate::protocol::NotificationType::Message {
                    scope: Some(scope), ..
                } if matches!(
                    scope.as_str(),
                    "auth_activity" | "catalog_activity" | "background_activity"
                ) =>
                {
                    Some(scope.as_str())
                }
                _ => None,
            };

            if background_task_scope {
                let presentation = present_swarm_notification(
                    &sender,
                    &notification_type,
                    &message,
                    crate::config::config().display.compact_notifications,
                );
                if crate::message::parse_background_task_progress_notification_markdown(&message)
                    .is_some()
                {
                    app.upsert_running_background_task_progress(&message);
                } else {
                    if let Some(completed) =
                        crate::message::parse_background_task_notification_markdown(&message)
                    {
                        let status = if completed.status.contains("completed") {
                            crate::tui::BackgroundTaskRowStatus::Completed
                        } else {
                            crate::tui::BackgroundTaskRowStatus::Failed
                        };
                        let label = crate::message::background_task_display_label(
                            &completed.tool_name,
                            completed.display_name.as_deref(),
                        );
                        app.finish_background_task(completed.task_id, label, status);
                    }
                }
                app.set_status_notice(presentation.status_notice);
                return false;
            }

            if let Some(scope) = runtime_activity_scope {
                if message.trim().is_empty() {
                    app.set_status_notice(runtime_activity_status_notice(&message));
                    return false;
                }
                if scope == "catalog_activity"
                    && (message.starts_with("**Model ready:**")
                        || message.starts_with("**Model access refreshed**"))
                {
                    app.finish_auth_catalog_refresh();
                }
                if app.onboarding_flow_active()
                    && matches!(scope, "auth_activity" | "catalog_activity")
                {
                    app.set_status_notice(runtime_activity_status_notice(&message));
                    return false;
                }
                if scope == "catalog_activity"
                    && let Some(progress) =
                        crate::message::parse_background_task_progress_notification_markdown(
                            &message,
                        )
                {
                    let status_notice = progress.summary.clone();
                    app.upsert_running_background_task_progress(&message);
                    app.set_status_notice(status_notice);
                    return false;
                } else if scope == "background_activity" {
                    if let Some(completed) =
                        crate::message::parse_background_task_notification_markdown(&message)
                    {
                        let status = if completed.status.contains("completed") {
                            crate::tui::BackgroundTaskRowStatus::Completed
                        } else {
                            crate::tui::BackgroundTaskRowStatus::Failed
                        };
                        let label = crate::message::background_task_display_label(
                            &completed.tool_name,
                            completed.display_name.as_deref(),
                        );
                        app.finish_background_task(completed.task_id, label, status);
                        return false;
                    } else if !app.upsert_running_background_task_started(&message) {
                        app.push_display_message(DisplayMessage::background_task(message.clone()));
                        persist_replay_display_message(app, "background_task", None, &message);
                    }
                } else {
                    app.push_display_message(DisplayMessage::system(message.clone()));
                    persist_replay_display_message(app, "system", None, &message);
                }
                app.set_status_notice(runtime_activity_status_notice(&message));
                return false;
            }

            let presentation = present_swarm_notification(
                &sender,
                &notification_type,
                &message,
                crate::config::config().display.compact_notifications,
            );
            // Plan bookkeeping churn (assignments, version bumps, approvals)
            // arrives constantly while a plan runs. It only needs to pass by
            // on the status line; the inline plan graph message already shows
            // the resulting DAG state in the transcript.
            let plan_scope = matches!(
                &notification_type,
                crate::protocol::NotificationType::Message {
                    scope: Some(scope),
                    ..
                } if scope == "plan"
            );
            if plan_scope {
                app.set_status_notice(format!("{} · {}", presentation.title, presentation.message));
                return false;
            }
            let swarm_report_scope = matches!(
                &notification_type,
                crate::protocol::NotificationType::Message {
                    scope: Some(scope),
                    ..
                } if scope == "swarm"
            );
            if swarm_report_scope {
                // A report is the terminal snapshot of an agent, not another
                // prose message to read. Keep the live card under the spawn call
                // and insert a duplicate snapshot where the report arrived.
                if let Some(mut member) = app
                    .remote_swarm_members
                    .iter()
                    .find(|member| member.session_id == from_session)
                    .cloned()
                {
                    if matches!(member.status.as_str(), "running" | "streaming" | "thinking") {
                        member.status = "completed".to_string();
                    }
                    if let Some(snapshot) = crate::tui::ui::encode_swarm_agent_snapshot(&member) {
                        app.push_display_message(DisplayMessage::swarm(
                            crate::tui::ui::SWARM_AGENT_SNAPSHOT_TITLE,
                            snapshot.clone(),
                        ));
                        persist_replay_display_message(
                            app,
                            "swarm",
                            Some(crate::tui::ui::SWARM_AGENT_SNAPSHOT_TITLE.to_string()),
                            &snapshot,
                        );
                    }
                }
                app.set_status_notice(format!(
                    "{} {} finished",
                    crate::id::session_icon(&sender),
                    sender
                ));
                return false;
            }
            if let Some(edit) =
                super::super::remote_notifications::FileActivityEdit::from_notification(
                    &sender,
                    &notification_type,
                )
            {
                // Peer edits stack into one row instead of adding one each.
                if let Some(row) = app.push_file_activity(edit) {
                    persist_replay_display_message(app, "swarm", row.title, &row.content);
                }
                app.set_status_notice(presentation.status_notice);
                return false;
            }
            let now = std::time::Instant::now();
            let since_last = app
                .swarm_last_message_at
                .insert(sender.clone(), now)
                .map(|prev| now.duration_since(prev).as_secs_f32());
            let mut swarm_message =
                DisplayMessage::swarm(presentation.title.clone(), presentation.message.clone());
            swarm_message.duration_secs = since_last;
            app.push_display_message(swarm_message);
            persist_replay_display_message(
                app,
                "swarm",
                Some(presentation.title.clone()),
                &presentation.message,
            );
            app.set_status_notice(presentation.status_notice);
            false
        }
        ServerEvent::Transcript { text, mode } => {
            apply_transcript_event(app, text, mode);
            true
        }
        ServerEvent::VoiceActivity { activity } => {
            app.apply_external_voice_activity(activity);
            true
        }
        ServerEvent::InputShellResult { result } => {
            app.push_display_message(DisplayMessage::system(
                crate::message::format_input_shell_result_markdown(&result),
            ));
            app.set_status_notice(crate::message::input_shell_status_notice(&result));
            false
        }
        ServerEvent::Compaction {
            trigger,
            pre_tokens,
            post_tokens,
            tokens_saved,
            duration_ms,
            messages_dropped,
            messages_compacted,
            summary_chars,
            active_messages,
        } => {
            app.handle_compaction_event(crate::compaction::CompactionEvent {
                trigger,
                pre_tokens,
                post_tokens,
                tokens_saved,
                duration_ms,
                messages_dropped,
                messages_compacted,
                summary_chars,
                active_messages,
            });
            false
        }
        ServerEvent::SplitResponse {
            new_session_id,
            new_session_name,
            ..
        } => {
            if app.workspace_client.handle_split_response(&new_session_id) {
                finish_remote_split_launch(app);
                app.pending_split_request = false;
                app.pending_split_startup_message = None;
                app.pending_split_parent_session_id = None;
                app.pending_split_prompt = None;
                app.pending_split_model_override = None;
                app.pending_split_provider_key_override = None;
                app.pending_split_label = None;
                app.push_display_message(DisplayMessage::system(format!(
                    "Added {} to workspace.",
                    new_session_name,
                )));
                app.set_status_notice(format!("Workspace + {}", new_session_name));
                return false;
            }
            if crate::tui::is_ssh_remote() {
                finish_remote_split_launch(app);
                app.pending_split_request = false;
                app.pending_split_model_override = None;
                app.pending_split_provider_key_override = None;
                app.pending_split_label = None;
                // The armed-prompt hotkey forks on the VM. Stage the prompt for
                // a second SSH client, which submits it once attached.
                if let Some(prompt) = app.pending_split_prompt.take() {
                    App::save_startup_submission_for_session(
                        &new_session_id,
                        prompt.content,
                        prompt.images,
                    );
                    let manual = app_mod::ssh_child_manual_command(&new_session_id);
                    match app_mod::spawn_ssh_child_in_new_terminal(&new_session_id) {
                        Ok(true) => {
                            app.push_display_message(DisplayMessage::system(format!(
                                "Prompt launched in {new_session_name} on the remote host (opened in new window)",
                            )));
                            app.set_status_notice(format!("Prompt → {new_session_name}"));
                        }
                        Ok(false) => {
                            app.push_display_message(DisplayMessage::system(format!(
                                "Remote session {new_session_name} created with your prompt staged.\n\nNo terminal found. Open it manually:\n  {manual}",
                            )));
                            app.set_status_notice("Prompt session created");
                        }
                        Err(error) => {
                            app.push_display_message(DisplayMessage::error(format!(
                                "Remote session {new_session_name} was created but failed to open a window: {error}\n\nOpen it manually:\n  {manual}",
                            )));
                            app.set_status_notice("Prompt window failed");
                        }
                    }
                    return true;
                }
                app.set_status_notice(format!(
                    "Remote session created: {new_session_id}. Resume using --ssh and --resume."
                ));
                return false;
            }
            finish_remote_split_launch(app);
            app.pending_split_request = false;
            let startup_message = app.pending_split_startup_message.take();
            let parent_session_id_override = app.pending_split_parent_session_id.take();
            let startup_prompt = app.pending_split_prompt.take();
            let model_override = app.pending_split_model_override.take();
            let provider_key_override = app.pending_split_provider_key_override.take();
            let split_label = app.pending_split_label.take();
            if let Some(startup_message) = startup_message {
                app_mod::commands::prepare_review_spawned_session(
                    &new_session_id,
                    startup_message,
                    model_override,
                    provider_key_override,
                    split_label.clone().map(|label| label.to_ascii_lowercase()),
                    parent_session_id_override,
                );
            } else if let Some(startup_prompt) = startup_prompt {
                App::save_startup_submission_for_session(
                    &new_session_id,
                    startup_prompt.content,
                    startup_prompt.images,
                );
            }
            let exe = app_mod::launch_client_executable();
            let cwd = crate::session::Session::load(&new_session_id)
                .ok()
                .and_then(|session| session.working_dir)
                .map(std::path::PathBuf::from)
                .filter(|path| path.is_dir())
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let socket = jcode_env::var("JCODE_SOCKET").ok();
            match spawn_in_new_terminal(&exe, &new_session_id, &cwd, socket.as_deref()) {
                Ok(true) => {
                    if let Some(label) = split_label.as_deref() {
                        app.push_display_message(DisplayMessage::system(format!(
                            "🔍 {} launched in {}.",
                            label, new_session_name,
                        )));
                        app.set_status_notice(format!("{} launched", label));
                    } else {
                        app.push_display_message(DisplayMessage::system(format!(
                            "✂ Split → {} (opened in new pane/window)",
                            new_session_name,
                        )));
                        app.set_status_notice(format!("Split → {}", new_session_name));
                    }
                }
                Ok(false) => {
                    if let Some(label) = split_label.as_deref() {
                        app.push_display_message(DisplayMessage::system(format!(
                            "🔍 {} session {} created.\n\nNo terminal found. Resume manually:\n  jcode --resume {}",
                            label, new_session_name, new_session_id,
                        )));
                        app.set_status_notice(format!("{} session created", label));
                    } else {
                        app.push_display_message(DisplayMessage::system(format!(
                            "✂ Split → {}\n\nNo terminal found. Resume manually:\n  jcode --resume {}",
                            new_session_name, new_session_id,
                        )));
                    }
                }
                Err(e) => {
                    if let Some(label) = split_label.as_deref() {
                        app.push_display_message(DisplayMessage::error(format!(
                            "{} session {} was created but failed to open a window: {}\n\nResume manually: jcode --resume {}",
                            label, new_session_name, e, new_session_id,
                        )));
                        app.set_status_notice(format!("{} open failed", label));
                    } else {
                        app.push_display_message(DisplayMessage::error(format!(
                            "Split created {} but failed to open window: {}\n\nResume manually: jcode --resume {}",
                            new_session_name, e, new_session_id,
                        )));
                    }
                }
            }
            false
        }
        ServerEvent::CompactResult {
            message, success, ..
        } => super::server_event_handlers::handle_compact_result(app, message, success),
        ServerEvent::ResumeAllResult {
            resumed, message, ..
        } => super::server_event_handlers::handle_resume_all_result(app, resumed, message),
        ServerEvent::StdinRequest { .. } => {
            app.set_status_notice("⌨ Interactive terminal detected (command will timeout)");
            false
        }
        ServerEvent::PeerUserMessage { content } => {
            app.handle_peer_user_message(&content);
            true
        }
        ServerEvent::DecisionRequest {
            request_id,
            question,
            options,
            tool_call_id: _,
        } => {
            if !app.is_processing {
                // The turn that raised this question already ended on this
                // client; decision forwarding lags the turn-end event, and
                // the reply channel is gone, so showing the chooser would
                // lock the input on a question whose answer goes nowhere.
                crate::logging::warn(&format!(
                    "Ignoring stale DecisionRequest {request_id}: the turn already stopped"
                ));
                return true;
            }
            let options: Vec<(String, Option<String>)> = options
                .into_iter()
                .map(|opt| (opt.label, opt.detail))
                .collect();
            if options.is_empty() {
                crate::logging::warn("DecisionRequest with no options; ignoring");
                return false;
            }
            app.push_display_message(DisplayMessage::system(format!("❓ {}", question)));
            let new_decision = crate::tui::app::PendingDecision {
                request_id,
                question,
                options,
                selected: 0,
                answer_draft: String::new(),
            };
            if app.pending_decision.is_some() {
                // A second ask_user while the chooser is open: queue it
                // instead of dropping the first reply channel; answered in
                // order once the visible chooser resolves.
                app.pending_decision_queue.push_back(new_decision);
                app.set_status_notice("Another question is queued after the current one");
                return true;
            }
            // The chooser owns the keyboard from here on; close any inline
            // picker preview so it cannot sit atop the chooser. The draft is
            // untouched, so editing the input after the answer reopens it.
            if app
                .inline_interactive_state
                .as_ref()
                .is_some_and(|picker| picker.preview)
            {
                app.inline_interactive_state = None;
            }
            // Scroll overlays and fullscreen pickers (/help, changelog, model
            // status, commit log, image preview, session/login/account/usage)
            // render instead of the chooser, hiding the question while it
            // swallows Enter; close them all so it is visible and owns keys.
            app.session_picker_overlay = None;
            app.login_picker_overlay = None;
            app.account_picker_overlay = None;
            app.usage_overlay = None;
            app.panel_image_preview = None;
            app.commit_log_overlay = None;
            app.changelog_scroll = None;
            app.help_scroll = None;
            app.model_status_scroll = None;
            app.pending_decision = Some(new_decision);
            // Turn blocked on the human: publish `blocked` via OSC 9 for herdr.
            crate::tui::app::decision_osc9::emit_decision_osc9(true);
            app.set_status_notice("Decision needed: pick a number, or type your own answer");
            true
        }
        _ => false,
    }
}

#[path = "server_events/activity_notice.rs"]
mod activity_notice;
use activity_notice::runtime_activity_status_notice;

#[cfg(test)]
#[path = "server_events/runtime_command_tests.rs"]
mod runtime_command_tests;
