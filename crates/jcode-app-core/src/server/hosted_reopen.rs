//! Check a cold restore, idle reattach or witnessed follow-up. A live daemon
//! turn already has a receipt reader: never wait behind its agent lock, replace
//! its worker, or start a competing observer.
use super::*;
use crate::protocol::Request;
use crate::serverless_client::HOSTED_BUSY;
use crate::serverless_client::continuity::{
    Check, Outcome, RECEIPT_BUDGET, Recovery, RecoverySlot, StoppedSubmission,
    UNKNOWN_TOOL_OUTCOME, UNVERIFIED, Warning,
    notice::{CHECKING, IDLE, VERIFY, describe, pending},
};
use anyhow::Context;

type ReaderLease = tokio::sync::OwnedMutexGuard<Option<Recovery>>;

pub(in crate::server) fn idle_recovery(
    agent: &Arc<Mutex<Agent>>,
    session: &str,
) -> Result<ReaderLease, &'static str> {
    let owner = agent.try_lock().map_err(|_| UNVERIFIED)?;
    receipt_reader(&owner, session)
}

fn receipt_reader(owner: &Agent, session: &str) -> Result<ReaderLease, &'static str> {
    if owner.session_id() != session || owner.provider_handle().name() != "serverless" {
        return Err(UNVERIFIED);
    }
    let _lease = owner.claim_runtime_mutation().map_err(|_| UNVERIFIED)?;
    // Never wait for an observer while holding the agent. A poll may be
    // about to acquire that agent to publish its result. Between polls we
    // can use its reader instead of competing for our own process lock.
    if let Some(watch) = owner.hosted_watch.upgrade() {
        let reader = watch.try_lock_owned().map_err(|_| HOSTED_BUSY)?;
        if reader.as_ref().is_some_and(|r| r.observes(session)) {
            return Ok(reader);
        }
    }
    let recovery = super::super::run_blocking_io(|| {
        Recovery::open(owner.session_for_history(), owner.provider_handle().name())
    })
    .map_err(|_| UNVERIFIED)?
    .ok_or(UNVERIFIED)?;
    Arc::new(RecoverySlot::new(Some(recovery)))
        .try_lock_owned()
        .map_err(|_| UNVERIFIED)
}

// History is sent before the deferred restore checkpoint. That save holds the
// agent mutex but not a turn. Allow it to finish within the existing GET budget,
// never turning a witnessed keypress into a queue behind someone else's turn.
struct IdleWindow {
    runtime: crate::agent::TurnObserver,
    latest: u64,
    deadline: tokio::time::Instant,
}

impl IdleWindow {
    fn capture(sessions: &SessionAgents, session: &str) -> Result<Self, &'static str> {
        let runtime = sessions.turn_observer(session).ok_or(UNVERIFIED)?;
        let (latest, None) = runtime.snapshot() else {
            return Err(UNVERIFIED);
        };
        Ok(Self {
            runtime,
            latest,
            deadline: tokio::time::Instant::now() + RECEIPT_BUDGET,
        })
    }

    async fn owner<'a>(
        &self,
        sessions: &SessionAgents,
        session: &str,
        agent: &'a Mutex<Agent>,
    ) -> Result<tokio::sync::MutexGuard<'a, Agent>, &'static str> {
        if self.runtime.snapshot() != (self.latest, None) {
            return Err(UNVERIFIED);
        }
        let lock_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let owner = tokio::time::timeout_at(self.deadline.min(lock_deadline), agent.lock())
            .await
            .map_err(|_| HOSTED_BUSY)?;
        if tokio::time::Instant::now() >= self.deadline {
            return Err(HOSTED_BUSY);
        }
        let generation = self.runtime.runtime_generation();
        if owner.session_id() != session
            || owner.server_turn_observer().runtime_generation() != generation
            || self.runtime.snapshot() != (self.latest, None)
            || sessions
                .turn_observer(session)
                .is_none_or(|current| current.runtime_generation() != generation)
        {
            return Err(UNVERIFIED);
        }
        Ok(owner)
    }

    // A slow reopen can still be publishing its GET when the user acts on a
    // previously witnessed outcome. Wait only for our own reader, never for
    // another window's reservation. The observer needs the agent to finish.
    async fn reader(
        &self,
        sessions: &SessionAgents,
        session: &str,
        agent: &Mutex<Agent>,
    ) -> Result<ReaderLease, &'static str> {
        let watch = {
            let owner = self.owner(sessions, session, agent).await?;
            match receipt_reader(&owner, session) {
                Err(HOSTED_BUSY) => owner.hosted_watch.upgrade(),
                other => return other,
            }
        };
        if let Some(watch) = watch {
            let _idle = tokio::time::timeout_at(self.deadline, watch.lock())
                .await
                .map_err(|_| HOSTED_BUSY)?;
        }
        // The observer may have retired its reader or changed the cursor.
        // Revalidate ownership and obtain a fresh view, not its stale result.
        let owner = self.owner(sessions, session, agent).await?;
        receipt_reader(&owner, session)
    }
}

/// A pending turn can outlive either Stop or a lost stream. Keep the hosted
/// reservation, not the agent lock, from the GET through normal admission.
pub(in crate::server) struct PendingCheck(ReaderLease, Check, IdleWindow);

impl PendingCheck {
    pub(in crate::server) async fn prepare(
        request: &Request,
        processing: bool,
        stopped: &mut Option<StoppedSubmission>,
        session: &str,
        agent: &Arc<Mutex<Agent>>,
        sessions: &SessionAgents,
        swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    ) -> Result<Option<Box<Self>>, &'static str> {
        let (requested, content, images) = match request {
            Request::Message {
                reconcile_turn,
                no_reply: false,
                system_reminder: None,
                content,
                images,
                ..
            } if !processing => (reconcile_turn.as_deref(), content, images),
            Request::SoftInterrupt {
                content, images, ..
            } if !processing
                && stopped.is_some()
                && !crate::turn_cancel_registry::has_active_turn(session) =>
            {
                (None, content, images)
            }
            Request::Message {
                reconcile_turn: Some(_),
                ..
            } => return Err(UNVERIFIED),
            _ => return Ok(None),
        };
        if requested.is_none() && stopped.is_none() {
            return Ok(None);
        }
        if (content.trim().is_empty() && images.is_empty())
            || crate::todo::is_auto_poke_message(content)
        {
            return Err(UNVERIFIED);
        }
        let stopped = stopped.take();
        let idle = IdleWindow::capture(sessions, session)?;
        let reader = idle.reader(sessions, session, agent).await?;
        let recovery = reader.as_ref().ok_or(UNVERIFIED)?;
        let checked =
            tokio::time::timeout_at(idle.deadline, recovery.confirm_pending(requested, stopped))
                .await
                .unwrap_or(Err(pending::TIMEOUT));
        let reason = match checked {
            Ok(check) => return Ok(Some(Box::new(Self(reader, check, idle)))),
            Err(reason) => reason,
        };
        // Only fixed notices, never the grant, URL, payload or HTTP error chain.
        crate::logging::warn(&format!(
            "Hosted follow-up refused before admission request_id={}: {reason}",
            request.id()
        ));
        // The view already has History. Hand only its authenticated reader to
        // the normal delayed poller, never the refused input. A borrowed reader
        // is already being watched and must not start another polling loop.
        if matches!(reason, pending::ACTIVE | pending::REPLY)
            && let Ok(mut owner) = idle.owner(sessions, session, agent).await
            && let Ok(_lease) = owner.claim_runtime_mutation()
            && owner.provider_handle().name() == "serverless"
            && recovery.observes(session)
            && !Reopen::watching(&owner)
        {
            let watch = ReaderLease::mutex(&reader);
            owner.hosted_watch = Arc::downgrade(watch);
            Reopen::spawn_watch(Arc::clone(watch), session, agent, sessions, swarm_members);
        }
        Err(reason)
    }

    /// Called under the same agent lock as claim_server_turn. Only the exact
    /// failure releases input. The TUI reads any challenge from its local file.
    pub(in crate::server) async fn apply<'a>(
        self,
        agent: &'a Mutex<Agent>,
        sessions: &SessionAgents,
        session: &str,
    ) -> Result<tokio::sync::MutexGuard<'a, Agent>> {
        let Self(mut reader, check, idle) = self;
        let mut owner = idle
            .owner(sessions, session, agent)
            .await
            .map_err(anyhow::Error::msg)?;
        let recovery = reader.as_mut().context(UNVERIFIED)?;
        let outcome =
            super::super::run_blocking_io(|| owner.apply_serverless_check(recovery, check))
                .map_err(|_| anyhow::anyhow!(pending::LOCAL))?;
        // Only a verified terminal check reaches here. Retire the poller
        // while still holding the agent, before claim_server_turn runs.
        reader.take();
        match outcome {
            outcome if outcome.pending_failed => Ok(owner),
            outcome if outcome.warning == Some(Warning::Unknown) => {
                anyhow::bail!(UNKNOWN_TOOL_OUTCOME)
            }
            _ => anyhow::bail!(UNVERIFIED),
        }
    }
}

pub(in crate::server) async fn acknowledge_hosted_turn(
    agent: &Arc<Mutex<Agent>>,
    sessions: &SessionAgents,
    session: &str,
    args: &[String],
) -> Result<(serde_json::Value, String)> {
    const DENIED: &str = "The acknowledgement did not match a confirmed terminal outcome. Reopen the original chat. Nothing was resent.";
    let [target, code] = args else {
        anyhow::bail!(DENIED)
    };
    anyhow::ensure!(
        target == session
            && crate::serverless_client::unknown_turn_code(session).as_ref() == Some(code),
        DENIED
    );
    let idle = IdleWindow::capture(sessions, session).map_err(|_| anyhow::anyhow!(DENIED))?;
    let mut reader = idle
        .reader(sessions, session, agent)
        .await
        .map_err(|_| anyhow::anyhow!(DENIED))?;
    let recovery = reader.as_mut().context(DENIED)?;
    let Ok(Ok(check)) = tokio::time::timeout_at(idle.deadline, recovery.check()).await else {
        anyhow::bail!(DENIED);
    };
    let owner = idle
        .owner(sessions, session, agent)
        .await
        .map_err(|_| anyhow::anyhow!(DENIED))?;
    let _lease = owner.claim_runtime_mutation()?;
    anyhow::ensure!(owner.provider_handle().name() == "serverless", DENIED);
    super::super::run_blocking_io(|| {
        recovery.acknowledge(owner.session_for_history(), check, code)
    })
    .map_err(|_| anyhow::anyhow!(DENIED))?;
    reader.take();
    Ok((
        serde_json::json!({"acknowledged": true}),
        "Acknowledged. You can send a new message. Nothing was verified, undone or replayed."
            .into(),
    ))
}

#[derive(Default)]
pub(super) struct Reopen {
    watch: Option<Arc<RecoverySlot>>,
    notice: Option<&'static str>,
}

fn notice(message: &'static str, channel: Option<String>) -> ServerEvent {
    ServerEvent::Notification {
        from_session: "jcode".into(),
        from_name: Some("Serverless".into()),
        notification_type: NotificationType::Message {
            scope: Some("background_activity".into()),
            channel,
            tldr: None,
        },
        message: message.into(),
    }
}

// Only ask connected viewers to reload their own history. Never send a
// snapshot or a local acknowledgement code over a notification channel.
pub(in crate::server) fn recovery_notice(
    session: &str,
    recovery: &Recovery,
    outcome: &Outcome,
) -> ServerEvent {
    let channel = (outcome.changed || outcome.warning == Some(Warning::Unknown))
        .then(|| recovery.refresh_witness())
        .flatten()
        .map(|token| format!("hosted-history/{session}/{token}"))
        .unwrap_or_else(|| format!("hosted-status/{session}"));
    notice(describe(outcome).unwrap_or(IDLE), Some(channel))
}

impl Reopen {
    fn watching(owner: &Agent) -> bool {
        owner.hosted_watch.upgrade().is_some_and(|watch| {
            watch.try_lock().map_or(true, |slot| {
                slot.as_ref()
                    .is_some_and(|r| r.observes(owner.session_id()))
            })
        })
    }

    fn unverified() -> Self {
        Self {
            watch: None,
            notice: Some(VERIFY),
        }
    }

    pub(super) async fn start(agent: &Arc<Mutex<Agent>>, interrupted: bool) -> Self {
        let (watch, mut reader) = {
            let Ok(mut owner) = agent.try_lock() else {
                return Self::default();
            };
            if owner.provider_handle().name() != "serverless" {
                return Self::default();
            }
            let Ok(_lease) = owner.claim_runtime_mutation() else {
                return Self::default();
            };
            if Self::watching(&owner) {
                return Self {
                    watch: None,
                    notice: Some(CHECKING),
                };
            }
            let recovery = match super::super::run_blocking_io(|| {
                Recovery::open(owner.session_for_history(), owner.provider_handle().name())
            }) {
                Ok(Some(recovery)) => recovery,
                Ok(None) => {
                    return Self {
                        watch: None,
                        notice: interrupted.then_some(VERIFY),
                    };
                }
                Err(_) => return Self::unverified(),
            };
            let watch = Arc::new(RecoverySlot::new(Some(recovery)));
            let Ok(reader) = Arc::clone(&watch).try_lock_owned() else {
                return Self::unverified();
            };
            owner.hosted_watch = Arc::downgrade(&watch);
            (watch, reader)
        };
        let Some(recovery) = reader.as_mut() else {
            return Self::unverified();
        };
        // Bound bootstrap latency. Slow reads get a second chance after History
        // without holding the agent, registry or connection lock across a GET.
        let checked = tokio::time::timeout(Duration::from_secs(2), recovery.check()).await;
        let outcome = match checked {
            Ok(Ok(check)) => {
                let Ok(mut owner) = agent.try_lock() else {
                    return Self {
                        watch: Some(watch),
                        notice: Some(VERIFY),
                    };
                };
                super::super::run_blocking_io(|| owner.apply_serverless_check(recovery, check))
            }
            Ok(Err(ref error)) if !Recovery::transient(error) => return Self::unverified(),
            _ => {
                return Self {
                    watch: Some(watch),
                    notice: Some(CHECKING),
                };
            }
        };
        match outcome {
            Ok(outcome) => Self {
                watch: outcome.active.then_some(watch),
                notice: describe(&outcome),
            },
            Err(_) => Self::unverified(),
        }
    }

    pub(super) fn after_history(
        self,
        session: &str,
        agent: &Arc<Mutex<Agent>>,
        sessions: &SessionAgents,
        swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
        sender: &mpsc::UnboundedSender<ServerEvent>,
    ) {
        if let Some(text) = self.notice
            && sender
                .send(notice(text, Some(format!("hosted-status/{session}"))))
                .is_err()
        {
            // Other viewers may still need the shared watcher below.
            crate::logging::debug("Client disconnected before hosted recovery notice");
        }
        if let Some(watch) = self.watch {
            Self::spawn_watch(watch, session, agent, sessions, swarm_members);
        }
    }

    fn spawn_watch(
        watch: Arc<RecoverySlot>,
        session: &str,
        agent: &Arc<Mutex<Agent>>,
        sessions: &SessionAgents,
        swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    ) {
        let session = session.to_owned();
        let agent = Arc::downgrade(agent);
        let sessions = Arc::downgrade(sessions);
        let members = Arc::downgrade(swarm_members);
        tokio::spawn(async move {
            let mut misses = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                // A disconnected or replaced UI must not keep a runtime alive.
                let Some(registry) = sessions.upgrade() else {
                    return;
                };
                if !registry
                    .read()
                    .await
                    .get(&session)
                    .is_some_and(|a| agent.ptr_eq(&Arc::downgrade(a)))
                {
                    return;
                }
                let Some(members) = members.upgrade() else {
                    return;
                };
                if !members
                    .read()
                    .await
                    .get(&session)
                    .is_some_and(|member| member.event_txs.values().any(|tx| !tx.is_closed()))
                {
                    return;
                }
                let Ok(mut reader) = watch.try_lock() else {
                    continue;
                };
                let Some(recovery) = reader.as_mut() else {
                    return;
                };
                let result = tokio::time::timeout(Duration::from_secs(10), recovery.check()).await;
                let Some(owner) = agent.upgrade() else { return };
                if !registry
                    .read()
                    .await
                    .get(&session)
                    .is_some_and(|a| Arc::ptr_eq(a, &owner))
                {
                    return;
                }
                let outcome = match result {
                    Ok(Ok(check)) => {
                        misses = 0;
                        let mut owner = owner.lock().await;
                        super::super::run_blocking_io(|| {
                            owner.apply_serverless_check(recovery, check)
                        })
                    }
                    Ok(Err(error)) if !Recovery::transient(&error) => Err(error),
                    _ if misses < 2 => {
                        misses += 1;
                        continue;
                    }
                    _ => Err(anyhow::anyhow!(VERIFY)),
                };
                let outcome = outcome.unwrap_or(Outcome {
                    warning: Some(Warning::Unverified),
                    ..Default::default()
                });
                if outcome.changed || !outcome.active {
                    let event = recovery_notice(&session, recovery, &outcome);
                    if !outcome.active {
                        reader.take();
                    }
                    drop(reader);
                    fanout_live_client_event(&members, &session, event).await;
                }
                if !outcome.active {
                    return;
                }
            }
        });
    }
}
