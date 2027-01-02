use super::{Agent, Arc, Mutex, Provider, SessionAgents, SessionControlHandle};

/// Only a live, idle attachment may use a focus report to warm a hosted connection.
pub(super) fn idle_hosted_provider(
    session_id: &str,
    control: &SessionControlHandle,
    sessions: &SessionAgents,
    agent: &Arc<Mutex<Agent>>,
) -> Option<Arc<dyn Provider>> {
    if control.session_id != session_id {
        return None;
    }
    let provider = control.provider_handle()?;
    if provider.name() != "serverless" || !provider.owns_agent_loop() {
        return None;
    }
    // A detached client may still hold an agent, and a different attachment
    // may own the turn. Skip a contended registry rather than delaying input.
    let Ok(live) = sessions.try_read() else {
        return None;
    };
    if !Arc::ptr_eq(live.get(session_id)?, agent)
        || sessions.turn_observer(session_id)?.snapshot().1.is_some()
    {
        return None;
    }
    Some(provider)
}
