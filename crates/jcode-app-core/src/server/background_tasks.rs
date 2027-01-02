#[path = "background_tasks/peer_messages.rs"]
mod peer_messages;
pub(super) use peer_messages::{dispatch_peer_message, run_pending_peer_messages};

use super::live_turn::{LiveTurnSwarmContext, run_live_turn_if_idle};
use super::state::SwarmEvent;
use super::{
    SessionAgents, SessionInterruptQueues, SwarmMember, fanout_session_event,
    queue_soft_interrupt_for_session,
};
use crate::message::{
    format_background_task_notification_markdown, format_background_task_progress_markdown,
};
use crate::protocol::{NotificationType, ServerEvent};
use jcode_agent_runtime::SoftInterruptSource;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::{RwLock, broadcast};

/// Whether at least one session is currently in the "running" state, i.e.
/// actively streaming/processing a turn. This is the same signal that drives
/// the Waybar "N streaming" indicator.
pub(super) async fn any_session_streaming(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> bool {
    let members = swarm_members.read().await;
    members.values().any(|member| member.status == "running")
}

/// Publication before a transfer already owns a reservation in the bus
/// envelope. Publication during its fence is queued without one, so dispatch
/// waits and then checks durable ownership before touching runtime state.
pub(super) async fn admit_runtime_delivery(
    event: &crate::bus::BusEvent,
) -> Option<crate::runtime_activity::ActivityReservation> {
    let activity = match event.runtime_session_id() {
        Some(session) => {
            crate::runtime_activity::global()
                .enter_session(session)
                .await
        }
        None => crate::runtime_activity::global().enter_global().await,
    };
    if let Some(session) = event.runtime_session_id() {
        match super::group_transfer::read_transfer_lease(session) {
            Ok(None) => {}
            Ok(Some(lease)) if lease.is_here() => {}
            Ok(Some(_)) => return None,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Cannot admit runtime callback for {session}: {error}"
                ));
                return None;
            }
        }
    }
    Some(activity)
}

/// Deliver completions that a reload kept for `session_id`, now that it is
/// attached again. Waits a moment so that a turn interrupted by the same
/// reload continues first and the completion joins it.
pub(super) fn redeliver_after_reload(session_id: &str) {
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        for completed in crate::background::global()
            .take_reload_pending_completions(&session_id)
            .await
        {
            crate::bus::Bus::global()
                .publish(crate::bus::BusEvent::BackgroundTaskCompleted(completed));
        }
    });
}

async fn emit_external_wake(
    session_id: &str,
    reason: &str,
    notification: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> bool {
    if crate::config::config().server.wake_mode != crate::config::WakeMode::External {
        return false;
    }
    crate::mobile_push::notify(
        crate::mobile_push::PushKind::Wake,
        session_id,
        None,
        notification,
        None,
    );
    let _ = fanout_session_event(
        swarm_members,
        session_id,
        ServerEvent::WakeRequested {
            session_id: session_id.to_string(),
            reason: reason.to_string(),
            notification: notification.to_string(),
        },
    )
    .await;
    true
}

#[expect(
    clippy::too_many_arguments,
    reason = "background task completion needs session, interrupt, and swarm status state"
)]
pub(super) async fn dispatch_background_task_completion(
    task: &crate::bus::BackgroundTaskCompleted,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    event_history: &Arc<RwLock<VecDeque<SwarmEvent>>>,
    event_counter: &Arc<AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    let notification = format_background_task_notification_markdown(task);

    let notified = fanout_session_event(
        swarm_members,
        &task.session_id,
        ServerEvent::Notification {
            from_session: "background_task".to_string(),
            from_name: Some("background task".to_string()),
            notification_type: NotificationType::Message {
                scope: Some(
                    if task.notify {
                        "background_task"
                    } else {
                        "background_activity"
                    }
                    .to_string(),
                ),
                channel: None,
                tldr: None,
            },
            message: notification.clone(),
        },
    )
    .await
        > 0;
    if !notified {
        crate::logging::warn(&format!(
            "Failed to notify attached clients for background task completion on session {}",
            task.session_id
        ));
    }

    let undelivered = if task.wake {
        !emit_external_wake(
            &task.session_id,
            "background_task_completed",
            &notification,
            swarm_members,
        )
        .await
        && !run_live_turn_if_idle(
            &task.session_id,
            &notification,
            Some(
                "A background task for this session just finished. Review the completion message and continue if useful."
                    .to_string(),
            ),
            sessions,
            LiveTurnSwarmContext::new(
                swarm_members,
                swarms_by_id,
                event_history,
                event_counter,
                swarm_event_tx,
            ),
        )
        .await
        && !queue_soft_interrupt_for_session(
            &task.session_id,
            notification.clone(),
            false,
            SoftInterruptSource::BackgroundTask,
            soft_interrupt_queues,
            sessions,
        )
        .await
    } else {
        task.notify && !notified
    };
    if !undelivered {
        return;
    }
    if crate::background::global().was_resumed(&task.task_id) {
        // The command crossed a reload and finished before its session
        // reconnected. Resuming the session delivers this again.
        crate::background::global()
            .keep_completion_for_resume(task.clone())
            .await;
    } else if task.wake {
        crate::logging::warn(&format!(
            "Failed to deliver background task completion to session {}",
            task.session_id
        ));
    }
}

/// Deliver a stall-watchdog wake for a background task that has gone quiet.
///
/// Mirrors completion delivery: optionally notify attached clients, then wake
/// an idle agent or queue a soft interrupt for a busy one. The task is still
/// running; the message tells the agent to inspect and decide.
#[expect(
    clippy::too_many_arguments,
    reason = "background task stall delivery needs session, interrupt, and swarm status state"
)]
pub(super) async fn dispatch_background_task_stalled(
    task: &crate::bus::BackgroundTaskStalled,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    event_history: &Arc<RwLock<VecDeque<SwarmEvent>>>,
    event_counter: &Arc<AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    let notification = crate::message::format_background_task_stalled_markdown(task);

    if task.notify
        && fanout_session_event(
            swarm_members,
            &task.session_id,
            ServerEvent::Notification {
                from_session: "background_task".to_string(),
                from_name: Some("background task".to_string()),
                notification_type: NotificationType::Message {
                    scope: Some("background_task".to_string()),
                    channel: None,
                    tldr: None,
                },
                message: notification.clone(),
            },
        )
        .await
            == 0
    {
        crate::logging::warn(&format!(
            "Failed to notify attached clients for background task stall on session {}",
            task.session_id
        ));
    }

    if task.wake
        && !emit_external_wake(
            &task.session_id,
            if task.elapsed_review { "background_task_elapsed_review" } else { "background_task_stalled" },
            &notification,
            swarm_members,
        )
        .await
        && !run_live_turn_if_idle(
            &task.session_id,
            &notification,
            Some(if task.elapsed_review {
                "Review elapsed runtime and diagnose any avoidable delay. Leave healthy work running without restarting it.".to_string()
            } else {
                "A background task for this session has produced no output or progress for its stall window. Inspect it and decide whether to keep waiting, fix it, or cancel it."
                    .to_string()
            }),
            sessions,
            LiveTurnSwarmContext::new(
                swarm_members,
                swarms_by_id,
                event_history,
                event_counter,
                swarm_event_tx,
            )
            .for_stall(task),
        )
        .await
        && !queue_soft_interrupt_for_session(
            &task.session_id,
            notification.clone(),
            false,
            SoftInterruptSource::BackgroundTask,
            soft_interrupt_queues,
            sessions,
        )
        .await
    {
        crate::logging::warn(&format!(
            "Failed to deliver background task stall to session {}",
            task.session_id
        ));
    }
}

/// Deliver the result of a backgrounded `swarm await_members` watcher to the
/// requesting session. Mirrors background-task completion delivery: optionally
/// notify attached clients, then wake an idle agent or queue a soft interrupt
/// for a busy one.
#[expect(
    clippy::too_many_arguments,
    reason = "swarm await completion needs session, interrupt, and swarm status state"
)]
pub(super) async fn dispatch_swarm_await_completion(
    event: &crate::bus::SwarmAwaitCompleted,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    event_history: &Arc<RwLock<VecDeque<SwarmEvent>>>,
    event_counter: &Arc<AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    if event.notify
        && fanout_session_event(
            swarm_members,
            &event.session_id,
            ServerEvent::Notification {
                from_session: "swarm".to_string(),
                from_name: Some("swarm await".to_string()),
                notification_type: NotificationType::Message {
                    scope: Some("swarm_await".to_string()),
                    channel: None,
                    tldr: None,
                },
                message: event.notification.clone(),
            },
        )
        .await
            == 0
    {
        crate::logging::warn(&format!(
            "Failed to notify attached clients for swarm await completion on session {}",
            event.session_id
        ));
    }

    if !event.wake {
        return;
    }

    if emit_external_wake(
        &event.session_id,
        "swarm_await_completed",
        &event.notification,
        swarm_members,
    )
    .await
    {
        return;
    }

    if !run_live_turn_if_idle(
        &event.session_id,
        &event.notification,
        Some(
            "A swarm await you started just resolved. Review the result and continue if useful."
                .to_string(),
        ),
        sessions,
        LiveTurnSwarmContext::new(
            swarm_members,
            swarms_by_id,
            event_history,
            event_counter,
            swarm_event_tx,
        ),
    )
    .await
        && !queue_soft_interrupt_for_session(
            &event.session_id,
            event.notification.clone(),
            false,
            SoftInterruptSource::BackgroundTask,
            soft_interrupt_queues,
            sessions,
        )
        .await
    {
        crate::logging::warn(&format!(
            "Failed to deliver swarm await completion to session {}",
            event.session_id
        ));
    }
}

/// Completion is actionable even without an explicit await. Keep the UI card
/// emitted by the status transition, but deliver the full report to the model.
pub(super) async fn dispatch_swarm_worker_report(
    event: &crate::bus::SwarmWorkerReported,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm: LiveTurnSwarmContext,
) {
    // Do not revive a coordinator that the user explicitly stopped.
    if swarm
        .members
        .read()
        .await
        .get(&event.session_id)
        .is_none_or(|member| matches!(member.status.as_str(), "stopped" | "crashed" | "failed"))
    {
        return;
    }
    if emit_external_wake(
        &event.session_id,
        "swarm_worker_reported",
        &event.notification,
        &swarm.members,
    )
    .await
    {
        jcode_base::swarm_traffic::record(
            &event.worker_session_id,
            &event.session_id,
            true,
            &event.notification,
        );
        return;
    }
    if !run_live_turn_if_idle(
        &event.session_id,
        &event.notification,
        Some("A worker has reported back. Integrate its result and check the remaining todo plan. Reassign available workers to actionable work, or explicitly stop them if no work remains. Do not end coordination with an unfinished actionable plan just because this worker finished its chunk. Respect user cancellation and genuine external blockers.".to_string()),
        sessions,
        swarm,
    ).await {
        let queued = queue_soft_interrupt_for_session(
            &event.session_id,
            format!("{}\n\nIntegrate results. Continue actionable work or stop idle workers.", event.notification),
            false,
            SoftInterruptSource::System,
            soft_interrupt_queues,
            sessions,
        ).await;
        if !queued {
            crate::logging::warn("Could not queue worker report for coordinator session");
            return;
        }
    }
    jcode_base::swarm_traffic::record(
        &event.worker_session_id,
        &event.session_id,
        true,
        &event.notification,
    );
}

pub(super) async fn dispatch_background_task_progress(
    task: &crate::bus::BackgroundTaskProgressEvent,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let notification = format_background_task_progress_markdown(task);
    if fanout_session_event(
        swarm_members,
        &task.session_id,
        ServerEvent::Notification {
            from_session: "background_task".to_string(),
            from_name: Some("background task".to_string()),
            notification_type: NotificationType::Message {
                scope: Some("background_task".to_string()),
                channel: None,
                tldr: None,
            },
            message: notification,
        },
    )
    .await
        == 0
    {
        crate::logging::warn(&format!(
            "Failed to notify attached clients for background task progress on session {}",
            task.session_id
        ));
    }
}

/// Update a swarm worker's cached output tail and rebroadcast swarm status so
/// the coordinator's inline gallery can render the live viewport. The tail is
/// already capped by the producer; we only store and fan it out.
pub(super) async fn dispatch_swarm_output_tail(
    tail: &crate::bus::SwarmOutputTail,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
) {
    let swarm_id = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(&tail.session_id) else {
            return;
        };
        member.output_tail = Some(tail.tail.clone());
        member.swarm_id.clone()
    };
    if let Some(swarm_id) = swarm_id {
        super::swarm::broadcast_swarm_status(&swarm_id, swarm_members, swarms_by_id).await;
    }
}

/// Update a swarm member's aggregate todo progress (completed/total) and a
/// compact snapshot of the items themselves from a `TodoUpdated` bus event,
/// then rebroadcast swarm status so coordinators see the counter move and the
/// focused inline panel can list what the agent is working through. Only the
/// counts and capped display essentials cross the swarm boundary.
pub(super) async fn dispatch_swarm_todo_progress(
    event: &crate::bus::TodoEvent,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
) {
    let total = event.todos.len() as u32;
    let completed = event
        .todos
        .iter()
        .filter(|t| t.status == "completed")
        .count() as u32;
    let progress = if total == 0 {
        None
    } else {
        Some((completed, total))
    };
    let mut items = compact_todo_items(&event.todos);
    let (statuses, blocked_reason) = todo_runtime_projection(&event.todos);

    let swarm_id = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(&event.session_id) else {
            return;
        };
        // Keep tool activity attached while the same todo remains active. A
        // transition to a different active item starts a fresh intent history.
        let old_active = member
            .todo_items
            .iter()
            .find(|item| item.status == "in_progress");
        let new_active = items.iter_mut().find(|item| item.status == "in_progress");
        if let (Some(old), Some(new)) = (old_active, new_active)
            && old.content == new.content
        {
            new.tool_intents = old.tool_intents.clone();
        }
        if member.todo_progress == progress
            && member.todo_items == items
            && member.runtime.todo_statuses == statuses
            && member.runtime.todo_blocked_reason == blocked_reason
        {
            return; // no change, skip the broadcast
        }
        member.todo_progress = progress;
        member.todo_items = items;
        member.runtime.todo_statuses = statuses;
        member.runtime.todo_blocked_reason = blocked_reason;
        member.swarm_id.clone()
    };
    if let Some(swarm_id) = swarm_id {
        super::swarm::broadcast_swarm_status(&swarm_id, swarm_members, swarms_by_id).await;
    }
}

/// Mirror a worker's three most recent agent-provided tool intents beneath its
/// active todo. Running/completed/error events update the same correlated row.
pub(super) async fn dispatch_swarm_tool_activity(
    event: &crate::bus::ToolEvent,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
) {
    let swarm_id = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(&event.session_id) else {
            return;
        };
        if !update_active_todo_tool(&mut member.todo_items, event) {
            return;
        }
        member.swarm_id.clone()
    };

    if let Some(swarm_id) = swarm_id {
        super::swarm::broadcast_swarm_status(&swarm_id, swarm_members, swarms_by_id).await;
    }
}

pub(super) async fn dispatch_swarm_runtime_status(
    event: &crate::bus::SubagentStatus,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
) {
    let Some(model) = event
        .model
        .as_ref()
        .filter(|model| !model.trim().is_empty())
    else {
        return;
    };
    let swarm_id = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(&event.session_id) else {
            return;
        };
        if member.runtime.model.as_ref() == Some(model) {
            return;
        }
        member.runtime.model = Some(model.clone());
        member.swarm_id.clone()
    };
    if let Some(swarm_id) = swarm_id {
        super::swarm::broadcast_swarm_status(&swarm_id, swarm_members, swarms_by_id).await;
    }
}

pub(super) async fn dispatch_swarm_batch_progress(
    progress: &crate::bus::BatchProgress,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
) {
    if progress.total == 0 {
        return;
    }
    let swarm_id = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(&progress.session_id) else {
            return;
        };
        if !update_active_todo_batch_progress(&mut member.todo_items, progress) {
            return;
        }
        member.swarm_id.clone()
    };
    if let Some(swarm_id) = swarm_id {
        super::swarm::broadcast_swarm_status(&swarm_id, swarm_members, swarms_by_id).await;
    }
}

fn update_active_todo_batch_progress(
    todo_items: &mut [crate::protocol::SwarmTodoItem],
    progress: &crate::bus::BatchProgress,
) -> bool {
    let Some(tool) = todo_items
        .iter_mut()
        .find(|todo| todo.status == "in_progress")
        .and_then(|todo| {
            todo.tool_intents
                .iter_mut()
                .find(|tool| tool.tool_call_id == progress.tool_call_id)
        })
    else {
        return false;
    };
    let next = crate::protocol::SwarmToolProgress {
        current: progress.completed as u64,
        total: progress.total as u64,
        unit: Some("tools".to_string()),
    };
    if tool.progress.as_ref() == Some(&next) {
        return false;
    }
    tool.progress = Some(next);
    true
}

fn update_active_todo_tool(
    todo_items: &mut [crate::protocol::SwarmTodoItem],
    event: &crate::bus::ToolEvent,
) -> bool {
    let Some(intent) = event
        .intent
        .as_deref()
        .map(str::trim)
        .filter(|intent| !intent.is_empty())
    else {
        return false;
    };
    let Some(active) = todo_items
        .iter_mut()
        .find(|item| item.status == "in_progress")
    else {
        return false;
    };

    let status = event.status.as_str().to_string();
    if let Some(existing) = active
        .tool_intents
        .iter_mut()
        .find(|tool| tool.tool_call_id == event.tool_call_id)
    {
        existing.tool_name = event.tool_name.clone();
        existing.intent = cap_chars(intent, SWARM_TOOL_INTENT_CAP);
        existing.status = status;
    } else {
        active.tool_intents.push(crate::protocol::SwarmToolIntent {
            tool_call_id: event.tool_call_id.clone(),
            tool_name: event.tool_name.clone(),
            intent: cap_chars(intent, SWARM_TOOL_INTENT_CAP),
            status,
            progress: None,
        });
        if active.tool_intents.len() > SWARM_TOOL_INTENTS_CAP {
            active
                .tool_intents
                .drain(..active.tool_intents.len() - SWARM_TOOL_INTENTS_CAP);
        }
    }
    true
}

/// Max todo entries mirrored across the swarm status boundary per member.
const SWARM_TODO_ITEMS_CAP: usize = 12;
/// Max characters per mirrored todo entry.
const SWARM_TODO_CONTENT_CAP: usize = 120;
const SWARM_TOOL_INTENTS_CAP: usize = 3;
const SWARM_TOOL_INTENT_CAP: usize = 120;

fn todo_display_status(todo: &crate::todo::TodoItem) -> String {
    if crate::todo::todo_requires_user_auth(todo) {
        "requires_user_auth".into()
    } else {
        todo.status.clone()
    }
}

/// The worker as a whole is paused for the user only when every unfinished
/// item needs authorization. Independent pending/running work stays actionable.
pub(super) fn todo_runtime_projection(
    todos: &[crate::todo::TodoItem],
) -> (Vec<String>, Option<String>) {
    let statuses = todos.iter().map(todo_display_status).collect();
    let unfinished: Vec<_> = todos
        .iter()
        .filter(|todo| crate::todo::is_incomplete_todo(todo))
        .collect();
    let reason = (!unfinished.is_empty()
        && unfinished
            .iter()
            .all(|todo| crate::todo::todo_requires_user_auth(todo)))
    .then(|| {
        unfinished
            .iter()
            .filter_map(|todo| todo.requires_user_auth.as_ref())
            .map(|required| required.reason.trim().to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })
    .map(|reason| format!("Needs your login: {reason}"));
    (statuses, reason)
}

/// Build the capped, display-only todo snapshot that crosses the swarm
/// boundary. Prefers showing the active window: everything from the first
/// non-completed item onward, then backfills with the most recent completed
/// items if there is room left in the cap.
pub(super) fn compact_todo_items(
    todos: &[crate::todo::TodoItem],
) -> Vec<crate::protocol::SwarmTodoItem> {
    let first_open = todos
        .iter()
        .position(|t| t.status != "completed")
        .unwrap_or_else(|| todos.len().saturating_sub(SWARM_TODO_ITEMS_CAP));
    // Show a little completed context above the active window when possible.
    let start = first_open.saturating_sub(2);
    todos
        .iter()
        .skip(start)
        .take(SWARM_TODO_ITEMS_CAP)
        .map(|t| crate::protocol::SwarmTodoItem {
            content: cap_chars(&t.content, SWARM_TODO_CONTENT_CAP),
            status: todo_display_status(t),
            tool_intents: Vec::new(),
        })
        .collect()
}

fn cap_chars(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        return s.to_string();
    }
    let mut out: String = s.chars().take(cap.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub(super) async fn dispatch_ui_activity(
    activity: &crate::bus::UiActivity,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    if activity.message.trim().is_empty() {
        return;
    }
    let Some(session_id) = activity.session_id.as_deref() else {
        return;
    };

    if fanout_session_event(
        swarm_members,
        session_id,
        ServerEvent::Notification {
            from_session: "jcode".to_string(),
            from_name: Some("Jcode".to_string()),
            notification_type: NotificationType::Message {
                scope: Some(activity.kind.scope().to_string()),
                channel: None,
                tldr: None,
            },
            message: activity.message.clone(),
        },
    )
    .await
        == 0
    {
        crate::logging::warn(&format!(
            "Failed to notify attached clients for UI activity on session {}",
            session_id
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{BatchProgress, ToolEvent, ToolStatus};

    #[tokio::test]
    async fn silent_background_completion_fanouts_lifecycle_only() {
        let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let member = SwarmMember {
            session_id: "silent-session".into(),
            event_tx,
            event_txs: HashMap::new(),
            working_dir: None,
            swarm_id: None,
            swarm_enabled: true,
            status: "idle".into(),
            detail: None,
            task_label: None,
            friendly_name: None,
            report_back_to_session_id: None,
            latest_completion_report: None,
            role: "agent".into(),
            joined_at: std::time::Instant::now(),
            last_status_change: std::time::Instant::now(),
            is_headless: false,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: Default::default(),
        };
        let members = Arc::new(RwLock::new(HashMap::from([(
            "silent-session".into(),
            member,
        )])));
        let sessions = Arc::new(super::super::session_manager::SessionManager::new());
        let queues = Arc::new(RwLock::new(HashMap::new()));
        let (swarm_tx, _) = broadcast::channel(8);
        let task = crate::bus::BackgroundTaskCompleted {
            task_id: "silent-completion".into(),
            tool_name: "bash".into(),
            display_name: None,
            session_id: "silent-session".into(),
            status: crate::bus::BackgroundTaskStatus::Completed,
            exit_code: Some(0),
            output_preview: "done".into(),
            output_file: "silent.output".into(),
            duration_secs: 1.0,
            notify: false,
            wake: false,
        };
        dispatch_background_task_completion(
            &task,
            &sessions,
            &queues,
            &members,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(VecDeque::new())),
            &Arc::new(AtomicU64::new(0)),
            &swarm_tx,
        )
        .await;
        let ServerEvent::Notification {
            notification_type,
            message,
            ..
        } = events
            .try_recv()
            .expect("silent lifecycle must reach attached client")
        else {
            panic!("expected lifecycle notification");
        };
        assert!(
            matches!(notification_type, NotificationType::Message { scope: Some(scope), .. } if scope == "background_activity")
        );
        let completed =
            crate::message::parse_background_task_notification_markdown(&message).unwrap();
        assert_eq!(completed.task_id, task.task_id);
        assert!(
            events.try_recv().is_err(),
            "silent completion must not request wake"
        );
        assert!(queues.read().await.is_empty());
    }

    #[tokio::test]
    async fn swarm_todo_statuses_include_items_outside_detail_window() {
        let (event_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let member = SwarmMember {
            session_id: "worker".into(),
            event_tx,
            event_txs: HashMap::new(),
            working_dir: None,
            swarm_id: None,
            swarm_enabled: true,
            status: "running".into(),
            detail: None,
            task_label: None,
            friendly_name: None,
            report_back_to_session_id: None,
            latest_completion_report: None,
            role: "agent".into(),
            joined_at: std::time::Instant::now(),
            last_status_change: std::time::Instant::now(),
            is_headless: true,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: Default::default(),
        };
        let members = Arc::new(RwLock::new(HashMap::from([("worker".into(), member)])));
        let swarms = Arc::new(RwLock::new(HashMap::new()));
        let mut event = crate::bus::TodoEvent {
            session_id: "worker".into(),
            todos: (0..20)
                .map(|i| crate::todo::TodoItem {
                    id: i.to_string(),
                    content: format!("Step {i}"),
                    status: "pending".into(),
                    ..Default::default()
                })
                .collect(),
        };
        dispatch_swarm_todo_progress(&event, &members, &swarms).await;
        {
            let guard = members.read().await;
            let worker = &guard["worker"];
            assert_eq!(worker.todo_items.len(), SWARM_TODO_ITEMS_CAP);
            assert_eq!(worker.runtime.todo_statuses.len(), 20);
        }
        // Same counts and same capped detail snapshot, but a different status
        // outside the window must still reach clients.
        event.todos[19].status = "in_progress".into();
        dispatch_swarm_todo_progress(&event, &members, &swarms).await;
        assert_eq!(
            members.read().await["worker"].runtime.todo_statuses[19],
            "in_progress"
        );
        for todo in &mut event.todos {
            todo.requires_user_auth = Some(crate::todo::TodoUserAuth {
                reason: "Required data is permanently unavailable".into(),
            });
        }
        dispatch_swarm_todo_progress(&event, &members, &swarms).await;
        {
            let members = members.read().await;
            let runtime = &members["worker"].runtime;
            assert!(
                runtime
                    .todo_statuses
                    .iter()
                    .all(|s| s == "requires_user_auth")
            );
            assert!(
                runtime
                    .todo_blocked_reason
                    .as_deref()
                    .unwrap()
                    .contains("Required data is permanently unavailable")
            );
            assert_eq!(members["worker"].todo_items[0].status, "requires_user_auth");
        }
        event.todos[19].requires_user_auth = None;
        dispatch_swarm_todo_progress(&event, &members, &swarms).await;
        assert!(
            members.read().await["worker"]
                .runtime
                .todo_blocked_reason
                .is_none(),
            "independent in-progress work prevents a worker-wide pause"
        );
    }

    fn tool(id: &str, intent: &str, status: ToolStatus) -> ToolEvent {
        ToolEvent {
            session_id: "worker".into(),
            message_id: "message".into(),
            tool_call_id: id.into(),
            tool_name: "bash".into(),
            status,
            intent: Some(intent.into()),
            title: None,
        }
    }

    #[test]
    fn active_todo_keeps_last_three_tool_intents_and_updates_status_in_place() {
        let mut items = vec![crate::protocol::SwarmTodoItem {
            content: "test token refresh flow".into(),
            status: "in_progress".into(),
            tool_intents: Vec::new(),
        }];

        for id in ["one", "two", "three", "four"] {
            assert!(update_active_todo_tool(
                &mut items,
                &tool(id, &format!("intent {id}"), ToolStatus::Running),
            ));
        }
        let intents = &items[0].tool_intents;
        assert_eq!(intents.len(), 3);
        assert_eq!(intents[0].tool_call_id, "two");
        assert_eq!(intents[2].tool_call_id, "four");

        assert!(update_active_todo_tool(
            &mut items,
            &tool("four", "intent four", ToolStatus::Completed),
        ));
        assert_eq!(items[0].tool_intents.len(), 3);
        assert_eq!(items[0].tool_intents[2].status, "completed");
    }

    #[test]
    fn tool_intent_is_ignored_without_an_active_todo() {
        let mut items = vec![crate::protocol::SwarmTodoItem {
            content: "done".into(),
            status: "completed".into(),
            tool_intents: Vec::new(),
        }];
        assert!(!update_active_todo_tool(
            &mut items,
            &tool("one", "irrelevant", ToolStatus::Running),
        ));
        assert!(items[0].tool_intents.is_empty());
    }

    #[test]
    fn batch_progress_updates_the_correlated_active_tool() {
        let mut items = vec![crate::protocol::SwarmTodoItem {
            content: "run targeted tests".into(),
            status: "in_progress".into(),
            tool_intents: vec![crate::protocol::SwarmToolIntent {
                tool_call_id: "batch-1".into(),
                tool_name: "batch".into(),
                intent: "Run targeted authentication tests".into(),
                status: "running".into(),
                progress: None,
            }],
        }];
        let progress = BatchProgress {
            session_id: "worker".into(),
            tool_call_id: "batch-1".into(),
            completed: 27,
            total: 43,
            last_completed: Some("read".into()),
            running: Vec::new(),
            subcalls: Vec::new(),
        };

        assert!(update_active_todo_batch_progress(&mut items, &progress));
        let captured = items[0].tool_intents[0]
            .progress
            .as_ref()
            .expect("progress captured");
        assert_eq!((captured.current, captured.total), (27, 43));
        assert!(!update_active_todo_batch_progress(&mut items, &progress));
    }
}
