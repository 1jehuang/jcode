use super::*;
use std::pin::Pin;

async fn peer_wake_allowed(
    session_id: &str,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> bool {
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
        if peer_wake_allowed(&event.session_id, &swarm.members).await
            && let Some(agent) = super::super::worker_revive::live_or_revived_agent(
                &event.session_id,
                sessions,
                &swarm.members,
            )
            .await
        {
            run_pending_peer_messages(&event.session_id, agent, swarm).await;
        }
    } else {
        crate::logging::warn(&format!(
            "Could not queue MCP peer message for {}",
            event.session_id
        ));
    }
}

struct PendingPeer {
    queue: jcode_agent_runtime::SoftInterruptQueue,
    message: Option<jcode_agent_runtime::SoftInterruptMessage>,
}
impl Drop for PendingPeer {
    fn drop(&mut self) {
        if let Some(message) = self.message.take() {
            match self.queue.lock() {
                Ok(mut queue) => queue.insert(0, message),
                Err(error) => {
                    crate::logging::warn(&format!("Could not restore queued peer message: {error}"))
                }
            }
        }
    }
}

/// The boxed boundary breaks the cycle with the tracked turn's completion hook.
pub(in crate::server) fn run_pending_peer_messages<'a>(
    session_id: &'a str,
    agent: Arc<tokio::sync::Mutex<crate::agent::Agent>>,
    swarm: LiveTurnSwarmContext,
) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        if !peer_wake_allowed(session_id, &swarm.members).await {
            return;
        }
        let Some(agent) =
            super::super::live_turn::reserve_live_agent(session_id, agent, &swarm.members).await
        else {
            return;
        };
        let queue = agent.soft_interrupt_queue();
        let pending = {
            let Ok(mut queue) = queue.lock() else { return };
            let Some(index) = queue
                .iter()
                .position(|message| message.source == SoftInterruptSource::PeerMessage)
            else {
                return;
            };
            queue.remove(index)
        };
        let content = pending.content.clone();
        let mut pending = PendingPeer {
            queue,
            message: Some(pending),
        };
        let terminal_env = agent.registry().client_terminal_env();
        let started = crate::hooks::with_client_terminal_env(
            terminal_env,
            super::super::live_turn::spawn_tracked_live_turn(
                session_id,
                agent,
                content,
                None,
                Some(crate::session::StoredDisplayRole::System),
                None,
                swarm,
            ),
        )
        .await;
        if started {
            pending.message = None;
        }
    })
}
