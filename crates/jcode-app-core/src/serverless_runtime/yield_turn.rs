use super::*;

/// Only an explicitly negotiated gateway turn may cross an upgrade boundary.
/// No host credentials, transports or active tool futures are serialized.
pub(crate) async fn yield_after_tools(agent: &Agent) -> bool {
    use jcode_serverless::gateway::handoff;
    if !handoff::requested() || todo_events::armed() {
        return false;
    }
    let session = agent.session_for_history();
    let Ok(Some(origin)) =
        TURN_HUB.try_with(|(hub, origin)| origin.clone().filter(|_| hub.can_move(&session.id)))
    else {
        return false;
    };
    if remote_exec::mobile_device::defer_owner_handoff(&session.id)
        || remote_exec::selected_worker_usage(&session.id, Some(&origin))
            .await
            .1
            != Some(true)
        || crate::background::global()
            .has_live_session_tasks(&session.id)
            .await
        || !agent
            .soft_interrupt_queue()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    {
        return false;
    }
    // Use the same typed session format as local reload, including compaction,
    // message IDs, tool results and input turn identity. Round-trip before yielding.
    let Ok(raw) = serde_json::to_string(session) else {
        return false;
    };
    if raw.len() > 64 * 1024 * 1024 || serde_json::from_str::<Session>(&raw).is_err() {
        return false;
    }
    handoff::yield_state(serde_json::Value::String(raw))
}
