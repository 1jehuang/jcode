//! A hosted request can outlive the model's reply, not its turn lease. Only
//! new, committed dependencies can park it. Persisted history cannot authorize
//! another request, and a task shared by several todos produces one receipt.
use crate::background::BackgroundTaskEventKind;
use crate::bus::{BackgroundTaskStatus, Bus, BusEvent};
use crate::todo::{self, TodoGoal, TodoItem};
use anyhow::Result;
use jcode_agent_runtime::SoftInterruptQueue;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

const MAX_LISTEN: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(super) struct Listeners(Mutex<State>);

#[derive(Default)]
struct State {
    pending: BTreeSet<String>,
    delivered: BTreeSet<String>,
    deadline: Option<Instant>,
}

tokio::task_local! {
    pub(super) static CURRENT: Arc<Listeners>;
}

fn eligible(todos: &[TodoItem], goals: &[TodoGoal]) -> BTreeSet<String> {
    todos
        .iter()
        .filter(|t| {
            todo::is_incomplete_todo(t)
                && !todo::todo_requires_user_auth(t)
                && !todo::todo_goal_cannot_complete(t, goals)
        })
        .flat_map(|t| t.waiting_on.iter())
        .filter(|id| !id.starts_with(todo::await_dependency::ID_PREFIX))
        .cloned()
        .collect()
}

/// Called under the todo write lock, after validation and persistence. The
/// coordinator explicitly scopes both its model loop and its spawned todo tool.
pub(crate) fn committed(
    previous: &[TodoItem],
    old_goals: &[TodoGoal],
    todos: &[TodoItem],
    goals: &[TodoGoal],
) -> bool {
    CURRENT
        .try_with(|listeners| {
            let old = eligible(previous, old_goals);
            let current = eligible(todos, goals);
            let mut state = listeners.0.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.retain(|id| current.contains(id));
            let mut added = false;
            for id in current.difference(&old) {
                if !state.delivered.contains(id) {
                    added |= state.pending.insert(id.clone());
                }
            }
            added && state.deadline.is_none_or(|end| Instant::now() < end)
        })
        .unwrap_or(false)
}

pub(crate) fn armed() -> bool {
    CURRENT
        .try_with(|l| {
            let state = l.0.lock().unwrap_or_else(|e| e.into_inner());
            !state.pending.is_empty() && state.deadline.is_none_or(|end| Instant::now() < end)
        })
        .unwrap_or(false)
}

pub(crate) fn can_wait_after(stop_reason: Option<&str>) -> bool {
    armed()
        && stop_reason.is_none_or(|reason| {
            ["stop", "end_turn", "completed"]
                .iter()
                .any(|normal| reason.trim().eq_ignore_ascii_case(normal))
        })
}

pub(crate) async fn wait(session: &str, queue: SoftInterruptQueue) -> Result<()> {
    let Ok(listeners) = CURRENT.try_with(Arc::clone) else {
        return Ok(());
    };
    let deadline = {
        let mut state = listeners.0.lock().unwrap_or_else(|e| e.into_inner());
        *state
            .deadline
            .get_or_insert_with(|| Instant::now() + MAX_LISTEN)
    };
    let session = session.to_owned();
    let inbox = queue.clone();
    let notice = jcode_serverless::gateway::park_for_todo_event(async move {
        let signal = listen(crate::background::global(), &listeners, &session, &inbox);
        match tokio::time::timeout_at(deadline, signal).await {
            Ok(result) => result,
            Err(_) => Ok(Some("Todo listener expired after one hour. This is not evidence of completion. Report unverified steps; do not restart the verifier automatically.".into())),
        }
    }).await?;
    if let Some(message) = notice {
        super::swarm::deliver(&queue, message);
    }
    Ok(())
}

async fn listen(
    manager: &crate::background::BackgroundTaskManager,
    listeners: &Listeners,
    session: &str,
    queue: &SoftInterruptQueue,
) -> Result<Option<String>> {
    // Subscribe before the first status read. An event only invalidates the
    // snapshot: never inject bus data or arbitrary command output as a prompt.
    let mut events = Bus::global().subscribe();
    let mut refresh_plan = true;
    let mut wait_guard = None;
    loop {
        let input = crate::wait_registry::user_input_arrived(session);
        if !queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return Ok(None);
        }
        if refresh_plan {
            let active = eligible(&todo::load_todos(session)?, &todo::load_goals(session)?);
            let mut state = listeners.0.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.retain(|id| active.contains(id));
            refresh_plan = false;
        }
        let ids = listeners
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .clone();
        if ids.is_empty() {
            return Ok(None);
        }
        let mut running = Vec::new();
        let mut settled = Vec::new();
        for id in &ids {
            let Some(task) = manager
                .dependency_status(session, id)
                .await
                .filter(|t| t.session_id == session && t.task_id == *id && !t.outcome_unknown())
            else {
                // Use only the ID from this plan, never another owner's status
                // or the worker's diagnostic. This is a notice, not a retry.
                settled.push((id, None));
                continue;
            };
            // Completion before registration needs an immediate receipt even
            // with the default wake=false. An explicit later opt-out wins.
            if !task.wake
                && task
                    .event_history
                    .iter()
                    .any(|event| event.kind == BackgroundTaskEventKind::DeliveryUpdated)
            {
                continue;
            }
            if task.status == BackgroundTaskStatus::Running {
                if task.wake {
                    running.push(task);
                }
            } else {
                settled.push((id, Some(task)));
            }
        }
        if !settled.is_empty() {
            let mut state = listeners.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut receipt = String::new();
            for (id, task) in settled {
                if state.pending.remove(id) && state.delivered.insert(id.clone()) {
                    let Some(task) = task else {
                        receipt.push_str(&format!(
                            "\n{id}: outcome unknown. Verify on the original device. Do not rerun automatically."
                        ));
                        continue;
                    };
                    let exit = task
                        .exit_code
                        .map_or_else(|| "not reported".to_string(), |code| code.to_string());
                    receipt.push_str(&format!(
                        "\n{}: {:?} (exit: {exit})",
                        task.task_id, task.status
                    ));
                }
            }
            if !receipt.is_empty() {
                return Ok(Some(format!(
                    "Todo background verifier update:{receipt}\nCheck the result with bg and verify the actual condition before updating dependent todos. This is not user approval."
                )));
            }
        }
        if running.is_empty() {
            return Ok(None);
        }
        wait_guard.get_or_insert_with(|| {
            crate::wait_registry::register(session, "Waiting for a todo verifier")
        });
        // Reconcile missed broadcasts and detached jobs like `bg wait`. No
        // provider calls while sleeping, and new human input takes priority.
        let fallback = tokio::time::sleep(manager.wait_recheck_interval(&running));
        tokio::pin!(fallback);
        tokio::pin!(input);
        loop {
            tokio::select! {
                biased;
                _ = &mut input => break,
                _ = &mut fallback => break,
                event = events.recv() => match event {
                    Ok(BusEvent::BackgroundTaskCompleted(e)) if e.session_id == session && ids.contains(&e.task_id) => break,
                    Ok(BusEvent::TodoStateStored(id)) if id == session => { refresh_plan = true; break; }
                    Err(RecvError::Lagged(_)) => { refresh_plan = true; break; }
                    Err(RecvError::Closed) => return Ok(None),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "todo_event_tests.rs"]
mod tests;
