use super::{
    ClientConnectionInfo, ClientDebugState, FileTouchService, SessionInterruptQueues, SwarmEvent,
    SwarmEventType, SwarmMember, VersionedPlan, record_swarm_event, remove_background_tool_signal,
    remove_session_channel_subscriptions, remove_session_from_swarm,
    remove_session_interrupt_queue, unregister_session_event_sender, update_member_status,
};
#[cfg(test)]
use crate::agent::Agent;
use anyhow::Result;
use jcode_agent_runtime::InterruptSignal;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, broadcast, mpsc};

use super::SessionAgents;
type ChannelSubscriptions = Arc<RwLock<HashMap<String, HashMap<String, HashSet<String>>>>>;

const RELOAD_DISCONNECT_MARKER_MAX_AGE: Duration = Duration::from_secs(30);
pub(super) const IDLE_RECONNECT_GRACE: Duration = Duration::from_secs(30);

// The last registered event sender remains on the member after it detaches.
// It is therefore also an ownership witness: an old grace timer must not
// remove a successor's session even if that successor has disconnected again.
//
// A connection can also disconnect before its subscribe registered a swarm
// member at all (e.g. the window closed while subscribe was in flight). In
// that case an absent member is the original state, not evidence of a
// successor. Treating it as replaced made the grace loop return early and
// skip destructive cleanup, leaking the live Agent for the server's lifetime.
async fn attachment_was_replaced(
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    original: &mpsc::UnboundedSender<crate::protocol::ServerEvent>,
    originally_registered: bool,
) -> bool {
    match members.read().await.get(session_id) {
        Some(member) => !member.event_tx.same_channel(original),
        None => originally_registered,
    }
}

/// Every session spawned by `root`, directly or through its sub-agents.
fn session_descendants(members: &HashMap<String, SwarmMember>, root: &str) -> Vec<String> {
    members
        .keys()
        .filter(|id| id.as_str() != root && super::swarm_is_self_or_ancestor(members, root, id))
        .cloned()
        .collect()
}

/// Running background tasks owned by any of `owners`.
fn running_task_ids(tasks: &[crate::background::TaskStatusFile], owners: &HashSet<&str>) -> Vec<String> {
    tasks
        .iter()
        .filter(|task| {
            owners.contains(task.session_id.as_str())
                && matches!(task.status, crate::bus::BackgroundTaskStatus::Running)
        })
        .map(|task| task.task_id.clone())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisconnectDisposition {
    Closed,
    Crashed,
    Reloading,
}

fn disconnect_disposition(disconnected_while_processing: bool) -> DisconnectDisposition {
    // Losing the UI is only a session crash when it interrupts unfinished work.
    // In particular, force-quitting Desktop after Done is an ordinary close.
    if !disconnected_while_processing {
        return DisconnectDisposition::Closed;
    }

    if crate::server::reload_marker_active(RELOAD_DISCONNECT_MARKER_MAX_AGE) {
        DisconnectDisposition::Reloading
    } else {
        DisconnectDisposition::Crashed
    }
}

fn disconnected_while_processing(
    client_is_processing: bool,
    processing_task: Option<&tokio::task::JoinHandle<()>>,
) -> bool {
    // Socket EOF is prioritized over processing_done_rx. A finished task is
    // authoritative even if the client's cached processing flag is still set.
    processing_task
        .map(|handle| !handle.is_finished())
        .unwrap_or(client_is_processing)
}

/// Capture EOF before agent cleanup, including turns retained after disconnect.
/// Explicit protocol Detach does not call this. Serializes with resume claims,
/// and removing the connection makes repeated cleanup idempotent.
pub(super) async fn record_transport_closed(
    session_id: &str,
    connection_id: &str,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
) {
    let mut connections = client_connections.write().await;
    let removed = connections.remove(connection_id);
    if removed.is_some_and(|info| info.session_id == session_id)
        && !connections
            .values()
            .any(|info| info.session_id == session_id)
        && !crate::server::reload_marker_active(RELOAD_DISCONNECT_MARKER_MAX_AGE)
    {
        crate::session::record_window_closed(session_id);
    }
}

/// Release transport-owned state without changing the live session or turn.
pub(super) async fn detach_client_attachment(
    session_id: &str,
    connection_id: &str,
    debug_id: &str,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    client_debug_state: &Arc<RwLock<ClientDebugState>>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    client_debug_state.write().await.unregister(debug_id);
    client_connections.write().await.remove(connection_id);
    unregister_session_event_sender(swarm_members, session_id, connection_id).await;
}

#[expect(
    clippy::too_many_arguments,
    reason = "disconnect cleanup updates sessions, swarms, files, channels, debug state, and shutdown signals together"
)]
/// Returns the event task when a successor needs this lifecycle to finish its turn.
pub(super) async fn cleanup_client_connection(
    sessions: &SessionAgents,
    client_session_id: &str,
    client_is_processing: bool,
    continue_on_disconnect: bool,
    processing_task: &mut Option<tokio::task::JoinHandle<()>>,
    event_handle: tokio::task::JoinHandle<()>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    file_touch: &FileTouchService,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    client_debug_state: &Arc<RwLock<ClientDebugState>>,
    client_debug_id: &str,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    client_connection_id: &str,
    shutdown_signals: &Arc<RwLock<HashMap<String, InterruptSignal>>>,
    soft_interrupt_queues: &SessionInterruptQueues,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    client_event_tx: &mpsc::UnboundedSender<crate::protocol::ServerEvent>,
    idle_reconnect_grace: Duration,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    let disposition = disconnect_disposition(disconnected_while_processing(
        client_is_processing,
        processing_task.as_ref(),
    ));
    let allow_reconnect = if disposition == DisconnectDisposition::Closed
        && !crate::session::session_exists(client_session_id)
    {
        let agent = sessions.read().await.get(client_session_id).cloned();
        agent.is_some_and(|agent| {
            agent
                .try_lock()
                .is_ok_and(|agent| agent.visible_conversation_message_count() == 0)
        })
    } else {
        false
    };
    if disposition == DisconnectDisposition::Closed {
        crate::agents_status::session_closed(client_session_id);
    }
    let originally_registered = swarm_members.read().await.contains_key(client_session_id);

    record_transport_closed(client_session_id, client_connection_id, client_connections).await;

    detach_client_attachment(
        client_session_id,
        client_connection_id,
        client_debug_id,
        client_connections,
        client_debug_state,
        swarm_members,
    )
    .await;

    if continue_on_disconnect {
        // Remote continuation is a session lifetime policy, not merely a
        // promise to finish the current turn. Idle coordinators must remain
        // addressable for worker reports and future wake turns after EOF.
        // Only transport-owned state was released above.
        if processing_task.is_some() {
            return Ok(Some(event_handle));
        }
        event_handle.abort();
        return Ok(None);
    }

    if allow_reconnect {
        // Empty roots intentionally have no snapshot. A replacement UI/SDK
        // connection needs a bounded opportunity to reclaim the live Agent,
        // without creating history entries for every briefly opened panel.
        // No registry or agent lock is held across the wait. Processing/crash
        // cleanup never enters this path.
        event_handle.abort();
        crate::logging::info(&format!(
            "Retaining idle unsaved session {} for reconnect grace",
            client_session_id
        ));
        let deadline = tokio::time::Instant::now() + idle_reconnect_grace;
        loop {
            if attachment_was_replaced(
                swarm_members,
                client_session_id,
                client_event_tx,
                originally_registered,
            )
            .await
                || client_connections
                    .read()
                    .await
                    .values()
                    .any(|info| info.session_id == client_session_id)
            {
                return Ok(None);
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep_until(std::cmp::min(
                deadline,
                tokio::time::Instant::now() + Duration::from_millis(25),
            ))
            .await;
        }
    }

    // Release stale live ownership before slower cleanup so a reconnecting TUI can
    // reclaim the same session without tripping duplicate-attach guards.
    tokio::task::yield_now().await;

    // Resume claims use this same lock before accessing the sessions map.
    // Keep it through destructive cleanup so a successor cannot be claimed
    // between the check and session/status/control-handle removal.
    let connections = client_connections.write().await;
    let successor_connected = connections
        .values()
        .any(|info| info.session_id == client_session_id);
    if successor_connected
        || (allow_reconnect
            && attachment_was_replaced(
                swarm_members,
                client_session_id,
                client_event_tx,
                originally_registered,
            )
            .await)
    {
        crate::logging::info(&format!(
            "Skipping destructive disconnect cleanup for {} because another client is still attached",
            client_session_id
        ));
        // The lifecycle, not the socket, owns completion bookkeeping. Return
        // its writer handle so it can retain and await the task using the same
        // continuation path as an explicitly detached remote turn. Merely
        // dropping the JoinHandle here would lose completion/status handling.
        if processing_task.is_some() {
            return Ok(Some(event_handle));
        }
        event_handle.abort();
        return Ok(None);
    }

    // Quitting the client (cleanly or not) ends the work this session started:
    // its background tasks and the sub-agents it spawned, recursively. A server
    // reload is not a quit. Who to stop is decided under the lock; the slow
    // stopping runs on its own task so new clients can attach meanwhile.
    // shortcut: a client that restarts itself (not the server) also counts as a quit; add a client-reload marker if that bites.
    if !crate::server::reload_marker_active(RELOAD_DISCONNECT_MARKER_MAX_AGE) {
        let sub_agents = session_descendants(&*swarm_members.read().await, client_session_id);
        let (sessions, swarm_members, swarms_by_id, swarm_coordinators, swarm_plans) = (
            Arc::clone(sessions),
            Arc::clone(swarm_members),
            Arc::clone(swarms_by_id),
            Arc::clone(swarm_coordinators),
            Arc::clone(swarm_plans),
        );
        let (channel_subscriptions, channel_subscriptions_by_session) = (
            Arc::clone(channel_subscriptions),
            Arc::clone(channel_subscriptions_by_session),
        );
        let (event_history, event_counter, swarm_event_tx, soft_interrupt_queues) = (
            Arc::clone(event_history),
            Arc::clone(event_counter),
            swarm_event_tx.clone(),
            Arc::clone(soft_interrupt_queues),
        );
        let owner = client_session_id.to_string();
        tokio::spawn(async move {
            // Aborting the connection's task does not end a turn the agent is
            // still running (its foreground command kept going); cancel it.
            super::swarm::cancel_active_turns(&owner);
            for sub_agent in &sub_agents {
                super::comm_session::stop_session(
                    sub_agent,
                    &sessions,
                    &swarm_members,
                    &swarms_by_id,
                    &swarm_coordinators,
                    &swarm_plans,
                    &channel_subscriptions,
                    &channel_subscriptions_by_session,
                    &event_history,
                    &event_counter,
                    &swarm_event_tx,
                    &soft_interrupt_queues,
                )
                .await;
            }
            // A cancelled turn hands its still-running foreground command over to
            // a background task as it unwinds; wait for that before collecting tasks.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while sub_agents
                .iter()
                .chain(std::iter::once(&owner))
                .any(|id| !crate::turn_cancel_registry::active_turn_signals(id).is_empty())
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let mut owners: HashSet<&str> = sub_agents.iter().map(String::as_str).collect();
            owners.insert(owner.as_str());
            let manager = crate::background::global();
            let task_ids = running_task_ids(&manager.list().await, &owners);
            for task_id in &task_ids {
                let _ = manager.cancel_with_grace(task_id, Duration::from_millis(400)).await;
            }
            crate::logging::info(&format!(
                "Quit cleanup for {owner}: stopped {} sub-agent(s), {} background task(s)",
                sub_agents.len(),
                task_ids.len()
            ));
        });
    }

    // A live processing task owns the agent mutex. Abort it before trying to
    // persist the disconnect disposition; otherwise cleanup waits two seconds,
    // times out, and leaves the durable session `Active` precisely when an
    // interrupted desktop turn must become `Crashed`.
    if let Some(handle) = processing_task.take() {
        handle.abort();
    }

    {
        crate::session::remove_reload_handoff(client_session_id);
        if let Some(agent_arc) = super::remove_session_entry(sessions, client_session_id).await {
            let lock_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), agent_arc.lock()).await;

            match lock_result {
                Ok(mut agent) => {
                    // Concurrency telemetry delivery blocks (bounded at
                    // ~800ms) and is pure reporting. Finishing it inline held
                    // the server-wide connections lock for ~250ms on every
                    // disconnect, stalling the next client's attach. Detach
                    // the guard and finish it on a blocking worker instead.
                    if let Some(mut concurrency) = agent.take_concurrency_session() {
                        tokio::task::spawn_blocking(move || concurrency.finish());
                    }
                    match disposition {
                        DisconnectDisposition::Closed => {
                            agent.mark_closed();
                        }
                        DisconnectDisposition::Reloading => {
                            agent.mark_crashed(Some(
                                "Server reload interrupted processing".to_string(),
                            ));
                        }
                        DisconnectDisposition::Crashed => {
                            agent.mark_crashed(Some(
                                "Client disconnected while processing".to_string(),
                            ));
                        }
                    }

                    let memory_enabled = agent.memory_enabled();
                    let transcript = if memory_enabled {
                        Some(agent.build_transcript_for_extraction())
                    } else {
                        None
                    };
                    let sid = client_session_id.to_string();
                    let working_dir = agent.working_dir().map(|dir| dir.to_string());
                    drop(agent);
                    let event = match disposition {
                        DisconnectDisposition::Closed => {
                            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                                "session_closed",
                                "client_disconnected",
                            )
                        }
                        DisconnectDisposition::Crashed => {
                            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                                "session_crashed",
                                "client_disconnected_while_processing",
                            )
                        }
                        DisconnectDisposition::Reloading => {
                            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                                "session_reloading",
                                "server_reload_disconnect",
                            )
                        }
                    }
                    .with_session_id(sid.clone())
                    .force_attribution();
                    crate::runtime_memory_log::emit_event(event);
                    if let Some(transcript) = transcript {
                        crate::memory_agent::trigger_final_extraction_with_dir(
                            transcript,
                            sid,
                            working_dir,
                        );
                    }
                }
                Err(_) => {
                    crate::logging::warn(&format!(
                        "Session {} cleanup timed out waiting for agent lock (stuck task); skipping graceful shutdown",
                        client_session_id
                    ));
                }
            }
        }
    }

    {
        let (status, detail) = match disposition {
            DisconnectDisposition::Closed => ("stopped", Some("disconnected".to_string())),
            DisconnectDisposition::Crashed => {
                ("crashed", Some("disconnect while running".to_string()))
            }
            DisconnectDisposition::Reloading => {
                ("stopped", Some("server reload in progress".to_string()))
            }
        };
        update_member_status(
            client_session_id,
            status,
            detail,
            swarm_members,
            swarms_by_id,
            Some(event_history),
            Some(event_counter),
            Some(swarm_event_tx),
        )
        .await;

        let (swarm_id, removed_name) = {
            let mut members = swarm_members.write().await;
            if let Some(member) = members.remove(client_session_id) {
                (member.swarm_id, member.friendly_name)
            } else {
                (None, None)
            }
        };
        crate::session_metrics::forget(client_session_id);
        super::live_status::forget(client_session_id);
        crate::session_effort::forget_session_effort(client_session_id);

        if let Some(ref swarm_id) = swarm_id {
            // Remember how this member ended so awaits resolve to a real
            // status instead of "unknown". Reloads come back, so skip them.
            let departed_status = match disposition {
                DisconnectDisposition::Closed => Some("stopped"),
                DisconnectDisposition::Crashed => Some("failed"),
                DisconnectDisposition::Reloading => None,
            };
            if let Some(status) = departed_status {
                super::swarm_mutation_state::record_departure(
                    swarm_id,
                    client_session_id,
                    removed_name.as_deref(),
                    status,
                );
            }
            record_swarm_event(
                event_history,
                event_counter,
                swarm_event_tx,
                client_session_id.to_string(),
                removed_name.clone(),
                Some(swarm_id.clone()),
                SwarmEventType::MemberChange {
                    action: "left".to_string(),
                },
            )
            .await;
            remove_session_from_swarm(
                client_session_id,
                swarm_id,
                swarm_members,
                swarms_by_id,
                swarm_coordinators,
                swarm_plans,
            )
            .await;
        }
        remove_session_channel_subscriptions(
            client_session_id,
            channel_subscriptions,
            channel_subscriptions_by_session,
        )
        .await;
        file_touch.clear_session(client_session_id).await;
    }

    {
        let mut signals = shutdown_signals.write().await;
        signals.remove(client_session_id);
    }
    remove_background_tool_signal(client_session_id);
    remove_session_interrupt_queue(soft_interrupt_queues, client_session_id).await;

    drop(connections);
    event_handle.abort();
    Ok(None)
}

#[cfg(test)]
#[path = "window_closure_tests.rs"]
mod window_closure_tests;

#[cfg(test)]
#[path = "client_disconnect_grace_tests.rs"]
mod grace_tests;

#[cfg(test)]
mod tests {
    use super::{DisconnectDisposition, disconnect_disposition, disconnected_while_processing};

    #[test]
    fn quit_cleanup_selects_the_whole_spawn_tree_and_its_running_tasks() {
        use super::{SwarmMember, running_task_ids, session_descendants};
        use std::collections::{HashMap, HashSet};
        let member = |id: &str, parent: Option<&str>| {
            let (event_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            SwarmMember {
                session_id: id.to_string(),
                event_tx,
                event_txs: HashMap::new(),
                working_dir: None,
                swarm_id: Some("swarm".to_string()),
                swarm_enabled: true,
                status: "running".to_string(),
                detail: None,
                task_label: None,
                friendly_name: None,
                report_back_to_session_id: parent.map(str::to_string),
                latest_completion_report: None,
                role: "agent".to_string(),
                joined_at: std::time::Instant::now(),
                last_status_change: std::time::Instant::now(),
                is_headless: parent.is_some(),
                output_tail: None,
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: crate::protocol::SwarmMemberRuntime::default(),
            }
        };
        let members: HashMap<String, SwarmMember> = [
            member("root", None),
            member("child", Some("root")),
            member("grandchild", Some("child")),
            member("other", None),
            member("other_child", Some("other")),
        ]
        .into_iter()
        .map(|m| (m.session_id.clone(), m))
        .collect();
        let mut tree = session_descendants(&members, "root");
        tree.sort();
        assert_eq!(tree, ["child", "grandchild"]);
        assert!(session_descendants(&members, "grandchild").is_empty());

        let task = |id: &str, session: &str, status: &str| -> crate::background::TaskStatusFile {
            serde_json::from_value(serde_json::json!({
                "task_id": id, "tool_name": "bash", "session_id": session,
                "status": status, "started_at": "2026-01-01T00:00:00Z",
            }))
            .unwrap()
        };
        let tasks = [
            task("t1", "root", "running"),
            task("t2", "grandchild", "running"),
            task("t3", "root", "completed"),
            task("t4", "other", "running"),
        ];
        let owners: HashSet<&str> = ["root", "child", "grandchild"].into_iter().collect();
        assert_eq!(running_task_ids(&tasks, &owners), ["t1", "t2"]);
    }

    #[test]
    fn idle_disconnect_is_closed() {
        assert_eq!(disconnect_disposition(false), DisconnectDisposition::Closed);
    }

    #[tokio::test]
    async fn completed_task_overrides_stale_processing_flag() {
        let task = tokio::spawn(async {});
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            disconnect_disposition(disconnected_while_processing(true, Some(&task))),
            DisconnectDisposition::Closed
        );
    }

    #[tokio::test]
    async fn unfinished_task_is_processing_even_without_cached_flag() {
        let task = tokio::spawn(std::future::pending::<()>());
        assert!(disconnected_while_processing(false, Some(&task)));
        task.abort();
        assert!(disconnected_while_processing(true, None));
        assert!(!disconnected_while_processing(false, None));
    }

    #[test]
    fn running_disconnect_without_reload_is_crash() {
        let _guard = crate::storage::lock_test_env();
        crate::server::clear_reload_marker();
        assert_eq!(disconnect_disposition(true), DisconnectDisposition::Crashed);
    }

    #[test]
    fn running_disconnect_during_reload_is_expected() {
        let _guard = crate::storage::lock_test_env();
        let runtime = tempfile::TempDir::new().expect("create runtime dir");
        crate::env::set_var("JCODE_RUNTIME_DIR", runtime.path());
        crate::server::clear_reload_marker();
        crate::server::write_reload_state(
            "test-request",
            "test-hash",
            crate::server::ReloadPhase::Starting,
            None,
        );
        assert_eq!(
            disconnect_disposition(true),
            DisconnectDisposition::Reloading
        );
        assert_eq!(disconnect_disposition(false), DisconnectDisposition::Closed);
        crate::server::clear_reload_marker();
        crate::env::remove_var("JCODE_RUNTIME_DIR");
    }

    #[test]
    fn running_disconnect_during_recent_socket_ready_reload_is_expected() {
        let _guard = crate::storage::lock_test_env();
        let runtime = tempfile::TempDir::new().expect("create runtime dir");
        crate::env::set_var("JCODE_RUNTIME_DIR", runtime.path());
        crate::server::clear_reload_marker();
        crate::server::write_reload_state(
            "test-request",
            "test-hash",
            crate::server::ReloadPhase::SocketReady,
            None,
        );
        assert_eq!(
            disconnect_disposition(true),
            DisconnectDisposition::Reloading
        );
        crate::server::clear_reload_marker();
        crate::env::remove_var("JCODE_RUNTIME_DIR");
    }
}
