//! Check a cold restore or an idle reattach before its initial History. A live
//! daemon turn already has a receipt reader: never wait behind its agent lock,
//! replace its worker, or start a competing observer.
use super::*;
use crate::serverless_client::continuity::{Outcome, Recovery, Warning};

const PENDING: &str = "The original serverless turn is still running. Checking its result without resending anything.";
const VERIFY: &str = "The serverless result could not be confirmed. Nothing was resent. Check the original workspace and any tool effects before repeating work.";
const RECOVERED: &str = "Restored confirmed serverless replies in this chat. Nothing was resent.";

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
    let mut recovery = {
        let owner = agent.try_lock().map_err(|_| anyhow::anyhow!(DENIED))?;
        anyhow::ensure!(owner.session_id() == session, DENIED);
        let _lease = owner.claim_runtime_mutation()?;
        super::super::run_blocking_io(|| {
            Recovery::open(owner.session_for_history(), owner.provider_handle().name())
        })
        .ok()
        .flatten()
        .ok_or_else(|| anyhow::anyhow!(DENIED))?
    };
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
        serde_json::Value::Null,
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

fn describe(outcome: &Outcome) -> Option<&'static str> {
    match outcome.warning {
        Some(Warning::Failed) => Some(
            "The original serverless turn failed. Nothing was resent. Check any tool effects before sending a new message.",
        ),
        Some(Warning::Interrupted) => Some(
            "The serverless turn was interrupted. Its result is not confirmed. Nothing was resent.",
        ),
        Some(Warning::Unknown) => Some(
            "A tool's outcome is unknown. Check its effects in the original workspace before continuing.",
        ),
        Some(Warning::Unverified) => Some(VERIFY),
        None if outcome.active => Some(PENDING),
        None if outcome.changed => Some(RECOVERED),
        None => None,
    }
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
                    notice: Some("Checking the original serverless turn. Nothing was resent."),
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
                    // Only ask connected viewers to reload their own history.
                    // Never send a late snapshot on a now-unrelated socket.
                    let channel = outcome
                        .changed
                        .then(|| recovery.refresh_witness())
                        .flatten()
                        .map(|token| format!("hosted-history/{session}/{token}"));
                    let text = describe(&outcome).unwrap_or(
                        "The original serverless turn is no longer active. Nothing was resent.",
                    );
                    let channel = channel.or_else(|| Some(format!("hosted-status/{session}")));
                    fanout_live_client_event(&members, &session, notice(text, channel)).await;
                }
                if !outcome.active {
                    return;
                }
            }
        });
    }
}
