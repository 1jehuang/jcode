//! Mobile closes are a short-lived request to a particular set of local views,
//! never a session lifecycle command. No PID, title, layout or raw connection
//! ID leaves this process, and a disconnect/reconnect invalidates the request.
use super::{DaemonSessions, LiveSession, SwarmMember};
use crate::agent::TurnObserver;
use crate::protocol::ServerEvent;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

struct View {
    session: String,
    nonce: Uuid,
}

#[derive(Default)]
pub(in crate::server) struct Views(Mutex<HashMap<String, View>>);

pub(in crate::server) struct Attachment<'a> {
    views: &'a Views,
    connection: &'a str,
}

impl Drop for Attachment<'_> {
    fn drop(&mut self) {
        if let Ok(mut views) = self.views.0.lock() {
            views.remove(self.connection);
        }
    }
}

impl Views {
    pub(in crate::server) fn attach<'a>(
        &'a self,
        connection: &'a str,
        session: &str,
        name: &str,
    ) -> Option<Attachment<'a>> {
        let mut parts = name.split('/');
        if !matches!(parts.next(), Some("jcode-tui" | "jcode-desktop-panel"))
            || !parts.clone().any(|part| part == "mobile_session_close_v1")
            || parts.any(|part| part == "global-events")
        {
            return None;
        }
        let Ok(mut views) = self.0.lock() else {
            crate::logging::warn("Cannot register a mobile view: view registry poisoned");
            return None;
        };
        views.insert(
            connection.into(),
            View {
                session: session.into(),
                nonce: Uuid::new_v4(),
            },
        );
        Some(Attachment {
            views: self,
            connection,
        })
    }
}

struct Targets<'a> {
    token: String,
    receivers: Vec<&'a UnboundedSender<ServerEvent>>,
}

fn targets<'a>(
    views: &HashMap<String, View>,
    id: &str,
    member: &'a SwarmMember,
    turn: &TurnObserver,
) -> Option<Targets<'a>> {
    if member.session_id != id
        || member.is_headless
        || !matches!(
            member.status.as_str(),
            "ready" | "idle" | "completed" | "failed"
        )
    {
        return None;
    }
    let (latest, active) = turn.snapshot();
    if active.is_some() {
        return None;
    }
    let mut attached: Vec<_> = member
        .event_txs
        .iter()
        .filter_map(|(connection, tx)| {
            let view = views.get(connection)?;
            (view.session == id && !tx.is_closed()).then_some((view.nonce, tx))
        })
        .collect();
    if attached.is_empty() {
        return None;
    }
    // Stable across polls, different even if a complete turn or an entire
    // window replacement happened between consecutive presence snapshots.
    attached.sort_unstable_by_key(|(nonce, _)| *nonce);
    let mut hash = Sha256::new();
    hash.update(turn.runtime_generation());
    hash.update(latest.to_le_bytes());
    for (nonce, _) in &attached {
        hash.update(nonce.as_bytes());
    }
    let token = format!("{:x}", hash.finalize())[..32].to_owned();
    Some(Targets {
        token,
        receivers: attached.into_iter().map(|(_, tx)| tx).collect(),
    })
}

impl DaemonSessions {
    pub(super) fn view_generations(&self, sessions: &[LiveSession]) -> HashMap<String, String> {
        let (Ok(members), Ok(views)) = (
            self.swarm.members.try_read(),
            self.sessions.mobile_views.0.try_lock(),
        ) else {
            return HashMap::new();
        };
        if views.is_empty() {
            return HashMap::new();
        }
        sessions
            .iter()
            .filter(|s| !s.busy)
            .filter_map(|s| {
                let id = &s.session_id;
                let turn = self.sessions.turn_observer(id)?;
                let group = targets(&views, id, members.get(id)?, &turn)?;
                Some((id.clone(), group.token))
            })
            .collect()
    }

    pub(super) fn request_view_close(
        &self,
        id: &str,
        token: &str,
        expires_at_ms: u64,
    ) -> Result<()> {
        let _activity = crate::runtime_activity::global().try_enter_session(id)?;
        ensure!(
            crate::mobile_runner::local_commands_enabled()
                && !crate::server::session_manager::another_daemon_owns_session(id),
            "session owner changed"
        );
        // Never wait for work to finish and close a now-idle window. Keep the
        // current owner, its queue and the exact attachment set pinned through
        // the nonblocking sends, not over a network round trip.
        let agents = self.sessions.try_read()?;
        let owner = agents.get(id).context("session closed")?.try_lock()?;
        let queue = owner.soft_interrupt_queue();
        let queued = queue
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session queue busy"))?;
        ensure!(
            owner.session_id() == id
                && !owner.session_lease_blocked()
                && queued.is_empty()
                && !crate::turn_cancel_registry::has_active_turn(id),
            "session busy or changed"
        );
        let members = self.swarm.members.try_read()?;
        let member = members.get(id).context("session detached")?;
        let views = self
            .sessions
            .mobile_views
            .0
            .try_lock()
            .map_err(|_| anyhow::anyhow!("computer views changing"))?;
        let group = targets(&views, id, member, &owner.server_turn_observer())
            .context("no idle computer views")?;
        let now = chrono::Utc::now().timestamp_millis() as u64;
        ensure!(
            group.token == token && (1..=15_000).contains(&expires_at_ms.saturating_sub(now)),
            "expired or mismatched computer views"
        );
        let mut sent = false;
        for tx in group.receivers {
            sent |= tx
                .send(ServerEvent::MobileSessionCloseRequested {
                    session_id: id.into(),
                    expires_at_ms,
                })
                .is_ok();
        }
        ensure!(sent, "computer views already closed");
        Ok(())
    }
}
