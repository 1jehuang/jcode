use crate::server::reload_recovery::ReloadRecoveryRole;
use crate::server::{SwarmEvent, SwarmEventType, SwarmMember};
use crate::tool::selfdev::ReloadContext;
use jcode_agent_runtime::InterruptSignal;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{RwLock, broadcast, watch};

use super::SessionAgents;

const RELOAD_GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn hosted_daemon() -> bool {
    jcode_env::var(crate::serverless_client::SERVERLESS_RUNTIME_ENV)
        .is_ok_and(|value| !value.trim().is_empty())
}

/// History and Reload each hold one request reservation. Background workers
/// can outlive their turns. This is a hint only: a peer can start work before
/// the listener reserves idle below.
pub(super) fn hosted_reload_busy() -> bool {
    hosted_daemon()
        && (!crate::turn_cancel_registry::active_session_ids().is_empty()
            || crate::runtime_activity::global().has_other_activity())
}

/// A hosted stream is a relay, not the owner of the turn. Interrupting it
/// drops the worker while the old gateway can still hold the session lease.
/// Don't queue a writer behind an active turn: nested tool calls and Stop
/// must still be admitted. Hold the idle reservation all the way to exec.
async fn wait_for_hosted_idle(
    gate: &crate::runtime_activity::ActivityGate,
) -> tokio::sync::OwnedRwLockWriteGuard<()> {
    loop {
        if let Some(idle) = gate.try_idle() {
            return idle;
        }
        // A release can race the notification subscription, and the last
        // reader can still hold its runtime lock when it notifies waiters.
        tokio::select! {
            () = gate.changed() => {},
            () = tokio::time::sleep(Duration::from_secs(1)) => {},
        }
    }
}

fn prepare_server_exec(cmd: &mut std::process::Command, socket_path: &std::path::Path) {
    // The replacement daemon must own the published socket paths. Unlink them
    // before exec so we never inherit a stale on-disk endpoint through reload.
    crate::server::cleanup_socket_pair(socket_path);
    cmd.env_remove("JCODE_READY_FD");

    // The shared daemon may have inherited stderr from the client process that
    // originally spawned it. Once that client exits, later reload execs can hit
    // SIGPIPE during boot when they emit provider/model notices to stderr,
    // killing the replacement server before it binds the socket. The daemon
    // logs to the file logger, so detach stdio for exec-based reloads.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
}

/// Global flags the daemon was launched with that select its provider. The
/// replacement must serve the same provider (managed cloud hosts start with
/// `--provider jcode` when they have no model login of their own).
fn inherited_serve_flags(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.into_iter().skip(1);
    while let Some(arg) = args.next() {
        if arg == "serve" {
            break;
        }
        match arg.as_str() {
            "-p" | "--provider" | "-m" | "--model" => {
                if let Some(value) = args.next() {
                    out.push(arg);
                    out.push(value);
                }
            }
            _ if arg.starts_with("--provider=") || arg.starts_with("--model=") => out.push(arg),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod inherited_serve_flags_tests {
    use super::inherited_serve_flags;
    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn keeps_provider_and_model_before_serve_only() {
        assert_eq!(
            inherited_serve_flags(args(&[
                "jcode",
                "--provider",
                "jcode",
                "serve",
                "--socket",
                "/x"
            ])),
            args(&["--provider", "jcode"])
        );
        assert_eq!(
            inherited_serve_flags(args(&[
                "jcode",
                "--no-update",
                "--model=x",
                "serve",
                "--provider",
                "y"
            ])),
            args(&["--model=x"])
        );
        assert!(inherited_serve_flags(args(&["jcode", "serve"])).is_empty());
    }
}

async fn receive_reload_signal(
    rx: &mut watch::Receiver<Option<crate::server::ReloadSignal>>,
    last_request_id: &mut Option<String>,
) -> Option<crate::server::ReloadSignal> {
    // The reload watch channel keeps holding the last `Some(signal)` after it is
    // sent (it is never reset to `None`), so `borrow_and_update` would keep
    // handing back the same signal on every loop iteration. In production the
    // caller exec()s/exits after the first one, but a test-session listener just
    // `continue`s -- which previously turned into a hot busy-loop that starved
    // the runtime (single-threaded #[tokio::test]) and hung the reload e2e tests.
    // Dedupe by request_id so each distinct signal is delivered exactly once.
    loop {
        if let Some(signal) = rx.borrow_and_update().clone()
            && last_request_id.as_deref() != Some(signal.request_id.as_str())
        {
            *last_request_id = Some(signal.request_id.clone());
            return Some(signal);
        }

        if rx.changed().await.is_err() {
            return None;
        }
    }
}

pub(super) async fn await_reload_signal(
    sessions: crate::server::SessionAgents,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    shutdown_signals: Arc<RwLock<HashMap<String, InterruptSignal>>>,
    swarm_event_tx: broadcast::Sender<SwarmEvent>,
) {
    use std::process::Command as ProcessCommand;

    let mut rx = super::reload_state::reload_signal().1.clone();
    // Treat any signal already sitting in the (process-global) reload channel as
    // already handled: a server should only react to reload signals issued after
    // it started listening, never to a stale one left over from a previous run.
    // Without this, in-process e2e servers (which share the global channel) would
    // each immediately re-process the last test's reload signal on startup.
    let mut last_request_id: Option<String> = rx
        .borrow_and_update()
        .as_ref()
        .map(|signal| signal.request_id.clone());

    loop {
        let signal = match receive_reload_signal(&mut rx, &mut last_request_id).await {
            Some(signal) => signal,
            None => return,
        };

        crate::logging::info(&format!(
            "Server: reload signal received via channel request={} hash={} triggering_session={:?} prefer_selfdev_binary={}",
            signal.request_id, signal.hash, signal.triggering_session, signal.prefer_selfdev_binary
        ));
        super::reload_trace::record_value(
            &signal.request_id,
            "signal_received",
            serde_json::json!({
                "hash": signal.hash,
                "triggering_session": signal.triggering_session,
                "prefer_selfdev_binary": signal.prefer_selfdev_binary,
            }),
        );
        let hosted_idle = if hosted_daemon() {
            loop {
                let idle = wait_for_hosted_idle(crate::runtime_activity::global()).await;
                if signal.staged.is_none()
                    || (!crate::background::global().has_live_tasks().await
                        && crate::turn_cancel_registry::active_session_ids().is_empty())
                {
                    break Some(idle);
                }
                // Do not hold the exclusive gate while background work may
                // still need the relay, including Stop and receipt delivery.
                drop(idle);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        } else {
            None
        };
        let verified_target = if let Some(staged) = signal.staged.clone() {
            if hosted_idle.is_none()
                || !tokio::task::spawn_blocking(move || staged.verified())
                    .await
                    .unwrap_or(false)
            {
                crate::logging::warn(
                    "Cloud upgrade deferred: the verified installation or channel changed",
                );
                continue;
            }
            signal
                .staged
                .as_ref()
                .map(|s| (s.path.clone(), "verified-cloud-client"))
        } else {
            None
        };
        let reload_started = std::time::Instant::now();
        crate::server::write_reload_state(
            &signal.request_id,
            &signal.hash,
            crate::server::ReloadPhase::Starting,
            signal.triggering_session.clone(),
        );
        super::acknowledge_reload_signal(&signal);
        if hosted_idle.is_some() {
            super::client_session::notify_reloading(&swarm_members).await;
        }

        if jcode_env::var("JCODE_TEST_SESSION")
            .map(|value| {
                let trimmed = value.trim();
                !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
            })
            .unwrap_or(false)
        {
            crate::logging::info(
                "Server: JCODE_TEST_SESSION set, skipping process exec for reload test",
            );
            continue;
        }

        persist_reload_recovery_intents(
            &signal.request_id,
            &swarm_members,
            signal.triggering_session.as_deref(),
            hosted_idle.is_none(),
        )
        .await;
        super::reload_trace::record_value(
            &signal.request_id,
            "intent_persistence_complete",
            serde_json::json!({}),
        );

        if hosted_idle.is_none() {
            graceful_shutdown_sessions(
                &signal.request_id,
                &sessions,
                &swarm_members,
                &shutdown_signals,
                &swarm_event_tx,
                signal.triggering_session.as_deref(),
            )
            .await;
        }
        persist_unpersisted_live_sessions(&signal.request_id, &sessions).await;
        crate::logging::info(&format!(
            "Server: graceful shutdown completed for reload request={} after {}ms state={}",
            signal.request_id,
            reload_started.elapsed().as_millis(),
            crate::server::reload_state_summary(std::time::Duration::from_secs(60))
        ));
        super::reload_trace::record_value(
            &signal.request_id,
            "graceful_shutdown_complete",
            serde_json::json!({
                "elapsed_ms": reload_started.elapsed().as_millis(),
                "state": crate::server::reload_state_summary(std::time::Duration::from_secs(60)),
            }),
        );

        // Finalize in-process background tasks (selfdev builds/tests, bash
        // tasks, run_plan drivers) before exec replaces this process image.
        // exec runs no destructors, so without this the task futures vanish:
        // kill_on_drop build children leak, and their status files read
        // Running until the next process's orphan sweep. Aborting here kills
        // the children and persists a deterministic Failed(interrupted by
        // reload) status the agent sees immediately after reload.
        let aborted = if verified_target.is_some() {
            0
        } else {
            crate::background::global()
                .abort_live_tasks_for_reload()
                .await
        };
        if aborted > 0 {
            crate::logging::info(&format!(
                "Server: finalized {} in-process background task(s) before reload exec",
                aborted
            ));
        }
        super::reload_trace::record_value(
            &signal.request_id,
            "background_tasks_finalized",
            serde_json::json!({ "count": aborted }),
        );

        let prefers_selfdev = signal.prefer_selfdev_binary;

        // A verified protocol upgrade never scans self-dev/other channels.
        if let Some((binary, label)) =
            verified_target.or_else(|| super::reload_exec_target(prefers_selfdev))
        {
            if binary.exists() {
                let socket = super::socket_path();
                crate::logging::info(&format!(
                    "Server: exec'ing into {} binary {:?} (socket: {:?}, prep={}ms, state={})",
                    label,
                    binary,
                    socket,
                    reload_started.elapsed().as_millis(),
                    crate::server::reload_state_summary(std::time::Duration::from_secs(60))
                ));
                super::reload_trace::record_value(
                    &signal.request_id,
                    "exec_start",
                    serde_json::json!({
                        "binary_label": label,
                        "binary": binary,
                        "socket": socket,
                        "elapsed_ms": reload_started.elapsed().as_millis(),
                    }),
                );
                let mut cmd = ProcessCommand::new(&binary);
                if label == "managed-cloud" {
                    cmd.args(inherited_serve_flags(std::env::args()));
                }
                super::lifecycle::append_reexec_serve_args(&mut cmd, &socket);
                // Auto provider detection is dominated by credential-file probes.
                // The replacement process is the same trusted daemon with the same
                // environment, so carry the already-resolved, non-secret status
                // snapshot across exec instead of repeating those probes while the
                // socket is unavailable. Provider credentials themselves are still
                // loaded normally when their runtimes are constructed or used.
                if let Ok(auth_status) =
                    serde_json::to_string(&crate::auth::AuthStatus::check_fast())
                {
                    cmd.env("JCODE_RELOAD_AUTH_STATUS", auth_status);
                }
                prepare_server_exec(&mut cmd, &socket);
                let err = crate::platform::replace_process(&mut cmd);
                crate::server::write_reload_state(
                    &signal.request_id,
                    &signal.hash,
                    crate::server::ReloadPhase::Failed,
                    Some(err.to_string()),
                );
                crate::logging::error(&format!(
                    "Failed to exec into {} {:?}: {}",
                    label, binary, err
                ));
            } else {
                crate::server::write_reload_state(
                    &signal.request_id,
                    &signal.hash,
                    crate::server::ReloadPhase::Failed,
                    Some(format!("missing binary: {}", binary.display())),
                );
            }
        } else {
            crate::server::write_reload_state(
                &signal.request_id,
                &signal.hash,
                crate::server::ReloadPhase::Failed,
                Some("no reloadable binary found".to_string()),
            );
        }
        std::process::exit(42);
    }
}

/// Swarm status can lag turn startup (or the member can be absent entirely).
/// Union actual turn registrations with running members and the reload initiator,
/// retaining known headless metadata even for members not marked running.
fn reload_recovery_candidates<'a>(
    members: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    active_session_ids: Vec<String>,
    triggering_session: Option<&str>,
) -> Vec<(String, bool)> {
    let members: HashMap<_, _> = members
        .into_iter()
        .map(|(id, status, headless)| (id, (status, headless)))
        .collect();
    let mut candidates: HashMap<String, bool> = members
        .iter()
        .filter(|(_, (status, _))| *status == "running")
        .map(|(id, (_, headless))| ((*id).to_string(), *headless))
        .collect();
    for id in active_session_ids
        .into_iter()
        .chain(triggering_session.map(str::to_string))
    {
        let headless = members
            .get(id.as_str())
            .is_some_and(|(_, headless)| *headless);
        candidates.entry(id).or_insert(headless);
    }
    let mut candidates: Vec<_> = candidates.into_iter().collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates
}

#[cfg(test)]
mod recovery_candidate_tests {
    use super::reload_recovery_candidates;
    use crate::turn_cancel_registry::{active_session_ids, register_active_turn};
    use jcode_agent_runtime::InterruptSignal;

    #[test]
    fn includes_registered_ready_and_absent_members_preserving_headless_metadata() {
        let ready = "reload_candidates_ready";
        let absent = "reload_candidates_absent";
        let _ready_turn = register_active_turn(ready, InterruptSignal::new());
        let _absent_turn = register_active_turn(absent, InterruptSignal::new());
        let candidates = reload_recovery_candidates(
            [(ready, "ready", true), ("idle", "ready", false)],
            active_session_ids(),
            Some(ready),
        );
        assert!(candidates.contains(&(ready.to_string(), true)));
        assert!(candidates.contains(&(absent.to_string(), false)));
        assert!(!candidates.iter().any(|(id, _)| id == "idle"));
        assert_eq!(candidates.iter().filter(|(id, _)| id == ready).count(), 1);
    }

    #[test]
    fn unions_running_active_and_triggering_sessions_in_sorted_unique_order() {
        assert_eq!(
            reload_recovery_candidates(
                [("running", "running", true), ("trigger", "ready", true)],
                vec![
                    "running".to_string(),
                    "active".to_string(),
                    "active".to_string()
                ],
                Some("trigger"),
            ),
            vec![
                ("active".to_string(), false),
                ("running".to_string(), true),
                ("trigger".to_string(), true),
            ]
        );
        assert_eq!(
            reload_recovery_candidates([], Vec::new(), Some("unknown-trigger")),
            vec![("unknown-trigger".to_string(), false)]
        );
    }
}

async fn persist_reload_recovery_intents(
    reload_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    triggering_session: Option<&str>,
    interrupting: bool,
) {
    let candidates = {
        let members = swarm_members.read().await;
        let active_session_ids = crate::turn_cancel_registry::active_session_ids();
        let snapshot = members
            .iter()
            .map(|(session_id, member)| {
                serde_json::json!({
                    "session_id": session_id,
                    "status": member.status,
                    "is_headless": member.is_headless,
                    "swarm_id": member.swarm_id,
                    "role": member.role,
                })
            })
            .collect::<Vec<_>>();
        super::reload_trace::record_value(
            reload_id,
            "candidate_snapshot",
            serde_json::json!({
                "triggering_session": triggering_session,
                "members": snapshot,
                "active_session_ids": active_session_ids,
            }),
        );
        reload_recovery_candidates(
            members
                .iter()
                .map(|(id, member)| (id.as_str(), member.status.as_str(), member.is_headless)),
            active_session_ids,
            triggering_session,
        )
    };

    for (session_id, is_headless) in candidates {
        let reload_ctx = ReloadContext::peek_for_session(&session_id).ok().flatten();
        let is_triggering = Some(session_id.as_str()) == triggering_session;
        let Some(directive) = ReloadContext::recovery_directive_for_session(
            &session_id,
            reload_ctx.as_ref(),
            // A hosted turn drained before exec. Swarm status can still say
            // running until its client handles Done. Preserve explicit reload
            // context, never manufacture a continuation from that stale row.
            interrupting && (is_headless || !is_triggering),
            None,
        ) else {
            super::reload_trace::record_value(
                reload_id,
                "intent_skipped",
                serde_json::json!({
                    "session_id": session_id,
                    "triggering": is_triggering,
                    "is_headless": is_headless,
                    "has_reload_ctx": reload_ctx.is_some(),
                    "reason": "no directive generated",
                }),
            );
            crate::logging::info(&format!(
                "reload recovery store: no directive generated for reload_id={} session={} triggering={} headless={} has_reload_ctx={}",
                reload_id,
                session_id,
                is_triggering,
                is_headless,
                reload_ctx.is_some()
            ));
            continue;
        };

        let role = if is_headless {
            ReloadRecoveryRole::Headless
        } else if is_triggering {
            ReloadRecoveryRole::Initiator
        } else {
            ReloadRecoveryRole::InterruptedPeer
        };
        let reason = if is_triggering {
            "triggering session for reload"
        } else if is_headless {
            "headless session running during reload"
        } else {
            "attached peer session running during reload"
        };

        if let Err(err) =
            super::reload_recovery::persist_intent(reload_id, &session_id, role, directive, reason)
        {
            super::reload_trace::record_value(
                reload_id,
                "intent_persist_failed",
                serde_json::json!({
                    "session_id": session_id,
                    "error": err.to_string(),
                }),
            );
            crate::logging::warn(&format!(
                "reload recovery store: failed to persist intent reload_id={} session={}: {}",
                reload_id, session_id, err
            ));
        } else {
            super::reload_trace::record_value(
                reload_id,
                "intent_persisted",
                serde_json::json!({
                    "session_id": session_id,
                    "triggering": is_triggering,
                    "is_headless": is_headless,
                }),
            );
        }
    }
}

/// Snapshot live in-memory sessions that have no durable file in `sessions/`
/// yet (for example newly opened empty panels in Desktop/iOS/SDK/TUI) into the
/// transient reload-handoff store so reconnecting clients do not hit
/// `Unknown session` after the daemon execs into its replacement binary.
pub(super) async fn persist_unpersisted_live_sessions(
    reload_id: &str,
    sessions: &SessionAgents,
) -> usize {
    let pruned = crate::session::prune_expired_reload_handoffs();
    let live: Vec<(String, Arc<tokio::sync::Mutex<crate::agent::Agent>>)> = {
        let guard = sessions.read().await;
        guard
            .iter()
            .map(|(id, agent)| (id.clone(), Arc::clone(agent)))
            .collect()
    };

    let mut snapshots = Vec::new();
    let mut skipped_busy = 0usize;
    for (session_id, agent_arc) in live {
        if crate::session::session_exists(&session_id) {
            continue;
        }
        match tokio::time::timeout(Duration::from_millis(50), agent_arc.lock()).await {
            Ok(agent) => {
                if !crate::session::session_exists(&session_id) {
                    snapshots.push(agent.session_for_split().clone());
                }
            }
            Err(_) => {
                skipped_busy += 1;
            }
        }
    }

    let mut saved = 0usize;
    let mut failed = 0usize;
    for snapshot in snapshots {
        match crate::session::save_reload_handoff(&snapshot) {
            Ok(()) => saved += 1,
            Err(error) => {
                failed += 1;
                crate::logging::warn(&format!(
                    "Server: failed to persist reload handoff for unpersisted live session {}: {}",
                    snapshot.id, error
                ));
            }
        }
    }

    if saved > 0 || failed > 0 || pruned > 0 || skipped_busy > 0 {
        crate::logging::info(&format!(
            "Server: reload live-session handoff complete request={} saved={} failed={} skipped_busy={} pruned={}",
            reload_id, saved, failed, skipped_busy, pruned
        ));
        super::reload_trace::record_value(
            reload_id,
            "live_session_handoffs_persisted",
            serde_json::json!({
                "saved": saved,
                "failed": failed,
                "skipped_busy": skipped_busy,
                "pruned": pruned,
            }),
        );
    }

    saved
}

pub(super) async fn graceful_shutdown_sessions(
    reload_id: &str,
    _sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    shutdown_signals: &Arc<RwLock<HashMap<String, InterruptSignal>>>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    triggering_session: Option<&str>,
) {
    graceful_shutdown_sessions_with_timeout(
        reload_id,
        _sessions,
        swarm_members,
        shutdown_signals,
        swarm_event_tx,
        RELOAD_GRACEFUL_SHUTDOWN_TIMEOUT,
        triggering_session,
    )
    .await;
}

async fn graceful_shutdown_sessions_with_timeout(
    reload_id: &str,
    _sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    shutdown_signals: &Arc<RwLock<HashMap<String, InterruptSignal>>>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    timeout: Duration,
    triggering_session: Option<&str>,
) {
    let actively_generating: Vec<String> = {
        let members = swarm_members.read().await;
        members
            .iter()
            .filter(|(_, m)| m.status == "running")
            .map(|(id, _)| id.clone())
            .collect()
    };

    let (signalable_sessions, unsignalable_sessions) = {
        let signals = shutdown_signals.read().await;
        actively_generating
            .into_iter()
            .partition::<Vec<_>, _>(|session_id| signals.contains_key(session_id))
    };

    if !unsignalable_sessions.is_empty() {
        super::reload_trace::record_value(
            reload_id,
            "shutdown_unsignalable_sessions",
            serde_json::json!({
                "sessions": unsignalable_sessions,
            }),
        );
        crate::logging::warn(&format!(
            "Server: {} running session(s) had no shutdown signal and will not block reload: {:?}",
            unsignalable_sessions.len(),
            unsignalable_sessions
        ));
    }

    if signalable_sessions.is_empty() {
        crate::logging::info(
            "Server: no sessions actively generating, proceeding with reload immediately",
        );
        return;
    }

    crate::logging::info(&format!(
        "Server: signaling {} actively generating session(s) to checkpoint: {:?}",
        signalable_sessions.len(),
        signalable_sessions
    ));

    {
        let signals = shutdown_signals.read().await;
        for session_id in &signalable_sessions {
            let Some(signal) = signals.get(session_id) else {
                crate::logging::warn(&format!(
                    "Server: shutdown signal disappeared before graceful reload handoff for session {}",
                    session_id
                ));
                continue;
            };
            signal.fire();
            super::reload_trace::record_value(
                reload_id,
                "shutdown_signal_sent",
                serde_json::json!({
                    "session_id": session_id,
                    "triggering_session": triggering_session,
                }),
            );
            crate::logging::info(&format!(
                "Server: sent graceful shutdown signal to session {}",
                session_id
            ));
        }
    }

    let watched: std::collections::HashSet<String> = signalable_sessions
        .into_iter()
        .filter(|session_id| Some(session_id.as_str()) != triggering_session)
        .collect();

    if let Some(triggering_session) = triggering_session {
        crate::logging::info(&format!(
            "Server: excluding triggering session {} from reload checkpoint wait set",
            triggering_session
        ));
    }

    if watched.is_empty() {
        crate::logging::info(
            "Server: no non-triggering running sessions remain to checkpoint, proceeding with reload",
        );
        return;
    }

    let mut event_rx = swarm_event_tx.subscribe();
    let deadline = Instant::now() + timeout;

    loop {
        let still_running: Vec<String> = {
            let members = swarm_members.read().await;
            watched
                .iter()
                .filter(|id| {
                    members
                        .get(*id)
                        .map(|m| m.status == "running")
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        };

        if still_running.is_empty() {
            crate::logging::info("Server: all sessions checkpointed, proceeding with reload");
            break;
        }

        crate::logging::info(&format!(
            "Server: waiting for {} session(s) to checkpoint before reload: {:?}",
            still_running.len(),
            still_running
        ));

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            crate::logging::warn(&format!(
                "Server: reload graceful shutdown timed out after {}ms; proceeding with still-running sessions: {:?}",
                timeout.as_millis(),
                still_running
            ));
            break;
        }

        match tokio::time::timeout(remaining, event_rx.recv()).await {
            Ok(Ok(event)) => match &event.event {
                SwarmEventType::StatusChange { .. } if watched.contains(&event.session_id) => {}
                SwarmEventType::MemberChange { action }
                    if action == "left" && watched.contains(&event.session_id) => {}
                _ => continue,
            },
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => {
                crate::logging::warn(
                    "Server: swarm event channel closed while waiting for reload checkpoint",
                );
                break;
            }
            Err(_) => {
                crate::logging::warn(&format!(
                    "Server: reload graceful shutdown timed out after {}ms; proceeding without waiting for remaining checkpoint events",
                    timeout.as_millis()
                ));
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "reload_tests.rs"]
mod reload_tests;
