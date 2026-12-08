use super::*;

pub(super) fn prewarm_idle_agent(agent: &Arc<Mutex<Agent>>) -> bool {
    // Poll local preparation once, without holding the agent across a yield.
    // If a registry/provider lock would wait, abandon this optional attempt.
    // Only the provider's network task can outlive this call.
    let Ok(guard) = agent.try_lock() else {
        return false;
    };
    guard.prewarm_provider().now_or_never().is_some()
}

// Members registered `running` pre-turn (visible spawned children) stay
// `running` here, but the subscribe proves a connection, so drop the
// startup-queued marker the stuck sweep arms on.
pub(super) async fn clear_startup_queued_marker(
    client_session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let mut members = swarm_members.write().await;
    if let Some(member) = members.get_mut(client_session_id)
        && member.status == "running"
        && member.detail.as_deref() == Some("startup queued")
    {
        member.detail = None;
    }
}

pub(super) async fn subscribe_should_mark_ready(
    client_session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> bool {
    let members = swarm_members.read().await;
    members
        .get(client_session_id)
        .is_none_or(|member| member.status != "running")
}
