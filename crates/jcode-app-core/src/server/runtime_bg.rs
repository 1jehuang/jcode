//! `/bg`: list or stop this session's running background tasks without going
//! through the model, which may itself be blocked (a busy turn, or a task that
//! holds the model). Interrupting a turn never stops these tasks.

use crate::background::TaskStatusFile;
use anyhow::{Result, bail};
use std::time::Duration;

const USAGE: &str = "Usage: /bg (list) | /bg stop <number|task_id|all>";

pub(super) async fn execute(session_id: &str, args: &[String]) -> Result<(serde_json::Value, String)> {
    let manager = crate::background::global();
    let running = running_for_session(manager.list().await, session_id);
    match args.first().map(String::as_str) {
        None | Some("list") => {
            let message = if running.is_empty() {
                "No background tasks running in this session.".to_string()
            } else {
                let mut out = String::from("Background tasks running in this session:\n");
                for (index, task) in running.iter().enumerate() {
                    out.push_str(&format!("{}. {} ({})\n", index + 1, label(task), task.task_id));
                }
                out.push_str("Stop one with /bg stop <number>, or all with /bg stop all.");
                out
            };
            let ids: Vec<&str> = running.iter().map(|task| task.task_id.as_str()).collect();
            Ok((serde_json::json!({ "running": ids }), message))
        }
        Some("stop") => {
            let Some(target) = args.get(1) else { bail!(USAGE) };
            let targets = select(&running, target)?;
            let mut stopped = Vec::new();
            for task in targets {
                if manager.cancel_with_grace(&task.task_id, Duration::from_millis(400)).await? {
                    stopped.push(format!("{} ({})", label(task), task.task_id));
                }
            }
            let message = if stopped.is_empty() {
                "Nothing stopped: the task already finished.".to_string()
            } else {
                format!("Stopped: {}", stopped.join(", "))
            };
            Ok((serde_json::json!({ "stopped": stopped }), message))
        }
        _ => bail!(USAGE),
    }
}

/// This session's running tasks, oldest first, so list numbers stay stable.
fn running_for_session(tasks: Vec<TaskStatusFile>, session_id: &str) -> Vec<TaskStatusFile> {
    let mut running: Vec<TaskStatusFile> = tasks
        .into_iter()
        .filter(|task| {
            task.session_id == session_id
                && matches!(task.status, crate::bus::BackgroundTaskStatus::Running)
        })
        .collect();
    running.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    running
}

/// `all`, a 1-based list number, or an exact task id. Only this session's tasks.
fn select<'a>(running: &'a [TaskStatusFile], target: &str) -> Result<Vec<&'a TaskStatusFile>> {
    if target == "all" {
        if running.is_empty() {
            bail!("No background tasks running in this session.");
        }
        return Ok(running.iter().collect());
    }
    if let Ok(number) = target.parse::<usize>()
        && let Some(task) = number.checked_sub(1).and_then(|index| running.get(index))
    {
        return Ok(vec![task]);
    }
    match running.iter().find(|task| task.task_id == target) {
        Some(task) => Ok(vec![task]),
        None => bail!("No running task '{target}' in this session. See /bg for the list."),
    }
}

fn label(task: &TaskStatusFile) -> String {
    crate::message::background_task_display_label(&task.tool_name, task.display_name.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, session: &str, started: &str, running: bool) -> TaskStatusFile {
        let mut task: TaskStatusFile = serde_json::from_value(serde_json::json!({
            "task_id": id, "tool_name": "bash", "session_id": session,
            "status": if running { "running" } else { "completed" },
            "started_at": started,
        }))
        .expect("minimal task status");
        task.display_name = Some(format!("job {id}"));
        task
    }

    #[test]
    fn selects_only_this_sessions_running_tasks_by_number_id_or_all() {
        let running = running_for_session(
            vec![
                task("b", "s1", "2026-01-01T00:00:02Z", true),
                task("a", "s1", "2026-01-01T00:00:01Z", true),
                task("c", "s2", "2026-01-01T00:00:00Z", true),
                task("d", "s1", "2026-01-01T00:00:00Z", false),
            ],
            "s1",
        );
        let ids = |tasks: Vec<&TaskStatusFile>| tasks.iter().map(|t| t.task_id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(running.iter().collect()), ["a", "b"]);
        assert_eq!(ids(select(&running, "2").unwrap()), ["b"]);
        assert_eq!(ids(select(&running, "a").unwrap()), ["a"]);
        assert_eq!(ids(select(&running, "all").unwrap()), ["a", "b"]);
        assert!(select(&running, "c").is_err(), "another session's task");
        assert!(select(&running, "3").is_err());
        assert!(select(&running, "0").is_err());
    }
}
