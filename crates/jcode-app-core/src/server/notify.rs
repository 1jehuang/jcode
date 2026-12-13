//! Notify-session request handling for scheduled task delivery.
//!
//! A live consumer takes every interrupt (turn, swarm notification, or
//! queue). With none, the interrupt is only persisted to disk; answering
//! `Done` would let the task rot there unseen, so the handler answers
//! `Error` and the ambient runner resumes the dead session headlessly.

use super::super::state::{
    QueueOutcome, fanout_session_event, queue_soft_interrupt_with_images_for_session,
};
use super::super::{
    ClientConnectionInfo, SessionAgents, SessionInterruptQueues, SwarmEvent, SwarmMember,
};
use crate::protocol::{NotificationType, ServerEvent};
use jcode_agent_runtime::SoftInterruptSource;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast, mpsc};

pub(in crate::server) struct NotifySessionContext<'a> {
    pub sessions: &'a SessionAgents,
    pub soft_interrupt_queues: &'a SessionInterruptQueues,
    pub client_connections: &'a Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    pub swarm_members: &'a Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub swarms_by_id: &'a Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub event_history: &'a Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    pub event_counter: &'a Arc<std::sync::atomic::AtomicU64>,
    pub swarm_event_tx: &'a broadcast::Sender<SwarmEvent>,
    pub client_event_tx: &'a mpsc::UnboundedSender<ServerEvent>,
}

pub(in crate::server) async fn handle_notify_session(
    id: u64,
    session_id: String,
    message: String,
    ctx: NotifySessionContext<'_>,
) {
    let target_has_client = {
        let connections = ctx.client_connections.read().await;
        connections
            .values()
            .any(|connection| connection.session_id == session_id)
    };

    let ran_immediately = if target_has_client {
        super::super::live_turn::run_live_system_turn_if_idle(
            &session_id,
            &message,
            ctx.sessions,
            super::super::live_turn::LiveTurnSwarmContext::new(
                ctx.swarm_members,
                ctx.swarms_by_id,
                ctx.event_history,
                ctx.event_counter,
                ctx.swarm_event_tx,
            ),
        )
        .await
    } else {
        false
    };

    let notified = if ran_immediately {
        false
    } else {
        let members = ctx.swarm_members.read().await;
        if members.contains_key(&session_id) {
            drop(members);
            fanout_session_event(
                ctx.swarm_members,
                &session_id,
                ServerEvent::Notification {
                    from_session: "schedule".to_string(),
                    from_name: Some("scheduled task".to_string()),
                    notification_type: NotificationType::Message {
                        scope: Some("scheduled".to_string()),
                        channel: None,
                        tldr: None,
                    },
                    message: message.clone(),
                },
            )
            .await
                > 0
        } else {
            false
        }
    };

    // Delivered or notified means a live consumer took it. PersistedOnly is
    // disk-only: a reconnect backstop, not delivery, so it must not report
    // success or the scheduled task silently rots.
    let queued_interrupt = if ran_immediately {
        None
    } else {
        Some(
            queue_soft_interrupt_with_images_for_session(
                &session_id,
                message.clone(),
                Vec::new(),
                false,
                SoftInterruptSource::System,
                ctx.soft_interrupt_queues,
                ctx.sessions,
            )
            .await,
        )
    };
    let delivered = match queued_interrupt {
        None => true,
        Some(QueueOutcome::Delivered) => true,
        Some(QueueOutcome::PersistedOnly) => notified,
        Some(QueueOutcome::NotFound) => notified,
    };

    if ran_immediately || notified || delivered {
        if let Err(error) = ctx.client_event_tx.send(ServerEvent::Done { id }) {
            crate::logging::debug(&format!(
                "Scheduled task completion was not delivered: {error}"
            ));
        }
    } else {
        // Unknown sessions cannot be resumed; known-but-dead ones can, and
        // the runner picks its fallback from which message this is.
        let error_message = match queued_interrupt {
            Some(QueueOutcome::NotFound) => {
                format!("Session '{}' is not currently live", session_id)
            }
            _ => format!(
                "Session '{}' is not currently live and the message could not be persisted",
                session_id
            ),
        };
        if let Err(error) = ctx.client_event_tx.send(ServerEvent::Error {
            id,
            message: error_message,
            retry_after_secs: None,
        }) {
            crate::logging::debug(&format!(
                "Scheduled task failure was not delivered: {error}"
            ));
        }
    }
}
