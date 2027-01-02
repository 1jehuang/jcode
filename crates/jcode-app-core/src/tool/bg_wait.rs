//! Foreground wait checkpoints and event-driven multi-task waits.
use super::{ToolContext, is_terminal, require_wait_receipt, task_label, task_wait_reason};
use crate::background;
use crate::bus::{BackgroundTaskStalled, BackgroundTaskStatus, Bus, BusEvent};
use anyhow::Result;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::Instant;

fn oldest_running_secs(tasks: &[background::TaskStatusFile]) -> u64 {
    let now = Utc::now();
    tasks
        .iter()
        .filter(|task| !is_terminal(&task.status))
        .filter_map(|task| {
            let Ok(start) = task.started_at.parse::<DateTime<Utc>>() else {
                return None;
            };
            // A clock adjustment cannot make a task older than it is.
            Some((now - start).num_seconds().max(0) as u64)
        })
        .max()
        .unwrap_or(0)
}

/// Match the first two command reviews (5m, 15m), then keep a blocked
/// model's gaps at 10m even as idle notifications back off. Anchor to task
/// age so short waits don't reset the clock. One deadline per group, fixed
/// on entry: a completion or a status rescan must not slide it forward.
pub(super) fn review_after(tasks: &[background::TaskStatusFile]) -> Duration {
    let age = oldest_running_secs(tasks);
    let first = background::REVIEW_AFTER.as_secs();
    let gap = 2 * first;
    Duration::from_secs(if age < first {
        first - age
    } else {
        gap - (age - first) % gap
    })
}

pub(super) fn review_note(tasks: &[background::TaskStatusFile], waited: Duration) -> String {
    let seconds = waited.as_secs();
    let age = oldest_running_secs(tasks);
    let total = if age > seconds {
        format!(
            ", longest active task running {}m {}s total",
            age / 60,
            age % 60
        )
    } else {
        String::new()
    };
    format!(
        "Long wait review: waited {}m {}s{total}. Only the wait ended. Background work continues.\n\
         Before waiting again, check progress or `bg tail`. What is taking the time? \
         Look for a faster approach or do independent work now. If an external dependency \
         really blocks you, identify the next signal and use a completion wake or a bounded wait. \
         Do not restart healthy work.\n\n",
        seconds / 60,
        seconds % 60
    )
}

/// Events only prompt a fresh status read. Explicit local waits can include
/// other sessions' tasks, so match the persisted owner, not the caller.
async fn wait_for_task_change(
    events: &mut crate::bus::BusReceiver,
    tasks: &[background::TaskStatusFile],
    return_on_progress: bool,
    recheck_at: Instant,
) -> Option<BackgroundTaskStalled> {
    let timer = tokio::time::sleep_until(recheck_at);
    tokio::pin!(timer);
    loop {
        let event = tokio::select! {
            biased;
            _ = &mut timer => return None,
            event = events.recv() => event,
        };
        let matches = |id: &str, owner: &str| {
            tasks
                .iter()
                .any(|task| task.task_id == id && task.session_id == owner)
        };
        match event {
            Ok(BusEvent::BackgroundTaskCompleted(e)) if matches(&e.task_id, &e.session_id) => {
                return None;
            }
            Ok(BusEvent::BackgroundTaskProgress(e))
                if return_on_progress && matches(&e.task_id, &e.session_id) =>
            {
                return None;
            }
            Ok(BusEvent::BackgroundTaskStalled(e)) if matches(&e.task_id, &e.session_id) => {
                return Some(e);
            }
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Lagged(_)) => return None,
            Err(broadcast::error::RecvError::Closed) => {
                timer.await;
                return None;
            }
        }
    }
}

pub(super) async fn wait_snapshot(
    manager: &background::BackgroundTaskManager,
    ctx: &ToolContext,
    task_ids: &[String],
) -> Result<Vec<background::TaskStatusFile>> {
    let mut tasks = Vec::new();
    let mut missing = None;
    for task_id in task_ids {
        if let Some(task) = manager.status(task_id).await {
            require_wait_receipt(ctx, &task)?;
            tasks.push(task);
        } else {
            // A later UnknownToolOutcome must take precedence over a missing file.
            missing.get_or_insert(task_id);
        }
    }
    if let Some(id) = missing {
        anyhow::bail!("Task not found: {id}");
    }
    Ok(tasks)
}

pub(super) async fn wait_many(
    manager: &background::BackgroundTaskManager,
    ctx: &ToolContext,
    task_ids: &[String],
    max_wait: Duration,
    return_on_progress: bool,
    mode: &str,
) -> Result<(String, Vec<background::TaskStatusFile>)> {
    let start = Instant::now();
    let deadline = start + max_wait;
    let mut review_at = None;
    let mut watchdog: Option<BackgroundTaskStalled> = None;
    // Subscribe before reading any status so changes during the scan queue up.
    let mut events = Bus::global().subscribe();
    let mut initial_progress = None;
    let mut wait_guard = None;

    loop {
        let tasks = wait_snapshot(manager, ctx, task_ids).await?;

        if mode == "first_failure"
            && tasks
                .iter()
                .any(|task| matches!(task.status, BackgroundTaskStatus::Failed))
        {
            return Ok(("first_failure".to_string(), tasks));
        }
        if mode != "any" && tasks.iter().all(|task| is_terminal(&task.status)) {
            return Ok(("all_finished".to_string(), tasks));
        }
        if mode == "any" && tasks.iter().any(|task| is_terminal(&task.status)) {
            return Ok(("any_finished".to_string(), tasks));
        }
        if return_on_progress {
            let baseline = initial_progress.get_or_insert_with(|| {
                tasks
                    .iter()
                    .filter_map(|task| task.progress.clone().map(|p| (task.task_id.clone(), p)))
                    .collect::<HashMap<_, _>>()
            });
            if tasks
                .iter()
                .any(|task| task.progress.as_ref() != baseline.get(&task.task_id))
            {
                return Ok(("progress".to_string(), tasks));
            }
        }

        if let Some(event) = watchdog.take()
            && tasks.iter().any(|task| {
                task.task_id == event.task_id
                    && task.session_id == event.session_id
                    && !is_terminal(&task.status)
            })
        {
            let reason = if event.elapsed_review {
                "elapsed_review"
            } else {
                "stalled"
            };
            return Ok((reason.into(), tasks));
        }
        let review = *review_at.get_or_insert_with(|| start + review_after(&tasks));
        if review <= deadline && Instant::now() >= review {
            return Ok(("elapsed_review".into(), tasks));
        }
        if Instant::now() >= deadline {
            return Ok(("timeout".to_string(), tasks));
        }
        wait_guard.get_or_insert_with(|| {
            let running: Vec<_> = tasks
                .iter()
                .filter(|task| !is_terminal(&task.status))
                .collect();
            let reason = match running.as_slice() {
                [task] => task_wait_reason(task),
                _ => format!(
                    "Waiting for {} background tasks: {}",
                    running.len(),
                    running
                        .iter()
                        .map(|task| task_label(task))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            };
            crate::wait_registry::register(&ctx.session_id, &reason)
        });
        // Detached and other-process tasks may never publish locally.
        // Keep their one-second reconciliation, with a slower safety net when
        // every running task is known to this manager.
        let fallback = if !events.is_closed() {
            manager.wait_recheck_interval(&tasks)
        } else {
            Duration::from_secs(1)
        };
        let recheck_at = deadline.min(review).min(Instant::now() + fallback);
        watchdog = wait_for_task_change(&mut events, &tasks, return_on_progress, recheck_at).await;
    }
}

#[cfg(test)]
#[path = "bg_wait_tests.rs"]
mod tests;
