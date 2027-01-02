//! A mobile close request is a short-lived opportunity to detach this viewer,
//! not a command to stop the daemon's session or a request to retry when idle.
use super::{App, ProcessingStatus, RemoteConnection};

fn fresh(expires_at_ms: u64, now_ms: u64) -> bool {
    (1..=15_000).contains(&expires_at_ms.saturating_sub(now_ms))
}

pub(super) fn can_close(
    app: &App,
    remote: &RemoteConnection,
    session_id: &str,
    expires_at_ms: u64,
) -> bool {
    // A local daemon client is still a RemoteClient. Never use the launch
    // target or a locally restored session stub as proof of attachment.
    app.is_remote_client()
        && app.is_remote
        && !app.is_replay
        && !app.should_quit
        && !session_id.trim().is_empty()
        && app.remote_session_id.as_deref() == Some(session_id)
        && app.remote_startup_phase.is_none()
        && !app.remote_session_facts_provisional
        && remote.mobile_close_ready(session_id, &app.remote_client_instance_id)
        && !has_draft(app)
        && !has_work(app)
        && u64::try_from(chrono::Utc::now().timestamp_millis())
            .is_ok_and(|now| fresh(expires_at_ms, now))
}

// Hibernation can preserve a composer. A normal client exit cannot, even
// for whitespace, a reversible edit, or a held send from an earlier session.
fn has_draft(app: &App) -> bool {
    !app.input.is_empty()
        || !app.pasted_contents.is_empty()
        || app.prompt_history_search.is_some()
        || !app.pending_clipboard_pastes.is_empty()
        || !app.pending_images.is_empty()
        || !app.detached_images.is_empty()
        || app.stashed_input.is_some()
        || !app.hosted_drafts.is_empty()
        || app.reload_input_unclassified
        || app.history_draft.is_some()
        || app
            .input_undo_stack
            .iter()
            .any(|(text, _, _)| !text.is_empty())
        || app.prompt_history_search.is_some()
        || app.pending_account_input.is_some()
        || app.pending_ssh_remote_name.is_some()
        || app.inline_interactive_state.is_some()
        || app.session_picker_overlay.is_some()
        || app.login_picker_overlay.is_some()
        || app.account_picker_overlay.is_some()
        || app.onboarding_flow_active()
        || app.usage_reset.has_pending_confirmation()
}

fn has_work(app: &App) -> bool {
    // Includes processing, streaming, queued dispatch, retries, staged
    // prompts, interrupts, background jobs, and unconfirmed session switches.
    app.hibernation_has_work()
        || !matches!(app.status, ProcessingStatus::Idle)
        || app.processing_started.is_some()
        || app.remote_turn_fence.active.is_some()
        || app.deferred_stream_done_identity.is_some()
        || app.remote_interrupt_ack_deadline.is_some()
        || app.remote_queue_retry_not_before.is_some()
        || app.soft_interrupt_recovery.is_some()
        || !app.sent_soft_interrupts.is_empty()
        || !app.pending_soft_interrupt_images.is_empty()
        || !app.interleave_images.is_empty()
        || !app.queued_images.is_empty()
        || !app.queued_command_attachments.is_empty()
        || app.pending_split_startup_message.is_some()
        || app.pending_startup_prompt_echo.is_some()
        || app.pending_fallback_offer.is_some()
        || app.pending_merge_offer.is_some()
        || app.local_resume.is_some()
        || app.reload_recovery_dispatch_pending
        || app.pending_improve_mode_session.is_some()
        || app.timed_loop.is_some()
        || app.overnight_auto_poke.is_some()
        || app.autoreview_after_current_turn
        || app.autojudge_after_current_turn
        || app.dictation_session.is_some()
        || crate::tui::jarvis::always_on()
        || app
            .jarvis_speech
            .as_ref()
            .is_some_and(|player| player.owns_audio_output())
        || app.workspace_client.has_pending_navigation()
        || app.pending_remote_rewind_notice.is_some()
        || app.background_client_action.is_some()
        || app.cloud_job.is_some()
        || app.cloud_handoff_blocks_work()
        || app.has_pending_cloud_recovery()
        || app.pending_initial_model_spec.is_some()
        || app.pending_reasoning_effort.is_some()
        || app.pending_agent_model_request_id.is_some()
        || app.pending_automatic_failover_route.is_some()
        || app.pending_automatic_failover_request_id.is_some()
        || app.pending_account_picker_action.is_some()
        || app.pending_account_switch_target.is_some()
        || app.hosted_input_block().is_some()
}

#[cfg(test)]
mod tests;
