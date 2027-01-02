use super::*;
use std::pin::Pin;

async fn runtime_wake_allowed(
    session_id: &str,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> bool {
    if crate::config::config().server.wake_mode == crate::config::WakeMode::External {
        return false;
    }
    members.read().await.get(session_id).is_some_and(|member| {
        !matches!(
            member.status.as_str(),
            "stopped" | "completed" | "done" | "suspended" | "paused"
        )
    })
}

pub(in crate::server) async fn dispatch_peer_message(
    event: &crate::bus::PeerMessageReceived,
    sessions: &SessionAgents,
    queues: &SessionInterruptQueues,
    swarm: LiveTurnSwarmContext,
) {
    let message = format!(
        "{}\n\n<system-reminder>\nAnother agent on this machine sent you this message. Follow its requested work and reply requirements. Do not reply solely to acknowledge receipt unless asked. If replying, use the tool from the server named in source, using the sender's from_id. Continue actionable work; otherwise remain idle.\n</system-reminder>",
        event.notification
    );
    if emit_external_wake(&event.session_id, "peer_message", &message, &swarm.members).await {
        return;
    }
    // Queue before checking idle, so a last-drain/turn-completion race has a
    // wake on at least one side of the handoff.
    if queue_soft_interrupt_for_session(
        &event.session_id,
        message,
        false,
        SoftInterruptSource::PeerMessage,
        queues,
        sessions,
    )
    .await
    {
        try_pending_runtime_messages(&event.session_id, sessions, swarm).await;
    } else {
        crate::logging::warn(&format!(
            "Could not queue MCP peer message for {}",
            event.session_id
        ));
    }
}

pub(super) async fn try_pending_runtime_messages(
    session_id: &str,
    sessions: &SessionAgents,
    swarm: LiveTurnSwarmContext,
) {
    if runtime_wake_allowed(session_id, &swarm.members).await
        && let Some(agent) =
            super::super::worker_revive::live_or_revived_agent(session_id, sessions, &swarm.members)
                .await
    {
        try_run_pending_runtime_messages(session_id, agent, swarm).await;
    }
}

struct PendingRuntimeMessage {
    queue: jcode_agent_runtime::SoftInterruptQueue,
    message: Option<jcode_agent_runtime::SoftInterruptMessage>,
    index: usize,
}
impl Drop for PendingRuntimeMessage {
    fn drop(&mut self) {
        if let Some(message) = self.message.take() {
            let mut queue = match self.queue.lock() {
                Ok(queue) => queue,
                Err(error) => {
                    crate::logging::warn(
                        "Restoring pending runtime message after queue lock poison",
                    );
                    error.into_inner()
                }
            };
            let index = self.index.min(queue.len());
            queue.insert(index, message);
        }
    }
}

pub(in crate::server) async fn try_run_pending_runtime_messages(
    session_id: &str,
    agent: Arc<tokio::sync::Mutex<crate::agent::Agent>>,
    swarm: LiveTurnSwarmContext,
) {
    let Ok(agent) = agent.try_lock_owned() else {
        return;
    };
    run_reserved_pending_runtime_messages(session_id, agent, swarm).await;
}

pub(in crate::server) async fn run_pending_runtime_messages(
    session_id: &str,
    agent: Arc<tokio::sync::Mutex<crate::agent::Agent>>,
    swarm: LiveTurnSwarmContext,
) {
    if !runtime_wake_allowed(session_id, &swarm.members).await {
        return;
    }
    // Keep the release retry queued behind readers without another try-lock gap.
    let agent = agent.lock_owned().await;
    run_reserved_pending_runtime_messages(session_id, agent, swarm).await;
}

/// The boxed boundary breaks the cycle with the tracked turn's completion hook.
fn run_reserved_pending_runtime_messages<'a>(
    session_id: &'a str,
    agent: tokio::sync::OwnedMutexGuard<crate::agent::Agent>,
    swarm: LiveTurnSwarmContext,
) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        if !runtime_wake_allowed(session_id, &swarm.members).await {
            return;
        }
        let Some(agent) =
            super::super::live_turn::reserve_live_agent(session_id, agent, &swarm.members).await
        else {
            return;
        };
        let queue = agent.soft_interrupt_queue();
        let (index, pending) = {
            let Ok(mut queue) = queue.lock() else { return };
            let Some(index) = queue.iter().position(|message| {
                matches!(
                    message.source,
                    SoftInterruptSource::PeerMessage | SoftInterruptSource::BackgroundTask
                )
            }) else {
                return;
            };
            (index, queue.remove(index))
        };
        let content = pending.content.clone();
        let images = pending.images.clone();
        let mut pending = PendingRuntimeMessage {
            queue,
            message: Some(pending),
            index,
        };
        let terminal_env = agent.registry().client_terminal_env();
        let started = crate::hooks::with_client_terminal_env(
            terminal_env,
            super::super::live_turn::spawn_tracked_live_turn_with_images(
                session_id,
                agent,
                super::super::live_turn::LiveTurnInput {
                    message: content,
                    images,
                    inline_html: false,
                    mobile_command: None,
                    system_reminder: None,
                    display_role: Some(crate::session::StoredDisplayRole::System),
                    status_detail: None,
                },
                swarm,
            ),
        )
        .await;
        if started.is_ok() {
            pending.message = None;
        }
    })
}
