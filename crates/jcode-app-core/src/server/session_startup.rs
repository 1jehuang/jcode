//! Persist new execution sessions and classify interrupted turns on restore.
use crate::agent::Agent;
use crate::message::ContentBlock;
use crate::server::{ReloadPhase, runtime_upgrade};
use anyhow::Result;
use std::time::Duration;

const RELOAD_RESTORE_MARKER_MAX_AGE: Duration = Duration::from_secs(60);

/// An idle execution container can disappear before the first prompt. Commit
/// the root and its working directory before the phone learns its session ID.
pub(in crate::server) fn persist_new_execution_session(agent: &mut Agent) -> Result<()> {
    if crate::serverless_client::mobile_execution() {
        crate::server::run_blocking_io(|| agent.persist_session_now())?;
    }
    Ok(())
}

/// A failed live turn ends with a display-only error, not a provider message.
/// An idle reload must not treat that user row as permission to try again,
/// including after a later system notice acknowledging an account change.
pub(in crate::server) fn failed_user_tail(session: &crate::session::Session) -> bool {
    let Some(message) = session.messages.last() else {
        return false;
    };
    if message.role != crate::message::Role::User || message.has_context_display_role() {
        return false;
    }
    let Some(sent) = message.timestamp else {
        return false;
    };
    // Tool results also have the user role. A plain tool tail can need a
    // continuation, but not when the gateway explicitly stopped after work.
    let tool_tail = message
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolResult { .. }));
    session.replay_events.iter().rev().any(|event| {
        event.timestamp >= sent
            && matches!(&event.kind,
                crate::session::StoredReplayEventKind::DisplayMessage { role, title: None, content }
                    if role == "error" && (!tool_tail || crate::network_retry::committed_hosted_quota_error(content)))
    })
}

pub(in crate::server) fn pending_at_reload(id: &str, session: &crate::session::Session) -> bool {
    let Some(m) = session.messages.last() else {
        return false;
    };
    match m.role {
        crate::message::Role::User => {
            if m.has_context_display_role() || runtime_upgrade::checkpointed_user_tail(id, m) {
                return false;
            }
            // Older relays saved the input but not the quota rejection. An
            // Active snapshot alone is not evidence of interrupted work, nor
            // is the shared runtime marker of a different running daemon.
            !crate::mobile_sync::pinned_hosted_subscription(session)
                || crate::server::recent_reload_state(RELOAD_RESTORE_MARKER_MAX_AGE).is_some_and(
                    |state| {
                        state.pid == std::process::id()
                            && matches!(
                                state.phase,
                                ReloadPhase::Starting | ReloadPhase::SocketReady
                            )
                    },
                )
        }
        // A tool request at the tail never persisted its result.
        crate::message::Role::Assistant => m
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse { .. })),
    }
}

pub(in crate::server) fn session_was_interrupted_by_reload(agent: &Agent) -> bool {
    let messages = agent.messages();
    let Some(last) = messages.last() else {
        return false;
    };

    last.content.iter().any(|block| match block {
        ContentBlock::Text { text, .. } => {
            text.ends_with("[generation interrupted - server reloading]")
        }
        ContentBlock::ToolResult {
            content, is_error, ..
        } => {
            content == "Reload initiated. Process restarting..."
                || (is_error.unwrap_or(false)
                    && (content.contains("interrupted by server reload")
                        || content.contains("Skipped - server reloading")))
        }
        _ => false,
    })
}

pub(in crate::server) fn restored_session_was_interrupted(
    session_id: &str,
    previous_status: &crate::session::SessionStatus,
    agent: &Agent,
) -> bool {
    if failed_user_tail(agent.session_for_history()) {
        return false;
    }
    let last_is_reload_interrupted = session_was_interrupted_by_reload(agent);
    let pending_turn = pending_at_reload(session_id, agent.session_for_history());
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
