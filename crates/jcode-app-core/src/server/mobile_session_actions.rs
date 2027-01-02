//! Explicit phone actions create user sessions, not debug sessions, swarm
//! workers, windows, or turns. All paths and fork state come from this daemon.

use super::{BoxFuture, DaemonSessions, LocalSessionActions, context};
use crate::agent::Agent;
use crate::mobile_runner::{
    FreshSession, LiveSession, LocalSessionAction, MAX_REPORTED_SESSIONS, local_commands_enabled,
};
use crate::server::{
    client_actions, get_shared_mcp_pool, headless, run_blocking_io, session_manager,
};
use crate::session::{Session, SessionStatus, StoredDisplayRole};
use crate::tool::Registry;
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use std::sync::Arc;

impl LocalSessionActions for DaemonSessions {
    fn create<'a>(
        &'a self,
        source: &'a str,
        action: LocalSessionAction,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            // The user may have opted out while the claim was in flight.
            ensure!(local_commands_enabled(), "phone commands are disabled");
            let live = self.live().await;
            ensure!(
                live.iter().any(|s| s.session_id == source),
                "that session is no longer live"
            );
            // Never acknowledge a session that would disappear under the
            // heartbeat's busy-first cap before the phone can message it.
            ensure!(
                live.len() < MAX_REPORTED_SESSIONS,
                "too many open sessions on this computer"
            );
            self.create_idle_session(source, action)
                .await
                .map_err(|error| {
                    // Storage and provider errors may include private local paths.
                    // Keep diagnostics on the computer, not in the receipt.
                    crate::logging::warn(&format!("Could not create phone session: {error:#}"));
                    anyhow::anyhow!("could not create a session on this computer")
                })
        })
    }

    fn fresh_session<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
    ) -> BoxFuture<'a, Option<FreshSession>> {
        Box::pin(async move {
            // Probe only this newly published owner, never the source or the
            // whole inventory. The ordinary bounded probe can fail or time out.
            let owner = {
                let Ok(agents) = self.sessions.try_read() else {
                    return None;
                };
                agents.get(id)?.clone()
            };
            let child = LiveSession {
                session_id: id.to_owned(),
                busy: false,
            };
            let context = context::collect(self, &[child], machine).await.remove(id)?;
            run_blocking_io(|| {
                let Ok(agent) = owner.try_lock() else {
                    return None;
                };
                let session = agent.session_for_split();
                let cwd = agent.working_dir()?;
                // persist_session_now precedes register_headless_session. Only
                // the immutable, hidden startup context may be present. Do not
                // reload, clone or project a transcript to check for a turn.
                if session.id != id
                    || !session.created_from_phone
                    || session.is_debug
                    || session.parent_id.is_some()
                    || session.status != SessionStatus::Active
                    || session.migration_epoch != 0
                    || session.messages.len() != 1
                    || session.messages[0].display_role != Some(StoredDisplayRole::System)
                    || !session.has_session_context_message()
                    || !agent
                        .soft_interrupt_queue()
                        .try_lock()
                        .is_ok_and(|queue| queue.is_empty())
                    || agent.session_lease_blocked()
                    || session_manager::another_daemon_owns_session(id)
                    || !crate::session::session_path(id).is_ok_and(|path| path.is_file())
                {
                    return None;
                }
                // The registry is a superset of the live report. If it grew
                // beyond the cap during setup, defer to the next real claim
                // instead of rescanning every agent and its lease here.
                let (Ok(agents), Ok(members)) =
                    (self.sessions.try_read(), self.swarm.members.try_read())
                else {
                    return None;
                };
                let member = members.get(id)?;
                if agents.len() > MAX_REPORTED_SESSIONS
                    || !Arc::ptr_eq(agents.get(id)?, &owner)
                    || member.session_id != id
                    || !member.is_headless
                    || member.status != "ready"
                    || member.working_dir.as_deref()?.to_str()? != cwd
                {
                    return None;
                }
                Some(FreshSession {
                    cwd: cwd.to_owned(),
                    context,
                })
            })
        })
    }
}

fn check_source(session: &Session, id: &str) -> Result<()> {
    ensure!(
        session.id == id && !session.is_debug && session.migration_lease_block().is_none(),
        "source is not a runnable local user session"
    );
    Ok(())
}

impl DaemonSessions {
    async fn create_idle_session(&self, id: &str, action: LocalSessionAction) -> Result<String> {
        let _activity = crate::runtime_activity::global().try_enter_session(id)?;
        ensure!(
            !session_manager::another_daemon_owns_session(id),
            "source owner changed"
        );
        let owner = self
            .sessions
            .read()
            .await
            .get(id)
            .cloned()
            .context("source closed")?;
        let member_dir = self
            .swarm
            .members
            .read()
            .await
            .get(id)
            .context("source detached")?
            .working_dir
            .clone();
        // A running turn holds the agent lock. Do not interrupt it or wait
        // for completion. Fork only the saved transcript, even when idle.
        let (dir, parent, epoch) = run_blocking_io(|| -> Result<_> {
            let (live_dir, live_epoch) = if let Ok(agent) = owner.try_lock() {
                let session = agent.session_for_split();
                check_source(session, id)?;
                (
                    agent.working_dir().map(PathBuf::from),
                    Some(session.migration_epoch),
                )
            } else {
                (None, None)
            };
            let saved = match action {
                LocalSessionAction::Fork => Some(Session::load(id)?),
                _ if live_epoch.is_none() => Some(Session::load_startup_stub(id)?),
                _ => None,
            };
            let epoch = if let Some(session) = &saved {
                check_source(session, id)?;
                session.migration_epoch
            } else {
                live_epoch.context("source unavailable")?
            };
            let cwd = live_dir
                .or(member_dir)
                .or_else(|| saved.as_ref()?.working_dir.as_deref().map(PathBuf::from));
            let dir = match action {
                LocalSessionAction::Home => jcode_env::home_dir().context("home unavailable")?,
                LocalSessionAction::Repo | LocalSessionAction::Fork => {
                    let cwd = cwd.context("source directory unavailable")?;
                    ensure!(
                        cwd.is_absolute() && cwd.is_dir(),
                        "invalid source directory"
                    );
                    if action == LocalSessionAction::Repo {
                        context::repo_root(&cwd).unwrap_or(&cwd).to_owned()
                    } else {
                        cwd
                    }
                }
            };
            ensure!(dir.is_absolute() && dir.is_dir(), "directory unavailable");
            Ok((
                dir,
                saved.filter(|_| action == LocalSessionAction::Fork),
                epoch,
            ))
        })?;

        let provider = if parent.is_some() {
            self.provider.fork()
        } else {
            self.provider.fork_for_new_session()
        };
        let registry = Registry::new(provider.clone()).await;
        if parent.as_ref().is_some_and(|s| s.is_canary) {
            registry.register_selfdev_tools().await;
        }
        let pool = get_shared_mcp_pool(&self.mcp_pool).await;
        registry
            .register_mcp_tools_for_dir(
                None,
                Some(pool),
                Some("headless".into()),
                Some(dir.clone()),
            )
            .await;

        // Recheck the exact live owner after asynchronous setup. Never revive
        // a closed source from disk or take ownership from another daemon.
        let same_owner = self
            .sessions
            .read()
            .await
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(&owner, current));
        ensure!(
            same_owner
                && self.member_state(id).await.is_some()
                && !session_manager::another_daemon_owns_session(id)
                && crate::storage::session_lease_block(id, epoch).is_none()
                && local_commands_enabled(),
            "source no longer available"
        );
        let agent = run_blocking_io(|| -> Result<_> {
            let cwd = dir.to_str().context("non-Unicode directory")?;
            let session = if let Some(parent) = parent {
                client_actions::fork_mobile_session(&parent, cwd)?
            } else {
                let mut session = Session::create(None, None);
                session.created_from_phone = true;
                session.working_dir = Some(cwd.to_owned());
                session
            };
            let mut agent = Agent::new_with_session(provider, registry, session, None);
            agent.set_memory_enabled(crate::config::config().features.memory);
            agent.persist_session_now()?;
            Ok(agent)
        })?;
        let new_id = agent.session_id().to_owned();
        headless::register_headless_session(
            &self.sessions,
            &self.swarm.members,
            &self.swarm.swarms_by_id,
            &self.soft_interrupt_queues,
            agent,
            Some(dir),
            None,
        )
        .await?;
        Ok(new_id)
    }
}
