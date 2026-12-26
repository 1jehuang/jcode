use super::*;

#[cfg(test)]
mod tests;

/// How long a reload waits for in-flight in-process background tasks to finish
/// before aborting them.
const RELOAD_TASK_GRACE: Duration = Duration::from_secs(10);

impl BackgroundTaskManager {
    /// Abort every live in-process task before an exec-based server reload.
    ///
    /// `exec` replaces the process image without running destructors, so
    /// without this the spawned task futures simply vanish: their
    /// `kill_on_drop` children (e.g. cargo builds) are never killed and keep
    /// running orphaned, and their status files stay `Running` until the next
    /// process's reconcile sweep happens to notice. Aborting the handles here
    /// drops the futures (killing children) and persisting a terminal
    /// `Failed` status makes the interruption deterministic and immediately
    /// visible to `bg wait`/`bg status` and self-dev queue reconciliation.
    ///
    /// Returns the number of tasks finalized.
    pub async fn abort_live_tasks_for_reload(&self) -> usize {
        self.abort_live_tasks_for_reload_with_grace(RELOAD_TASK_GRACE)
            .await
    }

    /// Like [`Self::abort_live_tasks_for_reload`], but first gives live
    /// in-process tasks up to `grace` to finish on their own. A reload is
    /// server-wide, so without this one session's reload killed other
    /// sessions' short in-flight work (codemode calls, swarm sends, quick
    /// auto-backgrounded tools) mid side effect. Running Bash commands are
    /// passed to the next process image instead. Self-dev build/test tasks
    /// are not waited for: the reload is usually triggered by one of them.
    pub async fn abort_live_tasks_for_reload_with_grace(&self, grace: Duration) -> usize {
        // Commands that can cross the reload do not need the grace period.
        let kept = self.hand_off_commands().await;
        if kept > 0 {
            crate::logging::info(&format!(
                "Keeping {kept} background command(s) running across the reload"
            ));
        }
        let drained = self.drain_live_tasks_for_reload(grace).await;
        let tasks: Vec<RunningTask> = {
            let mut map = self.tasks.write().await;
            map.drain().map(|(_, task)| task).collect()
        };
        let mut finalized = 0;
        let mut pending_completions = Vec::new();

        for task in tasks {
            task.handle.abort();
            // Wait (bounded) for the aborted future to actually drop, so
            // kill_on_drop children are killed before the upcoming exec.
            match tokio::time::timeout(Duration::from_secs(2), task.handle).await {
                Ok(Ok(Ok(_))) => {}
                Ok(Ok(Err(error))) => crate::logging::warn(&format!(
                    "Background task returned an error during reload: {error:#}"
                )),
                Ok(Err(error)) if error.is_cancelled() => {}
                Ok(Err(error)) => {
                    crate::logging::warn(&format!("Background task failed during reload: {error}"))
                }
                Err(error) => crate::logging::warn(&format!(
                    "Background task did not stop before reload: {error}"
                )),
            }

            let (notify_flag, wake_flag) = *task.delivery_flags.borrow();
            let prior_status = self.read_status_file(&task.status_path).await;
            // If the task won the race and finished naturally, keep its real
            // terminal status instead of stamping it as interrupted.
            if prior_status
                .as_ref()
                .is_some_and(|status| status.status != BackgroundTaskStatus::Running)
            {
                continue;
            }
            let remote_bash = is_hosted_bash(&task.tool_name, &task.session_id);
            let wake_flag = wake_flag && !remote_bash;
            let error = if remote_bash {
                lost_bash_receipt("The gateway reloaded before receiving the command result.")
            } else {
                "Interrupted by server reload: the owning server process was replaced before the task finished".to_string()
            };
            let mut final_status = TaskStatusFile {
                task_id: task.task_id,
                tool_name: task.tool_name,
                display_name: prior_status
                    .as_ref()
                    .and_then(|status| status.display_name.clone())
                    .or(task.display_name),
                session_id: task.session_id,
                status: BackgroundTaskStatus::Failed,
                exit_code: None,
                error: Some(error.clone()),
                started_at: task.started_at_rfc3339,
                completed_at: Some(chrono::Utc::now().to_rfc3339()),
                duration_secs: Some(task.started_at.elapsed().as_secs_f64()),
                pid: None,
                owner_pid: Some(std::process::id()),
                owner_instance: Some(model::process_instance_token().to_string()),
                detached: false,
                notify: notify_flag,
                wake: wake_flag,
                progress: prior_status
                    .as_ref()
                    .and_then(|status| status.progress.clone()),
                event_history: match prior_status {
                    Some(status) => status.event_history,
                    None => Vec::new(),
                },
                stall_wake_seconds: None,
            };
            push_task_event(
                &mut final_status,
                terminal_event_record(BackgroundTaskStatus::Failed, None, Some(&error)),
            );
            Self::write_status_file(&task.status_path, &final_status).await;
            if notify_flag || wake_flag {
                pending_completions.push(BackgroundTaskCompleted {
                    task_id: final_status.task_id.clone(),
                    tool_name: final_status.tool_name.clone(),
                    display_name: final_status.display_name.clone(),
                    session_id: final_status.session_id.clone(),
                    status: BackgroundTaskStatus::Failed,
                    exit_code: None,
                    output_preview: error.clone(),
                    output_file: self
                        .output_dir
                        .join(format!("{}.output", final_status.task_id)),
                    duration_secs: final_status.duration_secs.unwrap_or(0.0),
                    notify: notify_flag,
                    wake: wake_flag,
                });
            }
            finalized += 1;
        }

        pending_completions.extend(drained);
        if !pending_completions.is_empty() {
            self.persist_pending_completions(pending_completions).await;
        }

        finalized
    }

    pub(super) async fn persist_pending_completions(
        &self,
        completions: Vec<BackgroundTaskCompleted>,
    ) {
        let pending_path = self.output_dir.join("reload-pending-completions.json");
        let persist = async {
            let mut existing = read_pending_completions(&pending_path).await?;
            existing.extend(completions);
            crate::storage::write_json(&pending_path, &existing)
        }
        .await;
        if let Err(error) = persist {
            crate::logging::warn(&format!("Cannot persist reload completions: {error:#}"));
        }
    }

    /// Wait (bounded) for live non-selfdev tasks to finish naturally. Returns
    /// completions for tasks that finished during the grace window and asked
    /// for notify/wake, so they are redelivered after reload instead of being
    /// lost with the shut-down sessions.
    async fn drain_live_tasks_for_reload(&self, grace: Duration) -> Vec<BackgroundTaskCompleted> {
        type Snapshot = (
            String,
            String,
            Option<String>,
            String,
            PathBuf,
            (bool, bool),
        );
        let snapshot: Vec<Snapshot> = {
            let map = self.tasks.read().await;
            map.values()
                .filter(|task| !task.tool_name.starts_with("selfdev"))
                .map(|task| {
                    (
                        task.task_id.clone(),
                        task.tool_name.clone(),
                        task.display_name.clone(),
                        task.session_id.clone(),
                        task.status_path.clone(),
                        *task.delivery_flags.borrow(),
                    )
                })
                .collect()
        };
        if snapshot.is_empty() || grace.is_zero() {
            return Vec::new();
        }
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            let still_running = {
                let map = self.tasks.read().await;
                snapshot.iter().any(|(id, ..)| map.contains_key(id))
            };
            if !still_running || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let mut completions = Vec::new();
        let map = self.tasks.read().await;
        for (task_id, tool_name, display_name, session_id, status_path, (notify, wake)) in snapshot
        {
            if map.contains_key(&task_id) || !(notify || wake) {
                continue;
            }
            let Some(status) = self.read_status_file(&status_path).await else {
                continue;
            };
            if status.status == BackgroundTaskStatus::Running {
                continue;
            }
            // The snapshot predates the receipt loss and can still request a wake.
            let wake =
                wake && !(is_hosted_bash(&tool_name, &session_id) && status.outcome_unknown());
            let output_file = self.output_dir.join(format!("{task_id}.output"));
            let output = match tokio::fs::read_to_string(&output_file).await {
                Ok(output) => output,
                Err(error) => {
                    crate::logging::debug(&format!(
                        "Reloaded task output unavailable: {}",
                        error.kind()
                    ));
                    String::new()
                }
            };
            let output_preview = status.completion_preview(output);
            completions.push(BackgroundTaskCompleted {
                task_id,
                tool_name,
                display_name: status.display_name.or(display_name),
                session_id,
                status: status.status,
                exit_code: status.exit_code,
                output_preview,
                output_file,
                duration_secs: status.duration_secs.unwrap_or(0.0),
                notify,
                wake,
            });
        }
        completions
    }

    /// Drain any reload-interrupted background task completions persisted for
    /// `session_id` before `exec` replaced the previous server process.
    pub async fn take_reload_pending_completions(
        &self,
        session_id: &str,
    ) -> Vec<BackgroundTaskCompleted> {
        let pending_path = self.output_dir.join("reload-pending-completions.json");
        let entries = match read_pending_completions(&pending_path).await {
            Ok(entries) => entries,
            Err(error) => {
                // Preserve unreadable/corrupt data for diagnosis rather than deleting it.
                crate::logging::warn(&format!("Cannot load reload completions: {error:#}"));
                return Vec::new();
            }
        };
        let (matched, remaining): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|entry| entry.session_id == session_id);
        if matched.is_empty() {
            return Vec::new();
        }
        let update = if remaining.is_empty() {
            tokio::fs::remove_file(&pending_path)
                .await
                .map_err(anyhow::Error::from)
        } else {
            crate::storage::write_json(&pending_path, &remaining)
        };
        if let Err(error) = update {
            crate::logging::warn(&format!("Cannot drain reload completions: {error:#}"));
            return Vec::new();
        }
        matched
    }
}

async fn read_pending_completions(path: &std::path::Path) -> Result<Vec<BackgroundTaskCompleted>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}
