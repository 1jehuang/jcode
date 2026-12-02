use super::{App, DisplayMessage, ProcessingStatus, is_context_limit_error};
use crate::bus::{
    BackgroundTaskCompleted, BackgroundTaskProgressEvent, BusEvent, InputShellCompleted,
    ManualToolCompleted, UiActivity, UiActivityKind,
};
use crate::message::{
    ContentBlock, Message, Role, background_task_status_notice,
    format_background_task_notification_markdown,
};
use crate::session::StoredDisplayRole;
use crate::tui::terminal_events::EventStream;
use anyhow::Result;
use crossterm::event::{Event, KeyEventKind};
use ratatui::DefaultTerminal;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

const BACKGROUND_PROGRESS_NOTICE_MIN_INTERVAL: Duration = Duration::from_millis(400);
const BACKGROUND_PROGRESS_IDENTICAL_NOTICE_TTL: Duration = Duration::from_secs(2);

pub(super) async fn process_turn_with_input(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    event_stream: &mut EventStream,
    bus_receiver: &mut Receiver<BusEvent>,
) {
    match app
        .run_turn_interactive(terminal, event_stream, Some(bus_receiver))
        .await
    {
        Ok(()) => {
            app.last_stream_error = None;
            app.local_usage_limit_resume_attempts = 0;
            app.last_submitted_input = None;
        }
        Err(error) => {
            let err_str = crate::util::format_error_chain(&error);
            if super::is_request_payload_too_large_error(&err_str) {
                if !app
                    .try_recover_payload_too_large_and_retry(terminal, event_stream)
                    .await
                {
                    app.handle_turn_error(err_str);
                }
            } else if is_context_limit_error(&err_str) {
                if !app.try_auto_compact_and_retry(terminal, event_stream).await {
                    app.handle_turn_error(err_str);
                }
            } else {
                app.handle_turn_error(err_str);
            }
        }
    }

    if app.cloud_handoff_blocks_work() {
        finish_turn(app);
        app.poll_cloud_job();
        return;
    }

    if app.pending_queued_dispatch {
        finish_turn(app);
        return;
    }

    // A quota hold remains the same logical turn. Do not queue pokes or
    // drain user followups while waiting, or after its resume budget trips.
    if app.local_usage_limit_resume_attempts > 0 {
        finish_turn(app);
        return;
    }
    // Commands queued with Ctrl+Enter run before queued prompts, matching the
    // remote dispatcher. If one starts its own turn, the prompts wait for it.
    if !app.queued_commands.is_empty() {
        app.is_processing = false;
        app.status = ProcessingStatus::Idle;
        super::input::run_queued_commands_local(app);
        if app.pending_turn || app.is_processing {
            finish_turn(app);
            return;
        }
    }

    app.process_queued_messages(terminal, event_stream).await;
    finish_turn(app);
}

pub(super) fn handle_tick(app: &mut App) -> bool {
    let reset_redraw = app.poll_usage_reset() | app.poll_cloud_job();
    app.expire_presumed_focus();
    crate::tui::window_visibility::poll(app.client_focused(), app.is_processing);
    app.refresh_terminal_title_metrics();
    app.sync_herdr_agent_state();
    // Liveness breadcrumb: if the UI loop wedges, the watchdog reports this as
    // the last phase that made progress.
    crate::logging::watchdog::beat("tui.idle_tick");
    // The decorative animation must still request redraws here: the run loops
    // decide *how* to paint (cheap animation-only repaint vs full frame) at the
    // draw site. Excluding it here instead would mean animation ticks request
    // no paint at all, which drops the animation to whatever unrelated events
    // happen to trigger (~4fps in practice).
    let mut needs_redraw = reset_redraw
        | crate::tui::periodic_redraw_required(app)
        | crate::tui::terminal_events::theme_redraw_pending();
    needs_redraw |= app.poll_oauth_account_telemetry();
    needs_redraw |= app.poll_account_picker_usage();
    needs_redraw |= app.poll_local_usage_limit_recovery();
    needs_redraw |= app.retire_expired_status_notice();
    needs_redraw |= app.flush_pending_resize_redraw();
    app.maybe_capture_runtime_memory_heartbeat();
    app.maybe_release_idle_heap();
    needs_redraw |= app.poll_idle_hibernation();
    // Surface the cold-cache transcript warning the moment the TTL expires
    // while idle, not only when the next request starts.
    needs_redraw |= app.maybe_push_idle_cold_cache_warning();
    needs_redraw |= app.progress_copy_selection_edge_autoscroll();
    app.progress_mouse_scroll_animation();
    needs_redraw |= app.update_pinned_images_auto_hide();
    // Dissolve stale (off-screen) reasoning traces with zero visible motion.
    needs_redraw |= app.gc_offscreen_reasoning_traces();
    needs_redraw |= app.maybe_backfill_expanded_prompt_history();
    // Adopt the resolved scroll position once a frame containing newly loaded
    // older history has rendered, so manual scrolling resumes seamlessly.
    needs_redraw |= app.reconcile_history_anchor();
    // Same for a resize: adopt the resolved row once the rewrap has rendered.
    needs_redraw |= app.reconcile_resize_anchor();
    if app.submit_input_on_startup && !app.is_processing && !app.cloud_handoff_blocks_work() {
        app.submit_input_on_startup = false;
        app.submit_input();
        needs_redraw = true;
    }
    if !app.is_processing
        && !app.pending_queued_dispatch
        && !app.queued_commands.is_empty()
        && !app.cloud_handoff_blocks_work()
    {
        super::input::run_queued_commands_local(app);
        needs_redraw = true;
    }
    if !app.is_processing
        && !app.pending_turn
        && !app.cloud_handoff_blocks_work()
        && app.has_pending_cloud_recovery()
    {
        app.pending_queued_dispatch = true;
        needs_redraw = true;
    }
    let ops = app.stream_buffer.flush();
    if app.apply_stream_ops(ops) {
        needs_redraw = true;
    }
    needs_redraw |= app.refresh_todos_view_if_needed();
    needs_redraw |= app.refresh_todo_card_if_needed();
    needs_redraw |= app.refresh_completed_todo_report(false);
    needs_redraw |= app.refresh_pinned_todos_if_needed();
    needs_redraw |= app.refresh_justrust_status();
    needs_redraw |= app.sync_wait_ratio.sample(&app.status);
    needs_redraw |= app.prune_irrelevant_background_tasks();
    needs_redraw |= app.refresh_side_panel_linked_content_if_due();
    needs_redraw |= app.poll_model_picker_load();
    needs_redraw |= app.poll_session_picker_load();
    needs_redraw |= app.poll_session_picker_presence();
    needs_redraw |= app.poll_session_picker_search_submission();
    needs_redraw |= app.onboarding_tick();
    needs_redraw |= app.progress_update_simulator();
    needs_redraw |= app.poll_compaction_completion();
    needs_redraw |= app.maybe_refresh_overnight_display_card();
    needs_redraw |= super::commands::poll_local_transfer_prepare(app);
    needs_redraw |= super::commands::maybe_begin_pending_local_transfer(app);
    needs_redraw |= app.maybe_progress_provider_failover_countdown();
    app.check_debug_command();
    needs_redraw |= app.check_stable_version();
    needs_redraw |= app.refresh_keybindings_if_config_reloaded();
    needs_redraw |= app.maybe_finish_background_client_reload();
    needs_redraw |= app.maybe_hot_reload_onto_new_binary();
    if app.pending_migration.is_some() && !app.is_processing && !app.cloud_handoff_blocks_work() {
        app.execute_migration();
        needs_redraw = true;
    }
    if let Some(reset_time) = app.rate_limit_reset
        && !app.cloud_handoff_blocks_work()
        && std::time::Instant::now() >= reset_time
    {
        app.rate_limit_reset = None;
        let account_change_resend = app.account_change_resend_at.take() == Some(reset_time);
        let queued_count = app.queued_messages.len();
        if !account_change_resend {
            let msg = if queued_count > 0 {
                format!("✓ Rate limit reset. Retrying... (+{} queued)", queued_count)
            } else {
                "✓ Rate limit reset. Retrying...".to_string()
            };
            app.push_display_message(DisplayMessage::system(msg));
        }
        app.pending_turn = true;
        needs_redraw = true;
    }

    needs_redraw
}

pub(super) fn handle_terminal_event(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    event: Option<std::result::Result<Event, std::io::Error>>,
) -> Result<bool> {
    crate::logging::watchdog::beat("tui.terminal_event");
    let mut needs_redraw = apply_terminal_event(app, terminal, event)?;
    const MAX_DRAINED_EVENTS_PER_WAKE: usize = 32;
    for _ in 0..MAX_DRAINED_EVENTS_PER_WAKE {
        if let Ok(Some(event)) = crate::tui::terminal_events::try_read() {
            needs_redraw |= apply_terminal_event(app, terminal, Some(Ok(event)))?;
        } else {
            break;
        }
    }
    Ok(needs_redraw)
}

pub(super) fn handle_bus_event(
    app: &mut App,
    bus_event: std::result::Result<BusEvent, RecvError>,
) -> bool {
    match bus_event {
        Ok(BusEvent::BackgroundTaskCompleted(task)) => {
            handle_background_task_completed(app, task);
            true
        }
        Ok(BusEvent::BackgroundTaskProgress(progress)) => {
            handle_background_task_progress(app, progress);
            true
        }
        Ok(BusEvent::BackgroundTaskStalled(task)) => {
            handle_background_task_stalled(app, task);
            true
        }
        Ok(BusEvent::InputShellCompleted(shell)) => {
            handle_input_shell_completed(app, shell);
            true
        }
        Ok(BusEvent::ClipboardPasteCompleted(result)) => {
            app.handle_clipboard_paste_completed(result)
        }
        Ok(BusEvent::ModelRefreshCompleted(result)) => {
            app.handle_model_refresh_completed(result);
            true
        }
        Ok(BusEvent::UiActivity(activity)) => handle_ui_activity(app, activity),
        Ok(BusEvent::GitStatusCompleted(result)) => {
            super::commands::handle_git_status_completed(app, result);
            true
        }
        Ok(BusEvent::ProductivityReportReady(event)) => {
            app.handle_productivity_report_ready(event);
            true
        }
        Ok(BusEvent::MermaidRenderCompleted) => true,
        Ok(BusEvent::GitInfoRefreshed) => true,
        Ok(BusEvent::ClientBinaryChanged) => app.maybe_hot_reload_onto_new_binary(),
        Ok(BusEvent::UsageReport(results)) => {
            app.handle_usage_report(results);
            true
        }
        Ok(BusEvent::UsageReportProgress(progress)) => {
            app.handle_usage_report_progress(progress);
            true
        }
        Ok(BusEvent::SavedAccountLoginCompleted(completion)) => {
            let success = completion.login.success;
            let provider = completion.login.provider.clone();
            let handled = app.handle_saved_account_login_completed(completion);
            if handled && success {
                app.release_rate_limit_hold_after_credentials_changed(Some(&provider));
            }
            handled
        }
        Ok(BusEvent::LoginCompleted(login)) => {
            let success = login.success;
            let provider = login.provider.clone();
            app.handle_login_completed(login);
            if success {
                app.release_rate_limit_hold_after_credentials_changed(Some(&provider));
            }
            true
        }
        Ok(BusEvent::OnboardingModelValidated(result)) => {
            app.handle_onboarding_model_validated(result)
        }
        Ok(BusEvent::ModelsUpdated) => {
            app.invalidate_model_picker_cache();
            app.maybe_apply_event_driven_onboarding_model();
            true
        }
        Ok(BusEvent::ModelUsageUpdated(_)) => {
            app.invalidate_model_picker_cache();
            true
        }
        Ok(BusEvent::AuthCatalogRefreshReady) => {
            app.finish_auth_catalog_refresh();
            true
        }
        Ok(BusEvent::ProviderModelActivated {
            session_id,
            model,
            provider_key,
            message,
            open_picker,
        }) => {
            if session_id != app.session.id {
                return false;
            }
            app.provider_session_id = None;
            app.session.provider_session_id = None;
            app.upstream_provider = None;
            app.invalidate_model_picker_cache();
            app.update_context_limit_for_model(&model, None);
            app.session.provider_key = provider_key.or_else(|| {
                crate::provider::MultiProvider::session_provider_key_after_model_switch(
                    &model,
                    app.provider.name(),
                    app.session.provider_key.as_deref(),
                )
            });
            app.session.model = Some(model.clone());
            let _ = app.session.save();
            if !app.auth_catalog_refresh_pending {
                app.push_display_message(crate::tui::DisplayMessage::system(message));
            }
            app.set_status_notice(format!("Model → {}", model));
            if open_picker {
                app.open_model_picker();
            }
            true
        }
        Ok(BusEvent::UpdateStatus(status)) => {
            app.handle_update_status(status);
            true
        }
        Ok(BusEvent::SessionUpdateStatus(status)) => {
            app.handle_session_update_status(status);
            true
        }
        Ok(BusEvent::DictationCompleted {
            dictation_id,
            session_id,
            text,
            mode,
        }) => {
            if !app.owns_dictation_event(&dictation_id, session_id.as_deref()) {
                return false;
            }
            app.handle_local_dictation_completed(text, mode);
            true
        }
        Ok(BusEvent::DictationFailed {
            dictation_id,
            session_id,
            message,
        }) => {
            if !app.owns_dictation_event(&dictation_id, session_id.as_deref()) {
                return false;
            }
            app.handle_dictation_failure(message);
            true
        }
        Ok(BusEvent::VoiceInputWake) => app.handle_voice_input_wake_local(),
        Ok(BusEvent::CompactionFinished) => app.poll_compaction_completion(),
        Ok(BusEvent::SidePanelUpdated(update)) => {
            if update.session_id == app.session.id {
                app.set_side_panel_snapshot(update.snapshot);
                true
            } else {
                false
            }
        }
        Ok(BusEvent::TodoUpdated(event)) => {
            if event.session_id == app.session.id {
                app.update_terminal_title();
                app.refresh_todos_view_now()
            } else {
                false
            }
        }
        Ok(BusEvent::ManualToolCompleted(result)) => {
            handle_manual_tool_completed(app, result);
            true
        }
        _ => false,
    }
}

pub(super) fn handle_ui_activity(app: &mut App, activity: UiActivity) -> bool {
    let Some(session_id) = app.active_client_session_id() else {
        return false;
    };
    if !activity.is_visible_to_session(session_id) {
        return false;
    }

    match activity.kind {
        UiActivityKind::Background => {
            if !app.upsert_running_background_task_started(&activity.message) {
                app.push_display_message(DisplayMessage::background_task(activity.message.clone()))
            }
        }
        UiActivityKind::Auth | UiActivityKind::Catalog => {
            if activity.message.trim().is_empty() {
                // Status-only lifecycle updates should not leave blank transcript
                // entries.
            } else if activity.kind == UiActivityKind::Catalog
                && crate::message::parse_background_task_progress_notification_markdown(
                    &activity.message,
                )
                .is_some()
            {
                app.upsert_running_background_task_progress(&activity.message);
            } else {
                app.push_display_message(DisplayMessage::system(activity.message.clone()))
            }
        }
    }
    if let Some(status_notice) = activity.status_notice {
        app.set_status_notice(status_notice);
    }
    true
}

fn handle_manual_tool_completed(app: &mut App, result: ManualToolCompleted) {
    if result.session_id != app.session.id {
        return;
    }

    let display_output = if result.is_error
        && !result.output.starts_with("Error:")
        && !result.output.starts_with("error:")
        && !result.output.starts_with("Failed:")
    {
        format!("Error: {}", result.output)
    } else {
        result.output.clone()
    };
    let _ = app.replace_latest_tool_display_message(
        result.tool_call.id.as_str(),
        result.title.clone(),
        display_output,
    );

    app.add_provider_message(Message::tool_result_with_duration(
        &result.tool_call.id,
        &result.output,
        result.is_error,
        Some(result.duration_ms),
    ));
    app.session.add_message_with_duration(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: result.tool_call.id.clone(),
            content: result.output.clone(),
            is_error: if result.is_error { Some(true) } else { None },
        }],
        Some(result.duration_ms),
    );
    let _ = app.session.save();

    if result.tool_call.name == "subagent" {
        app.subagent_status = None;
        app.set_status_notice(if result.is_error {
            "Subagent failed"
        } else {
            "Subagent completed"
        });
    }
}

fn apply_terminal_event(
    app: &mut App,
    _terminal: &mut DefaultTerminal,
    event: Option<std::result::Result<Event, std::io::Error>>,
) -> Result<bool> {
    match event {
        Some(Ok(Event::FocusGained)) => {
            crate::tui::reapply_configured_terminal_modes_after_focus();
            let redraw = app.set_client_focused(true);
            app.note_client_focus(true);
            Ok(redraw)
        }
        Some(Ok(Event::FocusLost)) => {
            app.set_client_focused(false);
            Ok(false)
        }
        Some(Ok(Event::Key(key))) => {
            let key = jcode_tui_core::korean_input::normalize_key_event(key);
            crate::tui::ui::note_key_event_read();
            app.note_client_interaction();
            let before_release =
                (key.kind == KeyEventKind::Release).then(|| app.key_release_visible_state());
            app.update_copy_badge_key_event(key);
            app.observe_voice_key_release(&key);
            if app.handle_voice_key_event(&key) {
                // Voice keys work from every screen and never type.
            } else if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                app.handle_key_press_event(key)?;
            }
            Ok(before_release.is_none_or(|before| before != app.key_release_visible_state()))
        }
        Some(Ok(Event::Paste(text))) => {
            app.note_client_interaction();
            app.handle_paste(text);
            Ok(true)
        }
        Some(Ok(Event::Mouse(mouse))) => {
            if matches!(mouse.kind, crossterm::event::MouseEventKind::Moved) {
                return Ok(false);
            }
            app.note_client_interaction();
            app.handle_mouse_event(mouse);
            Ok(true)
        }
        Some(Ok(Event::Resize(_, _))) => Ok(app.should_redraw_after_resize()),
        _ => Ok(false),
    }
}

fn handle_background_task_completed(app: &mut App, task: BackgroundTaskCompleted) {
    if task.session_id == app.session.id {
        let label = crate::message::background_task_display_label(
            &task.tool_name,
            task.display_name.as_deref(),
        );
        let status = if task.status == crate::bus::BackgroundTaskStatus::Completed {
            crate::tui::BackgroundTaskRowStatus::Completed
        } else {
            crate::tui::BackgroundTaskRowStatus::Failed
        };
        app.finish_background_task(task.task_id.clone(), label, status);
    }
    if !task.notify || task.session_id != app.session.id {
        return;
    }

    let notification = format_background_task_notification_markdown(&task);
    app.set_status_notice(background_task_status_notice(&task));

    if app.is_processing {
        // Mid-turn, the transcript cannot take a user message between a tool
        // call and its result. Deliver it once the turn ends, like a queued
        // soft interrupt; process_queued_messages starts that follow-up turn.
        if task.wake && first_model_delivery(&task) {
            app.push_display_message(DisplayMessage::background_task(notification.clone()));
            app.hidden_queued_system_messages.push(notification);
        }
    } else if !task.wake {
        // As in server mode, a completion that must not wake the model (such
        // as a requested stop) is only shown, never written to its history.
        if first_model_delivery(&task) {
            app.push_display_message(DisplayMessage::background_task(notification));
        }
    } else if first_model_delivery(&task) {
        app.push_display_message(DisplayMessage::background_task(notification.clone()));
        app.add_provider_message(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: notification,
                cache_control: None,
            }]
            .into(),
            timestamp: Some(chrono::Utc::now()),
            tool_duration_ms: None,
        });
        app.session.add_message_with_display_role(
            Role::User,
            vec![ContentBlock::Text {
                text: format_background_task_notification_markdown(&task),
                cache_control: None,
            }],
            Some(StoredDisplayRole::BackgroundTask),
        );
        let _ = app.session.save();

        if !app.cloud_handoff_blocks_work() {
            app.pending_turn = true;
            app.is_processing = true;
            app.status = ProcessingStatus::Sending;
            if app.processing_started.is_none() {
                app.processing_started = Some(std::time::Instant::now());
            }
            app.visible_turn_started = Some(std::time::Instant::now());
        }
    }
}

/// A turn's tool-execution loop subscribes to the bus beside the main loop, so
/// one completion can arrive twice; only the first reaches the model. Keyed by
/// `wake` too: a passive copy is only shown, so it must not stop a later
/// waking republish (an interrupted `bg wait` releasing its hold) from
/// reaching the model.
/// shortcut: process-wide and never pruned (one small key per finished task);
/// move onto `App` if sessions ever run thousands of background tasks.
fn first_model_delivery(task: &BackgroundTaskCompleted) -> bool {
    static DELIVERED: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashSet<(String, String, bool)>>,
    > = std::sync::LazyLock::new(Default::default);
    DELIVERED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert((task.session_id.clone(), task.task_id.clone(), task.wake))
}

fn handle_background_task_stalled(app: &mut App, task: crate::bus::BackgroundTaskStalled) {
    if task.session_id != app.session.id {
        return;
    }

    let notification = crate::message::format_background_task_stalled_markdown(&task);
    let percent = app
        .background_task_rows_ref()
        .iter()
        .find(|row| row.task_id == task.task_id)
        .and_then(|row| row.percent);
    app.upsert_running_background_task(
        task.task_id.clone(),
        crate::message::background_task_display_label(
            &task.tool_name,
            task.display_name.as_deref(),
        ),
        percent,
    );
    let label = crate::message::background_task_display_label(
        &task.tool_name,
        task.display_name.as_deref(),
    );
    app.set_status_notice(if task.elapsed_review {
        format!(
            "Background task review · {label} · running {:.0}s",
            task.running_secs
        )
    } else {
        format!(
            "Background task stalled · {label} · no output for {}s",
            task.stall_wake_seconds
        )
    });

    if !app.is_processing {
        app.push_display_message(DisplayMessage::background_task(notification.clone()));
        app.add_provider_message(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: notification.clone(),
                cache_control: None,
            }]
            .into(),
            timestamp: Some(chrono::Utc::now()),
            tool_duration_ms: None,
        });
        app.session.add_message_with_display_role(
            Role::User,
            vec![ContentBlock::Text {
                text: notification,
                cache_control: None,
            }],
            Some(StoredDisplayRole::BackgroundTask),
        );
        let _ = app.session.save();

        if task.wake && !app.cloud_handoff_blocks_work() {
            app.pending_turn = true;
            app.is_processing = true;
            app.status = ProcessingStatus::Sending;
            if app.processing_started.is_none() {
                app.processing_started = Some(std::time::Instant::now());
            }
            app.visible_turn_started = Some(std::time::Instant::now());
        }
    }
}

fn handle_background_task_progress(app: &mut App, event: BackgroundTaskProgressEvent) {
    if event.session_id != app.session.id {
        return;
    }

    let label = crate::message::background_task_display_label(
        &event.tool_name,
        event.display_name.as_deref(),
    );
    app.upsert_running_background_task(event.task_id.clone(), label, event.progress.percent);

    let notice = format!(
        "Background task · {} · {}",
        crate::message::background_task_display_label(
            &event.tool_name,
            event.display_name.as_deref()
        ),
        crate::background::format_progress_summary(&event.progress)
    );
    maybe_set_background_progress_notice(app, notice);
}

fn maybe_set_background_progress_notice(app: &mut App, notice: String) {
    let now = Instant::now();
    if let Some((current, at)) = app.status_notice.as_ref() {
        let age = now.saturating_duration_since(*at);
        if current == &notice && age < BACKGROUND_PROGRESS_IDENTICAL_NOTICE_TTL {
            return;
        }
        if current.starts_with("Background task ·") && age < BACKGROUND_PROGRESS_NOTICE_MIN_INTERVAL
        {
            return;
        }
    }

    app.set_status_notice(notice);
}

fn handle_input_shell_completed(app: &mut App, shell: InputShellCompleted) {
    if shell.session_id != app.session.id {
        return;
    }

    app.push_display_message(DisplayMessage::system(
        crate::message::format_input_shell_result_markdown(&shell.result),
    ));
    app.set_status_notice(crate::message::input_shell_status_notice(&shell.result));
}

pub(super) fn finish_turn(app: &mut App) {
    app.remember_terminal_title_work();
    let turn_duration_secs = app.display_turn_duration_secs();
    app.token_accounting.total_input_tokens += app.streaming.streaming_input_tokens;
    app.token_accounting.total_output_tokens += app.streaming.streaming_output_tokens;
    app.update_cost_impl();
    app.is_processing = false;
    app.status = ProcessingStatus::Idle;
    app.stream_message_ended = false;
    app.processing_started = None;
    app.interleave_message = None;
    app.pending_soft_interrupts.clear();
    app.pending_soft_interrupt_requests.clear();
    app.thought_line_inserted = false;
    app.thinking_prefix_emitted = false;
    app.thinking_buffer.clear();
    app.note_runtime_memory_event_force("turn_completed", "local_turn_finished");
    let followup_scheduled = app.local_usage_limit_resume_attempts == 0
        && app.schedule_turn_end_followups_after_response(
            app.last_stream_error.is_none() && app.streaming.response_output.has_final_response(),
        );
    if !followup_scheduled {
        app.clear_visible_turn_started();
        if !app.pending_queued_dispatch && app.queued_messages.is_empty() {
            app.maybe_notify_turn_complete(turn_duration_secs);
        }
    }
    let _ = super::commands::maybe_begin_pending_local_transfer(app);
}

#[cfg(test)]
mod background_delivery_tests {
    use super::*;

    #[test]
    fn completion_during_turn_is_queued_for_next_turn_and_delivered_once() {
        let mut app = super::super::tests::create_test_app();
        app.is_processing = true;
        let before = app.session.messages.len();
        let task = BackgroundTaskCompleted {
            task_id: "bg-midturn".to_string(),
            tool_name: "bash".to_string(),
            display_name: None,
            session_id: app.session.id.clone(),
            status: crate::bus::BackgroundTaskStatus::Completed,
            exit_code: Some(0),
            output_preview: "done\n".to_string(),
            output_file: std::env::temp_dir().join("bg-midturn.output"),
            duration_secs: 1.0,
            notify: true,
            wake: true,
        };

        handle_bus_event(
            &mut app,
            Ok(BusEvent::BackgroundTaskCompleted(task.clone())),
        );

        assert_eq!(app.hidden_queued_system_messages.len(), 1);
        assert!(app.hidden_queued_system_messages[0].contains("bg-midturn"));
        assert_eq!(app.session.messages.len(), before, "no mid-turn injection");

        // The main loop's receiver sees the same event after the turn ends.
        app.is_processing = false;
        handle_bus_event(&mut app, Ok(BusEvent::BackgroundTaskCompleted(task)));
        assert_eq!(app.session.messages.len(), before);
        assert_eq!(app.hidden_queued_system_messages.len(), 1);
        assert!(!app.pending_turn);
    }

    #[test]
    fn passive_completion_does_not_block_a_later_waking_republish() {
        let mut app = super::super::tests::create_test_app();
        let before = app.session.messages.len();
        let mut task = BackgroundTaskCompleted {
            task_id: "bg-held".to_string(),
            tool_name: "bash".to_string(),
            display_name: None,
            session_id: app.session.id.clone(),
            status: crate::bus::BackgroundTaskStatus::Completed,
            exit_code: Some(0),
            output_preview: "done\n".to_string(),
            output_file: std::env::temp_dir().join("bg-held.output"),
            duration_secs: 1.0,
            notify: true,
            wake: false,
        };
        handle_bus_event(
            &mut app,
            Ok(BusEvent::BackgroundTaskCompleted(task.clone())),
        );
        assert_eq!(app.session.messages.len(), before);

        task.wake = true;
        handle_bus_event(
            &mut app,
            Ok(BusEvent::BackgroundTaskCompleted(task.clone())),
        );
        assert_eq!(app.session.messages.len(), before + 1, "delivered once");
        assert!(app.pending_turn);
        handle_bus_event(&mut app, Ok(BusEvent::BackgroundTaskCompleted(task)));
        assert_eq!(app.session.messages.len(), before + 1, "not twice");
    }

    #[test]
    fn idle_completion_that_must_not_wake_is_shown_but_kept_out_of_history() {
        let mut app = super::super::tests::create_test_app();
        let before = app.session.messages.len();
        let task = BackgroundTaskCompleted {
            task_id: "bg-stopped".to_string(),
            tool_name: "bash".to_string(),
            display_name: None,
            session_id: app.session.id.clone(),
            status: crate::bus::BackgroundTaskStatus::Failed,
            exit_code: None,
            output_preview: "Cancelled by user".to_string(),
            output_file: std::env::temp_dir().join("bg-stopped.output"),
            duration_secs: 1.0,
            notify: true,
            wake: false,
        };

        handle_bus_event(&mut app, Ok(BusEvent::BackgroundTaskCompleted(task)));

        assert_eq!(app.session.messages.len(), before, "no model history write");
        assert!(!app.pending_turn);
        assert!(
            app.display_messages()
                .iter()
                .any(|message| message.content.contains("bg-stopped")),
            "the user still sees the completion"
        );
    }
}
