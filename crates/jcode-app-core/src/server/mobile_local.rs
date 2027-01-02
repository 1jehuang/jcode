//! Lets the iOS app message sessions that are running in this daemon.
//!
//! `jcode_base::mobile_runner` owns the account API side (presence report,
//! claim, completion). This module is the daemon side: which sessions are
//! live, and how a phone message enters one. A message is handled like a
//! prompt typed in the session's own window: it starts a turn when the
//! session is idle and is queued behind the current turn when it is busy.

use super::client_session::{idle_recovery, recovery_notice};
use super::live_turn::{
    LiveTurnError, LiveTurnInput, LiveTurnSwarmContext, idle_live_agent,
    spawn_tracked_live_turn_with_images,
};
use super::state::{fanout_live_client_event, queue_soft_interrupt_with_images_for_session};
use super::{SessionAgents, SessionInterruptQueues, SwarmMember};
use crate::agent::Agent;
use crate::mobile_runner::{
    LiveAccountUsage, LiveSession, LiveSessionContext, LocalSessionActions, LocalSessionHost,
};
use crate::protocol::ServerEvent;
use crate::serverless_client::continuity::Warning;
use anyhow::{Context, Result, ensure};
use jcode_agent_runtime::SoftInterruptSource;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedMutexGuard};

#[path = "mobile_session_actions.rs"]
mod actions;
#[path = "mobile_context.rs"]
mod context;
#[path = "mobile_views.rs"]
mod views;
pub(super) use context::mobile_session_info;
pub(super) use views::Views;

/// How long an idle-looking session may hold its agent lock (history load,
/// attach, save) before the message is queued instead of started.
const IDLE_START_WAIT: Duration = Duration::from_secs(4);
const IDLE_START_RETRY: Duration = Duration::from_millis(100);
const SESSION_CHANGED: &str = "Not sent. The session changed. Check this chat on your computer.";

// Legacy command IDs still receive the same delivery and completion. Never
// reinterpret a different spelling or arbitrary queue metadata as a receipt.
fn mobile_command_id(value: &str) -> Option<uuid::Uuid> {
    let Ok(id) = uuid::Uuid::try_parse(value) else {
        return None;
    };
    (id.get_variant() == uuid::Variant::RFC4122
        && id.get_version() == Some(uuid::Version::Random)
        && id.to_string() == value)
        .then_some(id)
}

#[test]
fn only_exact_lowercase_v4_mobile_command_ids_are_receipts() {
    let id = "3d39d64e-8db0-474b-8883-2c563d09624d";
    assert!(mobile_command_id(id).is_some());
    for invalid in [
        "cmd-1",
        "3D39D64E-8DB0-474B-8883-2C563D09624D",
        "3d39d64e8db0474b88832c563d09624d",
        "3d39d64e-8db0-574b-8883-2c563d09624d",
        "3d39d64e-8db0-474b-0883-2c563d09624d",
        "3d39d64e-8db0-474b-8883-2c563d09624d\r\n",
    ] {
        assert!(mobile_command_id(invalid).is_none());
    }
}

fn can_control_idle_session(member: &SwarmMember, session_id: &str) -> bool {
    member.session_id == session_id
        && matches!(member.status.as_str(), "ready" | "idle" | "failed")
        && (member.is_headless
            || !member.event_tx.is_closed()
            || member.event_txs.values().any(|tx| !tx.is_closed()))
        && crate::mobile_runner::local_commands_enabled()
}

pub(super) struct DaemonSessions {
    pub provider: Arc<dyn crate::provider::Provider>,
    pub mcp_pool: Arc<tokio::sync::OnceCell<Arc<crate::mcp::SharedMcpPool>>>,
    pub sessions: SessionAgents,
    pub soft_interrupt_queues: SessionInterruptQueues,
    pub swarm: LiveTurnSwarmContext,
}

impl DaemonSessions {
    /// `Some(busy)` when the session can be driven from this daemon.
    async fn member_state(&self, session_id: &str) -> Option<bool> {
        let members = self.swarm.members.read().await;
        let member = members.get(session_id)?;
        let drivable =
            member.is_headless || !member.event_txs.is_empty() || !member.event_tx.is_closed();
        drivable.then(|| member.status == "running")
    }

    fn enable_account_failover(&self, session_id: &str) -> Result<()> {
        let _activity = crate::runtime_activity::global().try_enter_session(session_id)?;
        // Unlike a prompt, consent must never wait behind a turn or revive a
        // session. Pin the published owner and member through the single save.
        let sessions = self.sessions.try_read()?;
        let owner = sessions.get(session_id).context("session closed")?;
        let mut agent = owner.try_lock()?;
        let _mutation = agent.claim_runtime_mutation()?;
        let members = self.swarm.members.try_read()?;
        let member = members.get(session_id).context("session detached")?;
        ensure!(
            agent.session_id() == session_id
                && can_control_idle_session(member, session_id)
                && !super::session_manager::another_daemon_owns_session(session_id),
            "session not available for account switching"
        );
        agent.enable_account_failover_from_phone()
    }

    async fn live(&self) -> Vec<LiveSession> {
        let agents: Vec<_> = self
            .sessions
            .read()
            .await
            .iter()
            .map(|(id, agent)| (id.clone(), Arc::clone(agent)))
            .collect();
        let mut live = Vec::with_capacity(agents.len());
        for (session_id, agent) in agents {
            // An idle migrated copy cannot accept turns on this computer.
            // A locked agent may be mid-turn, so never wait on that lock
            // just to publish presence.
            if agent
                .try_lock()
                .is_ok_and(|agent| agent.session_lease_blocked())
            {
                continue;
            }
            if let Some(busy) = self.member_state(&session_id).await {
                live.push(LiveSession { session_id, busy });
            }
        }
        live
    }

    /// A blocked hosted admission did not start a turn. Read the original
    /// receipt once, with no agent or registry lock held over the network.
    /// Only the exact failure of the pending submission permits fresh input.
    async fn verify_phone_input(
        &self,
        session: &str,
        agent: Arc<Mutex<Agent>>,
    ) -> Result<OwnedMutexGuard<Agent>, &'static str> {
        const CHECK: &str =
            "Not sent. Reopen this chat on your computer to check the previous serverless turn.";
        let _activity = crate::runtime_activity::global()
            .try_enter_session(session)
            .map_err(|_| SESSION_CHANGED)?;
        let mut reader = idle_recovery(&agent, session).map_err(|_| CHECK)?;
        let recovery = reader.as_mut().ok_or(CHECK)?;
        let Ok(Ok(check)) = tokio::time::timeout(Duration::from_secs(3), recovery.check()).await
        else {
            return Err(CHECK);
        };
        let mut owner = agent
            .clone()
            .try_lock_owned()
            .map_err(|_| SESSION_CHANGED)?;
        let outcome = {
            // Pin the same live owner through the local write. Recovery also
            // verifies the provider, on-disk cursor, lease and transcript.
            let sessions = self.sessions.try_read().map_err(|_| SESSION_CHANGED)?;
            let members = self.swarm.members.try_read().map_err(|_| SESSION_CHANGED)?;
            if !sessions
                .get(session)
                .is_some_and(|current| Arc::ptr_eq(current, &agent))
                || owner.session_id() != session
                || !members
                    .get(session)
                    .is_some_and(|m| can_control_idle_session(m, session))
            {
                return Err(SESSION_CHANGED);
            }
            super::run_blocking_io(|| owner.apply_serverless_check(recovery, check))
                .map_err(|_| CHECK)?
        };
        if outcome.pending_failed {
            reader.take();
            return Ok(owner);
        }
        drop(owner);
        let event = (outcome.changed || outcome.warning == Some(Warning::Unknown))
            .then(|| recovery_notice(session, recovery, &outcome));
        if !outcome.active {
            reader.take();
        }
        drop(reader);
        if let Some(event) = event {
            fanout_live_client_event(&self.swarm.members, session, event).await;
        }
        Err(if outcome.warning == Some(Warning::Unknown) {
            "Not sent. A tool may have run. Check its effects and follow the warning in this chat on your computer."
        } else if outcome.active {
            "Not sent. The previous serverless turn is still running. Check this chat on your computer."
        } else if outcome.changed {
            "Not sent. Review the recovered reply on your computer before sending again."
        } else {
            CHECK
        })
    }

    async fn deliver_message(
        &self,
        session_id: &str,
        text: &str,
        images: Vec<(String, String)>,
        inline_html: bool,
        mobile_command: Option<uuid::Uuid>,
    ) -> Result<()> {
        if text.trim() == "/model auto-account" {
            ensure!(images.is_empty(), "send this command without attachments");
            // Neither the command nor an underlying provider/storage error
            // belongs in the transcript or the phone's delivery receipt.
            return super::run_blocking_io(|| self.enable_account_failover(session_id)).map_err(
                |error| {
                    crate::logging::warn(&format!("Phone account switching refused: {error:#}"));
                    anyhow::anyhow!(
                        "Could not enable account switching. Wait for the session to be idle or check /model on the computer."
                    )
                },
            );
        }
        if !self.sessions.read().await.contains_key(session_id) {
            anyhow::bail!("that session is no longer running on this computer");
        }
        let start = |agent| {
            spawn_tracked_live_turn_with_images(
                session_id,
                agent,
                LiveTurnInput {
                    message: text.to_string(),
                    images: images.clone(),
                    inline_html,
                    mobile_command,
                    system_reminder: None,
                    display_role: None,
                    status_detail: None,
                },
                self.swarm.clone(),
            )
        };
        let deadline = tokio::time::Instant::now() + IDLE_START_WAIT;
        loop {
            let started = if let Some(agent) =
                idle_live_agent(session_id, &self.sessions, &self.swarm.members).await
            {
                match start(agent).await {
                    Ok(()) => true,
                    Err(LiveTurnError::Unavailable) => false,
                    Err(LiveTurnError::VerifyHosted(owner)) => {
                        // The first attempt never started. Never queue behind a
                        // missing receipt or let the busy loop repeat the GET.
                        let agent = self
                            .verify_phone_input(session_id, owner)
                            .await
                            .map_err(anyhow::Error::msg)?;
                        ensure!(start(agent).await.is_ok(), SESSION_CHANGED);
                        true
                    }
                }
            } else {
                false
            };
            if started {
                // Windows attached to the session only receive the turn's
                // stream, so show them the prompt that started it.
                fanout_live_client_event(
                    &self.swarm.members,
                    session_id,
                    ServerEvent::PeerUserMessage {
                        content: text.to_string(),
                    },
                )
                .await;
                return Ok(());
            }
            let Some(busy) = self.member_state(session_id).await else {
                anyhow::bail!("that session is no longer open on this computer");
            };
            // A running turn drains its queue. An idle session never would,
            // so wait out the brief lock instead of stranding the message.
            if busy || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(IDLE_START_RETRY).await;
        }
        if self.member_state(session_id).await != Some(true) {
            anyhow::bail!("that session cannot take a message right now; try again in a moment");
        }
        // A soft interrupt joins an already issued turn. Never change the
        // active issuer or leak this phone's opt-in to a later turn.
        match queue_soft_interrupt_with_images_for_session(
            session_id,
            text.to_string(),
            images,
            false,
            SoftInterruptSource::User,
            &self.soft_interrupt_queues,
            &self.sessions,
        )
        .await
        {
            super::state::QueueOutcome::Delivered | super::state::QueueOutcome::PersistedOnly => {
                Ok(())
            }
            super::state::QueueOutcome::NotFound => {
                anyhow::bail!("that session is busy and could not queue the message")
            }
        }
    }
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl LocalSessionHost for DaemonSessions {
    fn close_tokens(&self, sessions: &[LiveSession]) -> HashMap<String, String> {
        self.view_generations(sessions)
    }

    fn close_views(&self, session: &str, token: &str, expires_at_ms: u64) -> Result<()> {
        self.request_view_close(session, token, expires_at_ms)
    }

    fn session_actions(&self) -> Option<&dyn LocalSessionActions> {
        Some(self)
    }

    fn live_sessions(&self) -> BoxFuture<'_, Vec<LiveSession>> {
        Box::pin(self.live())
    }

    fn live_contexts<'a>(
        &'a self,
        sessions: &'a [LiveSession],
        machine: &'a str,
    ) -> BoxFuture<'a, HashMap<String, LiveSessionContext>> {
        Box::pin(context::collect(self, sessions, machine))
    }

    fn cached_account_usage(&self) -> LiveAccountUsage {
        super::account_usage::cached_mobile_usage()
    }

    fn deliver<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.deliver_message(session_id, text, Vec::new(), false, None))
    }

    fn deliver_prompt<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
        inline_html: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.deliver_message(session_id, text, images, inline_html, None))
    }

    fn deliver_claimed_prompt<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
        inline_html: bool,
        command_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.deliver_message(
            session_id,
            text,
            images,
            inline_html,
            mobile_command_id(command_id),
        ))
    }

    fn deliver_images<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.deliver_message(session_id, text, images, false, None))
    }
}

pub(super) fn spawn(host: DaemonSessions) {
    crate::mobile_runner::spawn_local_runner(Arc::new(host));
}
