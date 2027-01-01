use super::*;
use jcode_serverless::gateway::{handoff, upgrade::Stage};

/// Only a completed round can move. The workspace choice, credentials, live
/// futures and transport never become checkpoint content. Recheck on every
/// eligible round, including a dependency or interrupt that just settled.
pub(crate) async fn yield_after_tools(
    agent: &Agent,
    claimed: &std::collections::HashSet<String>,
) -> bool {
    if !handoff::requested() {
        return false;
    }
    if todo_events::armed() {
        return handoff::deferred(Stage::WaitingForTasks);
    }
    let session = agent.session_for_history();
    let Ok((hub, origin)) = TURN_HUB.try_with(|(h, origin)| (h.clone(), origin.clone())) else {
        return handoff::deferred(Stage::ConnectionBound);
    };
    if !hub.can_move(&session.id)
        || crate::background::global()
            .has_live_session_tasks(&session.id)
            .await
    {
        return handoff::deferred(Stage::WaitingForTasks);
    }
    if handoff::direct_mobile() {
        if origin.is_some() || !remote_exec::sandbox::mobile_checkpoint_ready(&session.id) {
            return handoff::deferred(Stage::WorkspaceBound);
        }
    } else if origin.is_none() {
        return handoff::deferred(Stage::ConnectionBound);
    } else if remote_exec::selected_worker_usage(&session.id, origin.as_deref())
        .await
        .1
        != Some(true)
    {
        return handoff::deferred(Stage::WorkspaceBound);
    }
    if remote_exec::mobile_device::defer_owner_handoff(&session.id)
        && !handoff::can_reverify_workspace()
    {
        return handoff::deferred(Stage::AuthorizationBound);
    }
    let Ok(raw) = serde_json::to_string(session) else {
        return handoff::deferred(Stage::StateTooLarge);
    };
    if raw.len() > 64 * 1024 * 1024 || serde_json::from_str::<Session>(&raw).is_err() {
        return handoff::deferred(Stage::StateTooLarge);
    }
    if agent.is_graceful_shutdown() {
        return false;
    }
    hub.at_checkpoint(&session.id, &agent.soft_interrupt_queue(), || {
        handoff::yield_with_claims(serde_json::Value::String(raw), claimed)
    })
}
