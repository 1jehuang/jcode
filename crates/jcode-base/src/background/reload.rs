use super::*;

#[cfg(test)]
#[path = "reload/tests.rs"]
mod tests;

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
        let tasks: Vec<RunningTask> = {
            let mut map = self.tasks.write().await;
            let tasks: Vec<_> = map.drain().map(|(_, task)| task).collect();
            let mut held = self
                .held_deliveries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for task in &tasks {
                held.remove(&task.task_id);
            }
            tasks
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

            // An aborted async owner may still have a blocking publication in flight.
            let status_guard = Arc::new(self.progress_updates.clone().lock_owned().await);
            let (notify_flag, wake_flag) = *task.delivery_flags.borrow();
            let prior_status = self.read_status_file(&task.status_path).await;
            let was_running = prior_status
                .as_ref()
                .is_none_or(|status| status.status == BackgroundTaskStatus::Running);
            let error = "Interrupted by server reload: the owning server process was replaced before the task finished".to_string();
            let mut final_status = match prior_status {
                Some(status) if status.status != BackgroundTaskStatus::Running => status,
                prior_status => TaskStatusFile {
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
                },
            };
            if was_running {
                push_task_event(
                    &mut final_status,
                    terminal_event_record(BackgroundTaskStatus::Failed, None, Some(&error)),
                );
                Self::write_status_file(
                    &task.status_path,
                    &final_status,
                    Some(Arc::clone(&status_guard)),
                )
                .await;
                finalized += 1;
            }
            if notify_flag || wake_flag {
                let output_preview = if was_running {
                    error.clone()
                } else {
                    match fs::read_to_string(self.output_path_for(&final_status.task_id)).await {
                        Ok(output) if output.len() > 500 => {
                            format!("{}...", crate::util::truncate_str(&output, 500))
                        }
                        Ok(output) => output,
                        Err(error) => {
                            crate::logging::debug(&format!(
                                "Cannot read reload completion output: {error}"
                            ));
                            final_status.error.clone().unwrap_or_else(|| {
                                format!("Cannot read reload completion output: {error}")
                            })
                        }
                    }
                };
                pending_completions.push(BackgroundTaskCompleted {
                    task_id: final_status.task_id.clone(),
                    tool_name: final_status.tool_name.clone(),
                    display_name: final_status.display_name.clone(),
                    session_id: final_status.session_id.clone(),
                    status: final_status.status.clone(),
                    exit_code: final_status.exit_code,
                    output_preview,
                    output_file: self
                        .output_dir
                        .join(format!("{}.output", final_status.task_id)),
                    duration_secs: final_status.duration_secs.unwrap_or(0.0),
                    notify: notify_flag,
                    wake: wake_flag,
                });
            }
        }

        if !pending_completions.is_empty() {
            let pending_path = self.output_dir.join("reload-pending-completions.json");
            let persist = async {
                let mut existing = read_pending_completions(&pending_path).await?;
                existing.extend(pending_completions);
                crate::storage::write_json(&pending_path, &existing)
            }
            .await;
            if let Err(error) = persist {
                crate::logging::warn(&format!("Cannot persist reload completions: {error:#}"));
            }
        }

        finalized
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
