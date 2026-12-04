//! Reload and active-turn signal bookkeeping for session changes.

use super::*;

pub(super) fn mark_remote_reload_started(request_id: &str) {
    crate::server::write_reload_state(
        request_id,
        jcode_build_meta::version(),
        crate::server::ReloadPhase::Starting,
        None,
    );
}

pub(super) async fn rename_shutdown_signal(
    shutdown_signals: &Arc<RwLock<HashMap<String, InterruptSignal>>>,
    old_session_id: &str,
    new_session_id: &str,
) {
    if old_session_id == new_session_id {
        return;
    }

    let mut signals = shutdown_signals.write().await;
    if let Some(signal) = signals.remove(old_session_id) {
        signals.insert(new_session_id.to_string(), signal);
    }
    drop(signals);
    rename_background_tool_signal(old_session_id, new_session_id);
    // In-flight turns are registered in the process-global cancel registry by
    // session id. Attaching to / resuming a session renames it underneath a
    // still-streaming turn, so the registration must follow, or a later Esc
    // finds no active-turn signal for the new id and the model keeps
    // generating (issue #732, regression of issue #428).
    crate::turn_cancel_registry::rename_active_turns(old_session_id, new_session_id);
}

pub(in crate::server) fn restored_session_was_interrupted(
    session_id: &str,
    previous_status: &crate::session::SessionStatus,
    agent: &Agent,
) -> bool {
    let last_is_user = agent.messages().last().is_some_and(|message| {
        message.role == crate::message::Role::User && !message.has_context_display_role()
    });
    let last_is_reload_interrupted = session_was_interrupted_by_reload(agent);
    let pending_turn = last_is_user
        || agent
            .messages()
            .last()
            .is_some_and(last_message_has_pending_tool);
    let closed_pending_turn_during_reload =
        matches!(previous_status, crate::session::SessionStatus::Closed)
            && pending_turn
            && crate::server::reload_marker_active(RELOAD_RESTORE_MARKER_MAX_AGE);

    if pending_turn && matches!(previous_status, crate::session::SessionStatus::Active) {
        crate::logging::info(&format!(
            "Session {} was Active with a pending user message or tool call - treating as interrupted",
            session_id
        ));
    }

    if last_is_reload_interrupted {
        crate::logging::info(&format!(
            "Session {} contains reload interruption markers - will auto-resume",
            session_id
        ));
    }

    if closed_pending_turn_during_reload {
        crate::logging::info(&format!(
            "Session {} was Closed with a pending user message or tool call during a recent reload - treating as interrupted",
            session_id
        ));
    }

    matches!(
        previous_status,
        crate::session::SessionStatus::Crashed { .. }
    ) || (matches!(previous_status, crate::session::SessionStatus::Active) && pending_turn)
        || last_is_reload_interrupted
        || closed_pending_turn_during_reload
}
