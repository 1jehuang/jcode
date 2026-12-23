//! Check a cold restore or an idle reattach before its initial History. A live
//! daemon turn already has a receipt reader: never wait behind its agent lock,
//! replace its worker, or start a competing observer.
use super::*;
use crate::serverless_client::continuity::{
    Outcome, Recovery, StoppedSubmission, Warning,
    notice::{CHECKING, IDLE, VERIFY, describe},
};

pub(in crate::server) fn idle_recovery(
    agent: &Arc<Mutex<Agent>>,
    session: &str,
) -> Option<Recovery> {
    let owner = agent.try_lock().ok()?;
    if owner.session_id() != session {
        return None;
    }
    let _lease = owner.claim_runtime_mutation().ok()?;
    super::super::run_blocking_io(|| {
        Recovery::open(owner.session_for_history(), owner.provider_handle().name())
    })
    .ok()?
}

/// Stop drops the local stream before the gateway can report its result.
/// Check on the next input, after the old publication pins have drained. No
/// agent lock spans the GET and normal admission still owns the new message.
pub(in crate::server) async fn settle_stopped_submission(
    stopped: StoppedSubmission,
    session: &str,
    agent: &Arc<Mutex<Agent>>,
) {
    let Some(mut recovery) = idle_recovery(agent, session) else {
        return;
    };
    let Ok(Ok(check)) =
        tokio::time::timeout(Duration::from_secs(2), stopped.confirm_failure(&recovery)).await
    else {
        return;
    };
    let Ok(mut owner) = agent.try_lock() else {
        return;
    };
    if super::super::run_blocking_io(|| owner.apply_serverless_check(&mut recovery, check)).is_err()
    {
        crate::logging::warn("Could not reconcile the stopped serverless turn before new input");
    }
}

pub(in crate::server) async fn acknowledge_hosted_turn(
    agent: &Arc<Mutex<Agent>>,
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
    let mut recovery = idle_recovery(agent, session).ok_or_else(|| anyhow::anyhow!(DENIED))?;
    let check = tokio::time::timeout(Duration::from_secs(8), recovery.check())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| anyhow::anyhow!(DENIED))?;
    let owner = agent.try_lock().map_err(|_| anyhow::anyhow!(DENIED))?;
    let _lease = owner.claim_runtime_mutation()?;
    anyhow::ensure!(owner.provider_handle().name() == "serverless", DENIED);
    super::super::run_blocking_io(|| {
        recovery.acknowledge(owner.session_for_history(), check, code)
    })
    .map_err(|_| anyhow::anyhow!(DENIED))?;
    Ok((
        serde_json::json!({"acknowledged": true}),
        "Acknowledged. You can send a new message. Nothing was verified, undone or replayed."
            .into(),
    ))
}

#[derive(Default)]
pub(super) struct Reopen {
    watch: Option<Recovery>,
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
    pub(super) async fn start(agent: &Arc<Mutex<Agent>>, interrupted: bool) -> Self {
        let mut recovery = {
            let Ok(owner) = agent.try_lock() else {
                return Self::default();
            };
            if owner.provider_handle().name() != "serverless" {
                return Self::default();
            }
            let Ok(_lease) = owner.claim_runtime_mutation() else {
                return Self::default();
            };
            match super::super::run_blocking_io(|| {
                Recovery::open(owner.session_for_history(), owner.provider_handle().name())
            }) {
                Ok(Some(recovery)) => recovery,
                Ok(None) => {
                    return Self {
                        watch: None,
                        notice: interrupted.then_some(VERIFY),
                    };
                }
                Err(_) => {
                    return Self {
                        watch: None,
                        notice: Some(VERIFY),
                    };
                }
            }
        };
        // Bound bootstrap latency. Slow reads get a second chance after History
        // without holding the agent, registry or connection lock across a GET.
        let checked = tokio::time::timeout(Duration::from_secs(2), recovery.check()).await;
        let outcome = match checked {
            Ok(Ok(check)) => {
                let Ok(mut owner) = agent.try_lock() else {
                    return Self {
                        watch: Some(recovery),
                        notice: Some(VERIFY),
                    };
                };
                super::super::run_blocking_io(|| owner.apply_serverless_check(&mut recovery, check))
            }
            Ok(Err(ref error)) if !Recovery::transient(error) => {
                return Self {
                    watch: None,
                    notice: Some(VERIFY),
                };
            }
            _ => {
                return Self {
                    watch: Some(recovery),
                    notice: Some(CHECKING),
                };
            }
        };
        match outcome {
            Ok(outcome) => Self {
                watch: outcome.active.then_some(recovery),
                notice: describe(&outcome),
            },
            Err(_) => Self {
                watch: None,
                notice: Some(VERIFY),
            },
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
        if let Some(text) = self.notice {
            let _ = sender.send(notice(text, Some(format!("hosted-status/{session}"))));
        }
        let Some(mut recovery) = self.watch else {
            return;
        };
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
                            owner.apply_serverless_check(&mut recovery, check)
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
                    let event = recovery_notice(&session, &recovery, &outcome);
                    fanout_live_client_event(&members, &session, event).await;
                }
                if !outcome.active {
                    return;
                }
            }
        });
    }
}
