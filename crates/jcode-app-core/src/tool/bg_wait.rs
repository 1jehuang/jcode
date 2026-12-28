//! Multi-task waits consume task events, not a fixed-rate status scan.
use super::{ToolContext, is_terminal, require_wait_receipt, task_label, task_wait_reason};
use crate::background;
use crate::bus::{BackgroundTaskStatus, Bus, BusEvent};
use anyhow::Result;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::Instant;

/// Events only prompt a fresh status read. Explicit local waits can include
/// other sessions' tasks, so match the persisted owner, not the caller.
async fn wait_for_task_change(
    events: &mut crate::bus::BusReceiver,
    tasks: &[background::TaskStatusFile],
    return_on_progress: bool,
    recheck_at: Instant,
) {
    let timer = tokio::time::sleep_until(recheck_at);
    tokio::pin!(timer);
    loop {
        let event = tokio::select! {
            biased;
            _ = &mut timer => return,
            event = events.recv() => event,
        };
        let (task_id, session_id) = match event {
            Ok(BusEvent::BackgroundTaskCompleted(event)) => (event.task_id, event.session_id),
            Ok(BusEvent::BackgroundTaskProgress(event)) if return_on_progress => {
                (event.task_id, event.session_id)
            }
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Lagged(_)) => return,
            Err(broadcast::error::RecvError::Closed) => return timer.await,
        };
        if tasks
            .iter()
            .any(|task| task.task_id == task_id && task.session_id == session_id)
        {
            return;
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
    let deadline = Instant::now() + max_wait;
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
        let recheck_at = deadline.min(Instant::now() + fallback);
        wait_for_task_change(&mut events, &tasks, return_on_progress, recheck_at).await;
    }
}

#[cfg(test)]
#[path = "bg_wait_tests.rs"]
mod tests;
