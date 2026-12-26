//! Background task execution manager
//!
//! Allows tools to run in the background and notify the agent when complete.
//! Uses file-based storage for crash resilience + event channel for real-time notifications.

use crate::bus::{
    BackgroundTaskCompleted, BackgroundTaskProgress, BackgroundTaskProgressEvent,
    BackgroundTaskStatus, Bus, BusEvent,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock, watch};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant as TokioInstant, MissedTickBehavior};

mod elapsed_review;
mod handoff;
mod model;
mod ownership;
mod preview;
#[cfg(test)]
mod preview_tests;
mod progress;
mod scoped;
#[path = "background/stall_watchdog.rs"]
mod stall_watchdog;

pub use handoff::{CommandHandoff, HandoffOffer, PipeHandoff, ReloadedCommand, ReloadedTasks};
pub use model::{
    BackgroundCleanupResult, BackgroundTaskEventKind, BackgroundTaskEventRecord,
    BackgroundTaskInfo, BackgroundTaskWaitReason, BackgroundTaskWaitResult,
    RunningBackgroundProgress, TaskResult, TaskStatusFile, format_progress_display,
    format_progress_summary, render_progress_bar,
};
use model::{
    EXIT_MARKER_PREFIX, RunningTask, normalize_delivery, progress_equivalent,
    progress_event_record, progress_wait_reason, push_task_event, task_dir, terminal_event_record,
};

/// Stopping the owner of a receipt need not stop the underlying process.
pub enum CancelOutcome {
    NotRunning,
    Cancelled,
    StoppedWaiting,
}

// For in-process tasks the gateway owns a receipt, not the device shell.
fn is_hosted_bash(tool_name: &str, session_id: &str) -> bool {
    tool_name == "bash" && session_id.contains("::")
}

fn lost_bash_receipt(reason: &str) -> String {
    jcode_tool_types::UnknownToolOutcome::new(format!(
        "{reason} The command may still be running on the device. Do not rerun it."
    ))
    .to_string()
}

/// Manages background task execution
pub struct BackgroundTaskManager {
    tasks: Arc<RwLock<HashMap<String, RunningTask>>>,
    /// Serializes status updates, including completion and delivery flag capture,
    /// so stale Running snapshots cannot replace terminal status.
    progress_updates: Arc<Mutex<()>>,
    /// Live stall watchdogs by task id. Each entry is a spawned monitor that
    /// fires a [`BusEvent::BackgroundTaskStalled`] after its task produces no
    /// output bytes and no progress events for the configured window.
    stall_watchdogs: Arc<RwLock<HashMap<String, JoinHandle<()>>>>,
    /// Status files already seen in a terminal state by [`Self::sweep`]. A
    /// finished task never runs again, so the periodic sweep skips them.
    settled: Arc<Mutex<std::collections::HashSet<PathBuf>>>,
    /// Makes noticing a detached exit and reporting it one step, so two
    /// readers cannot both report it or lose its exit code to each other.
    detached_exit: Arc<Mutex<()>>,
    /// Detached commands started or inherited by this process.
    detached: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Tasks inherited from the previous process image.
    resumed: std::sync::Mutex<std::collections::HashSet<String>>,
    output_dir: PathBuf,
}

impl BackgroundTaskManager {
    /// Create a manager rooted at a specific output directory.
    ///
    /// Primarily for tests; production code should use [`global`].
    pub fn with_output_dir(output_dir: PathBuf) -> Self {
        if let Err(error) = std::fs::create_dir_all(&output_dir) {
            crate::logging::warn(&format!(
                "Cannot create background task output directory {}: {error}",
                output_dir.display()
            ));
        }
        Self {
            tasks: Arc::new(RwLock::new(HashMap::new())),
            progress_updates: Arc::new(Mutex::new(())),
            stall_watchdogs: Arc::new(RwLock::new(HashMap::new())),
            settled: Arc::new(Mutex::new(std::collections::HashSet::new())),
            detached_exit: Arc::new(Mutex::new(())),
            detached: Default::default(),
            resumed: Default::default(),
            output_dir,
        }
    }

    /// Create a new background task manager
    pub fn new() -> Self {
        Self::with_output_dir(task_dir())
    }

    /// Generate a short, unique task ID
    fn generate_task_id() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        const TASK_ID_ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string();
        let rand_part: String = (0..4)
            .map(|_| {
                let idx = (rand::random::<u8>() as usize) % TASK_ID_ALPHABET.len();
                TASK_ID_ALPHABET[idx] as char
            })
            .collect();
        let suffix = &timestamp[timestamp.len().saturating_sub(6)..];
        format!("{suffix}{rand_part}")
    }

    pub fn output_path_for(&self, task_id: &str) -> PathBuf {
        self.output_dir.join(format!("{task_id}.output"))
    }

    pub fn status_path_for(&self, task_id: &str) -> PathBuf {
        self.output_dir.join(format!("{task_id}.status.json"))
    }

    fn publish_task_started_activity(
        task_id: &str,
        tool_name: &str,
        display_name: Option<&str>,
        session_id: &str,
        _notify: bool,
    ) {
        // Lifecycle visibility is independent of transcript delivery and agent wake.
        let label = crate::message::background_task_display_label(tool_name, display_name);
        let safe_label = label.replace('`', "'");
        Bus::global().publish(BusEvent::UiActivity(crate::bus::UiActivity::background(
            Some(session_id.to_string()),
            format!(
                "**Background task started** `{}` · `{}`\n\nJcode is running this in the background. Progress, checkpoints, and completion will appear here.",
                task_id, safe_label
            ),
            Some(format!("Background task started · {}", label)),
        )));
    }

    fn status_duration_secs(started_at: &str, completed_at: DateTime<Utc>) -> Option<f64> {
        DateTime::parse_from_rfc3339(started_at)
            .ok()
            .and_then(|started| (completed_at - started.with_timezone(&Utc)).to_std().ok())
            .map(|duration| duration.as_secs_f64())
    }

    fn parse_exit_code_from_output(output: &str) -> Option<i32> {
        output.lines().rev().find_map(|line| {
            let trimmed = line.trim();
            let suffix = trimmed.strip_prefix(EXIT_MARKER_PREFIX)?;
            let suffix = suffix.strip_suffix(" ---")?;
            suffix.trim().parse::<i32>().ok()
        })
    }

    async fn read_status_file(&self, path: &std::path::Path) -> Option<TaskStatusFile> {
        let content = fs::read_to_string(path).await.ok()?;
        serde_json::from_str(&content).ok()
    }

    async fn write_status_file(path: &std::path::Path, status: &TaskStatusFile) {
        if let Err(error) = Self::replace_status_file(path, status).await {
            crate::logging::warn(&format!("Cannot update {}: {error}", path.display()));
        }
    }

    // Readers (including other processes) must see either complete snapshot.
    // A truncate-and-write lets wait() mistake an empty file for a missing task.
    async fn replace_status_file(path: &std::path::Path, status: &TaskStatusFile) -> Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing status directory"))?
            .to_owned();
        let json = serde_json::to_vec_pretty(status)?;
        let mut staged = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
            use std::io::Write;
            // Use a regular file, not Windows' FILE_ATTRIBUTE_TEMPORARY.
            let mut tmp =
                tempfile::Builder::new().make_in(dir, |p| std::fs::File::create_new(p))?;
            tmp.write_all(&json)?;
            Ok(tmp.into_temp_path())
        })
        .await??;
        // Commit under the caller's update lock, not in an uncancellable worker
        // that could overwrite a later cancellation. std supports open readers
        // on modern Windows via FileRenameInfoEx.
        std::fs::rename(&staged, path)?;
        staged.disable_cleanup(true);
        Ok(())
    }

    async fn finalize_detached_status_if_needed(
        &self,
        mut status: TaskStatusFile,
        status_path: &std::path::Path,
    ) -> TaskStatusFile {
        if status.status != BackgroundTaskStatus::Running || !status.detached {
            return status;
        }

        let Some(pid) = status.pid else {
            return status;
        };

        // The task directory is shared by every server on the machine. Only
        // the parent can read the exit code, and only its bus reaches the
        // session that is waiting, so leave the exit for the owner to report.
        if status.owner_pid.is_some_and(|owner| {
            owner != std::process::id() && crate::platform::is_process_running(owner)
        }) {
            return status;
        }
        let _exit = self.detached_exit.lock().await;
        match self.read_status_file(status_path).await {
            Some(current) if current.status == BackgroundTaskStatus::Running => status = current,
            Some(current) => return current,
            None => {}
        }

        let reaped_exit = crate::platform::try_reap_child_process(pid).ok().flatten();

        if reaped_exit.is_none() && crate::platform::is_process_running(pid) {
            return status;
        }

        let output_path = self.output_path_for(&status.task_id);
        let output = fs::read_to_string(&output_path).await.unwrap_or_default();
        let exit_code = reaped_exit.or_else(|| Self::parse_exit_code_from_output(&output));
        let completed_at = Utc::now();
        let duration_secs = Self::status_duration_secs(&status.started_at, completed_at);
        let final_status = if matches!(exit_code, Some(0)) {
            BackgroundTaskStatus::Completed
        } else {
            BackgroundTaskStatus::Failed
        };
        let final_error = if matches!(final_status, BackgroundTaskStatus::Failed) {
            Some(match exit_code {
                Some(code) => format!("Command exited with code {}", code),
                None => "Detached command exited without a readable exit code".to_string(),
            })
        } else {
            None
        };

        status.status = final_status.clone();
        status.exit_code = exit_code;
        status.error = final_error.clone();
        status.completed_at = Some(completed_at.to_rfc3339());
        status.duration_secs = duration_secs;
        status.pid = Some(pid);
        push_task_event(
            &mut status,
            terminal_event_record(final_status.clone(), exit_code, final_error.as_deref()),
        );

        Self::write_status_file(status_path, &status).await;
        self.track_detached(&status.task_id, false);

        let output_preview = status.completion_preview(output);
        Bus::global().publish(BusEvent::BackgroundTaskCompleted(BackgroundTaskCompleted {
            task_id: status.task_id.clone(),
            tool_name: status.tool_name.clone(),
            display_name: status.display_name.clone(),
            session_id: status.session_id.clone(),
            status: final_status,
            exit_code,
            output_preview,
            output_file: output_path,
            duration_secs: duration_secs.unwrap_or_default(),
            notify: status.notify,
            wake: status.wake,
        }));

        status
    }

    /// True when a non-detached `Running` status file provably belongs to a
    /// process image that no longer exists, so no future can ever finalize it.
    ///
    /// Rules, deliberately conservative because the task dir is shared by
    /// every jcode process on the machine:
    /// - Terminal or detached files are never orphans here (detached
    ///   reconciliation is `finalize_detached_status_if_needed`).
    /// - A pid on a non-detached file means the command is being handed to
    ///   its owner's next process image. It is an orphan only if that owner
    ///   died on the way.
    /// - Files owned by this exact process image are never orphans: the
    ///   initial status file is written before the task lands in the live
    ///   map, so "Running + not in map + my instance" can simply mean the
    ///   task is still bootstrapping.
    /// - Files owned by this PID but a different instance token are orphans:
    ///   an exec-based reload replaced the process image, so the owning
    ///   future is gone even though the PID matches.
    /// - Files owned by another PID are orphans only once that process is
    ///   dead.
    /// - Files without owner metadata (written by older builds) are left
    ///   alone; only the explicit startup sweep in
    ///   [`Self::reconcile_orphaned_tasks`] handles those.
    fn status_is_reconcilable_orphan(status: &TaskStatusFile) -> bool {
        if status.status != BackgroundTaskStatus::Running || status.detached {
            return false;
        }
        let Some(owner_pid) = status.owner_pid else {
            return false;
        };
        if status.pid.is_some() {
            return !crate::platform::is_process_running(owner_pid);
        }
        if status.owner_instance.as_deref() == Some(model::process_instance_token()) {
            return false;
        }
        if owner_pid == std::process::id() {
            return true;
        }
        !crate::platform::is_process_running(owner_pid)
    }

    /// Finalize an orphaned non-detached `Running` status file as `Failed`.
    ///
    /// The owning process's task future died with the process (crash or
    /// exec-based server reload), so without this the file reads `Running`
    /// forever: `bg list`/`bg status` show a phantom task and `bg wait`
    /// blocks until its timeout.
    async fn finalize_orphaned_status_if_needed(
        &self,
        mut status: TaskStatusFile,
        status_path: &std::path::Path,
    ) -> TaskStatusFile {
        if !Self::status_is_reconcilable_orphan(&status) {
            return status;
        }
        // Belt and braces: never rewrite a task this process is executing.
        if self.is_live_task(&status.task_id) {
            return status;
        }

        let completed_at = Utc::now();
        let duration_secs = Self::status_duration_secs(&status.started_at, completed_at);
        let error = if is_hosted_bash(&status.tool_name, &status.session_id) {
            status.wake = false;
            lost_bash_receipt("The gateway exited before receiving the command result.")
        } else {
            "Task orphaned: the owning server process exited (reloaded or crashed) before the task finished"
                .to_string()
        };
        status.status = BackgroundTaskStatus::Failed;
        status.exit_code = None;
        status.error = Some(error.clone());
        status.completed_at = Some(completed_at.to_rfc3339());
        status.duration_secs = duration_secs;
        push_task_event(
            &mut status,
            terminal_event_record(BackgroundTaskStatus::Failed, None, Some(&error)),
        );
        Self::write_status_file(status_path, &status).await;

        let output_path = self.output_path_for(&status.task_id);
        let output = fs::read_to_string(&output_path).await.unwrap_or_default();
        let output_preview = status.completion_preview(output);
        Bus::global().publish(BusEvent::BackgroundTaskCompleted(BackgroundTaskCompleted {
            task_id: status.task_id.clone(),
            tool_name: status.tool_name.clone(),
            display_name: status.display_name.clone(),
            session_id: status.session_id.clone(),
            status: BackgroundTaskStatus::Failed,
            exit_code: None,
            output_preview,
            output_file: output_path,
            duration_secs: duration_secs.unwrap_or_default(),
            notify: status.notify,
            wake: status.wake,
        }));

        status
    }

    /// Startup/reload sweep: mark orphaned non-detached `Running` status
    /// files as `Failed` with a "server reloaded" note.
    ///
    /// Only owner-tagged files are considered, using the liveness rules of
    /// [`Self::status_is_reconcilable_orphan`]. Files without owner metadata
    /// (written by older builds, or by processes that legitimately still run
    /// them) are left untouched: the task dir is shared machine-wide, so
    /// without owner metadata there is no safe way to distinguish a phantom
    /// from another live process's task. Returns how many files were
    /// reconciled.
    pub async fn reconcile_orphaned_tasks(&self) -> usize {
        let mut reconciled = 0;
        let Ok(mut entries) = fs::read_dir(&self.output_dir).await else {
            return reconciled;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(status) = self.read_status_file(&path).await else {
                continue;
            };
            if !Self::status_is_reconcilable_orphan(&status) {
                continue;
            }
            if self.tasks.read().await.contains_key(&status.task_id) {
                continue;
            }
            self.finalize_orphaned_status_if_needed(status, &path).await;
            reconciled += 1;
        }
        reconciled
    }

    pub fn reserve_task_info(&self) -> BackgroundTaskInfo {
        let task_id = Self::generate_task_id();
        let output_file = self.output_path_for(&task_id);
        let status_file = self.status_path_for(&task_id);
        BackgroundTaskInfo {
            task_id,
            output_file,
            status_file,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Detached task registration mirrors persisted status fields and existing call sites"
    )]
    pub async fn register_detached_task(
        &self,
        info: &BackgroundTaskInfo,
        tool_name: &str,
        display_name: Option<String>,
        session_id: &str,
        pid: u32,
        started_at: &str,
        notify: bool,
        wake: bool,
    ) {
        let (notify, wake) = normalize_delivery(notify, wake);
        let status = TaskStatusFile {
            task_id: info.task_id.clone(),
            tool_name: tool_name.to_string(),
            display_name,
            session_id: session_id.to_string(),
            status: BackgroundTaskStatus::Running,
            exit_code: None,
            error: None,
            started_at: started_at.to_string(),
            completed_at: None,
            duration_secs: None,
            pid: Some(pid),
            // The parent, which alone can report the exit. It keeps this PID
            // across reloads. The process may still outlive it, so there is
            // no owning instance to reconcile against.
            owner_pid: Some(std::process::id()),
            owner_instance: None,
            detached: true,
            notify,
            wake,
            progress: None,
            event_history: Vec::new(),
            stall_wake_seconds: None,
        };
        Self::write_status_file(&info.status_file, &status).await;
        self.track_detached(&info.task_id, true);
        self.arm_elapsed_review(tool_name, &info.task_id);
        Self::publish_task_started_activity(
            &info.task_id,
            tool_name,
            status.display_name.as_deref(),
            session_id,
            notify,
        );
    }

    /// Spawn a background task
    ///
    /// The `execute_fn` receives the output file path and should write output there.
    /// It returns a TaskResult with exit code and optional error.
    pub async fn spawn<F, Fut>(
        &self,
        tool_name: &str,
        session_id: &str,
        execute_fn: F,
    ) -> BackgroundTaskInfo
    where
        F: FnOnce(PathBuf) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskResult>> + Send,
    {
        self.spawn_with_notify(tool_name, None, session_id, true, false, execute_fn)
            .await
    }

    /// Spawn a background task with explicit notify flag
    pub async fn spawn_with_notify<F, Fut>(
        &self,
        tool_name: &str,
        display_name: Option<String>,
        session_id: &str,
        notify: bool,
        wake: bool,
        execute_fn: F,
    ) -> BackgroundTaskInfo
    where
        F: FnOnce(PathBuf) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskResult>> + Send,
    {
        let status = self.new_running_status(tool_name, display_name, session_id, notify, wake);
        self.launch(status, false, None, execute_fn).await
    }

    /// Like [`Self::spawn_with_notify`], for a command that can be passed to
    /// the next process image when the server reloads.
    pub async fn spawn_with_handoff<F, Fut>(
        &self,
        tool_name: &str,
        display_name: Option<String>,
        session_id: &str,
        notify: bool,
        wake: bool,
        execute_fn: F,
    ) -> BackgroundTaskInfo
    where
        F: FnOnce(PathBuf, HandoffOffer) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskResult>> + Send,
    {
        let status = self.new_running_status(tool_name, display_name, session_id, notify, wake);
        let (handle, offer) = handoff::channel();
        self.launch(status, false, Some(handle), |path| execute_fn(path, offer))
            .await
    }

    /// Continue a task inherited from the previous process image, under the
    /// same ID, start time, delivery settings and history.
    pub async fn resume_with_handoff<F, Fut>(&self, status: TaskStatusFile, execute_fn: F)
    where
        F: FnOnce(PathBuf, HandoffOffer) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskResult>> + Send,
    {
        let (task_id, stall) = (status.task_id.clone(), status.stall_wake_seconds);
        let (handle, offer) = handoff::channel();
        self.launch(status, true, Some(handle), |path| execute_fn(path, offer))
            .await;
        if let Some(seconds) = stall {
            self.arm_stall_watchdog(&task_id, seconds).await;
        }
    }

    fn new_running_status(
        &self,
        tool_name: &str,
        display_name: Option<String>,
        session_id: &str,
        notify: bool,
        wake: bool,
    ) -> TaskStatusFile {
        let (notify, wake) = normalize_delivery(notify, wake);
        TaskStatusFile {
            task_id: Self::new_task_id(session_id),
            tool_name: tool_name.to_string(),
            display_name,
            session_id: session_id.to_string(),
            status: BackgroundTaskStatus::Running,
            exit_code: None,
            error: None,
            started_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            duration_secs: None,
            pid: None,
            owner_pid: Some(std::process::id()),
            owner_instance: Some(model::process_instance_token().to_string()),
            detached: false,
            notify,
            wake,
            progress: None,
            event_history: Vec::new(),
            stall_wake_seconds: None,
        }
    }

    async fn launch<F, Fut>(
        &self,
        mut initial_status: TaskStatusFile,
        resumed: bool,
        handoff: Option<handoff::HandoffHandle>,
        execute_fn: F,
    ) -> BackgroundTaskInfo
    where
        F: FnOnce(PathBuf) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskResult>> + Send,
    {
        let runtime_activity = crate::runtime_activity::global()
            .enter_session(&initial_status.session_id)
            .await;
        // Take ownership as this process image. Clearing the pid ends transit.
        initial_status.pid = None;
        initial_status.owner_pid = Some(std::process::id());
        initial_status.owner_instance = Some(model::process_instance_token().to_string());
        let task_id = initial_status.task_id.clone();
        let output_path = self.output_dir.join(format!("{}.output", task_id));
        let status_path = self.output_dir.join(format!("{}.status.json", task_id));
        let started_at_rfc3339 = initial_status.started_at.clone();
        Self::write_status_file(&status_path, &initial_status).await;
        let TaskStatusFile {
            tool_name,
            display_name,
            session_id,
            notify,
            wake,
            ..
        } = initial_status;
        let (tool_name, session_id) = (tool_name.as_str(), session_id.as_str());
        if !resumed {
            Self::publish_task_started_activity(
                &task_id,
                tool_name,
                display_name.as_deref(),
                session_id,
                notify,
            );
        }

        let output_path_clone = output_path.clone();
        let status_path_clone = status_path.clone();
        let task_id_clone = task_id.clone();
        let tool_name_owned = tool_name.to_string();
        let display_name_owned = display_name.clone();
        let session_id_owned = session_id.to_string();
        let started_at = Self::status_duration_secs(&started_at_rfc3339, Utc::now())
            .filter(|_| resumed)
            .and_then(|elapsed| Instant::now().checked_sub(Duration::from_secs_f64(elapsed)))
            .unwrap_or_else(Instant::now);
        let started_at_rfc3339_for_task = started_at_rfc3339.clone();
        let (delivery_flags_tx, delivery_flags_rx) = watch::channel((notify, wake));
        let status_updates = Arc::clone(&self.progress_updates);
        let tasks_for_prune = Arc::clone(&self.tasks);
        let (registered_tx, registered_rx) = tokio::sync::oneshot::channel::<()>();

        // Spawn the background task
        let terminal = model::TerminalClaim::default();
        let completion = terminal.clone();
        let handle = tokio::spawn(runtime_activity.scope(async move {
            let result = execute_fn(output_path_clone.clone()).await;
            if !completion.take() {
                return result; // Cancellation owns terminal delivery.
            }

            let duration_secs = started_at.elapsed().as_secs_f64();
            let (status, exit_code, error) = match &result {
                Ok(task_result) => {
                    let status = task_result.status.clone().unwrap_or_else(|| {
                        if task_result.error.is_some() {
                            BackgroundTaskStatus::Failed
                        } else {
                            BackgroundTaskStatus::Completed
                        }
                    });
                    (status, task_result.exit_code, task_result.error.clone())
                }
                Err(e) => (BackgroundTaskStatus::Failed, None, Some(e.to_string())),
            };

            let status_guard = status_updates.lock().await;
            let (notify_flag, wake_flag) = *delivery_flags_rx.borrow();
            let prior_status = tokio::fs::read_to_string(&status_path_clone)
                .await
                .ok()
                .and_then(|content| serde_json::from_str::<TaskStatusFile>(&content).ok());
            let prior_progress = prior_status
                .as_ref()
                .and_then(|status| status.progress.clone());
            let prior_event_history = prior_status
                .map(|status| status.event_history)
                .unwrap_or_default();

            // Update status file
            let mut final_status = TaskStatusFile {
                task_id: task_id_clone.clone(),
                tool_name: tool_name_owned.clone(),
                display_name: display_name_owned.clone(),
                session_id: session_id_owned.clone(),
                status: status.clone(),
                exit_code,
                error: error.clone(),
                started_at: started_at_rfc3339_for_task,
                completed_at: Some(chrono::Utc::now().to_rfc3339()),
                duration_secs: Some(duration_secs),
                pid: None,
                owner_pid: Some(std::process::id()),
                owner_instance: Some(model::process_instance_token().to_string()),
                detached: false,
                notify: notify_flag,
                wake: wake_flag,
                progress: prior_progress,
                event_history: prior_event_history,
                stall_wake_seconds: None,
            };
            push_task_event(
                &mut final_status,
                terminal_event_record(status.clone(), exit_code, error.as_deref()),
            );
            Self::write_status_file(&status_path_clone, &final_status).await;

            // Drop this task from the live map now that its terminal status is
            // persisted. Order matters: pruning only after the status-file
            // write keeps "in the live map while the status file says Running"
            // equivalent to "a task future is actually executing", which the
            // run_plan duplicate-driver guard and self-dev build reconciliation
            // rely on. Awaiting registration first means a task that finishes
            // instantly cannot race the insert below and leave a permanent
            // phantom entry in the map.
            drop(status_guard);
            if let Err(error) = registered_rx.await {
                crate::logging::debug(&format!(
                    "Background task registration ended before completion: {error}"
                ));
            }
            tasks_for_prune.write().await.remove(&task_id_clone);

            // Read output preview for notification
            let output = tokio::fs::read_to_string(&output_path_clone)
                .await
                .unwrap_or_default();
            let output_preview = final_status.completion_preview(output);

            // Publish completion event to the bus
            Bus::global().publish(BusEvent::BackgroundTaskCompleted(BackgroundTaskCompleted {
                task_id: task_id_clone,
                tool_name: tool_name_owned,
                display_name: display_name_owned,
                session_id: session_id_owned,
                status,
                exit_code,
                output_preview,
                output_file: output_path_clone,
                duration_secs,
                notify: notify_flag,
                wake: wake_flag,
            }));

            result
        }));

        // Track the running task
        let running_task = RunningTask {
            terminal,
            task_id: task_id.clone(),
            tool_name: tool_name.to_string(),
            display_name,
            session_id: session_id.to_string(),
            status_path: status_path.clone(),
            started_at,
            started_at_rfc3339,
            delivery_flags: delivery_flags_tx,
            handle,
            handoff,
        };

        self.tasks
            .write()
            .await
            .insert(task_id.clone(), running_task);
        let _ = registered_tx.send(());
        self.arm_elapsed_review(tool_name, &task_id);

        BackgroundTaskInfo {
            task_id,
            output_file: output_path,
            status_file: status_path,
        }
    }

    /// Adopt an already-spawned task as a background task.
    /// Used when the user moves a currently-executing tool to background via Alt+B.
    /// The `handle` is an already-running tokio task; we just register it for tracking
    /// and wire up completion notifications.
    pub async fn adopt(
        &self,
        tool_name: &str,
        session_id: &str,
        handle: JoinHandle<Result<jcode_tool_types::ToolOutput>>,
    ) -> BackgroundTaskInfo {
        self.adopt_with_options(tool_name, None, session_id, true, false, handle)
            .await
    }

    /// Adopt an already-spawned task as a background task, with explicit display
    /// name and delivery flags. Used both for user-initiated handoff (Alt+B) and
    /// for promoting a foreground command that exceeded its timeout but is still
    /// running, so it keeps running and surfaces as a background-task card.
    pub async fn adopt_with_options(
        &self,
        tool_name: &str,
        display_name: Option<String>,
        session_id: &str,
        notify: bool,
        wake: bool,
        handle: JoinHandle<Result<jcode_tool_types::ToolOutput>>,
    ) -> BackgroundTaskInfo {
        let mut handle = model::AbortAdoptedTask(handle);
        // Reserve before the foreground caller can release its turn/tool guard.
        let runtime_activity = crate::runtime_activity::global()
            .enter_session(session_id)
            .await;
        let (notify, wake) = normalize_delivery(notify, wake);
        let task_id = Self::new_task_id(session_id);
        let output_path = self.output_dir.join(format!("{}.output", task_id));
        let status_path = self.output_dir.join(format!("{}.status.json", task_id));

        // Retain an output artifact before publishing the running task or
        // returning its ID. Adopted work buffers its output until completion,
        // when the wrapper below replaces this initially empty file. Create it
        // before spawning that wrapper so a fast completion cannot be truncated.
        let _ = std::fs::write(&output_path, "");

        let initial_status = TaskStatusFile {
            task_id: task_id.clone(),
            tool_name: tool_name.to_string(),
            display_name: display_name.clone(),
            session_id: session_id.to_string(),
            status: BackgroundTaskStatus::Running,
            exit_code: None,
            error: None,
            started_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            duration_secs: None,
            pid: None,
            owner_pid: Some(std::process::id()),
            owner_instance: Some(model::process_instance_token().to_string()),
            detached: false,
            notify,
            wake,
            progress: None,
            event_history: Vec::new(),
            stall_wake_seconds: None,
        };
        Self::write_status_file(&status_path, &initial_status).await;
        Self::publish_task_started_activity(
            &task_id,
            tool_name,
            display_name.as_deref(),
            session_id,
            notify,
        );

        let output_path_clone = output_path.clone();
        let status_path_clone = status_path.clone();
        let task_id_clone = task_id.clone();
        let tool_name_owned = tool_name.to_string();
        let session_id_owned = session_id.to_string();
        let started_at = Instant::now();
        let started_at_rfc3339 = initial_status.started_at.clone();
        let display_name_owned = initial_status.display_name.clone();
        let (delivery_flags_tx, delivery_flags_rx) = watch::channel((notify, wake));
        let status_updates = Arc::clone(&self.progress_updates);
        let tasks_for_prune = Arc::clone(&self.tasks);
        let (registered_tx, registered_rx) = tokio::sync::oneshot::channel::<()>();
        let terminal = model::TerminalClaim::default();
        let completion = terminal.clone();
        let wrapper_handle = tokio::spawn(runtime_activity.scope(async move {
            let tool_result = (&mut handle.0).await.unwrap_or_else(|_| {
                Err(jcode_tool_types::UnknownToolOutcome::new(
                    "Background task stopped before returning a result.",
                )
                .into())
            });
            anyhow::ensure!(
                completion.take(),
                "task cancellation already owns completion"
            );
            let duration_secs = started_at.elapsed().as_secs_f64();

            let (status, exit_code, error, output_text) = match tool_result {
                Ok(output) => {
                    let result = TaskResult::adopted(&tool_name_owned, &output);
                    (
                        result.status.unwrap_or(BackgroundTaskStatus::Failed),
                        result.exit_code,
                        result.error,
                        output.output,
                    )
                }
                Err(error) => {
                    // Keep the marker at the front, even through outer contexts.
                    let reason = match error.downcast_ref::<jcode_tool_types::UnknownToolOutcome>()
                    {
                        Some(unknown) => unknown.to_string(),
                        None => error.to_string(),
                    };
                    (
                        BackgroundTaskStatus::Failed,
                        None,
                        Some(reason.clone()),
                        reason,
                    )
                }
            };

            let write_output = async {
                let mut file = File::create(&output_path_clone).await?;
                file.write_all(output_text.as_bytes()).await?;
                file.flush().await
            };
            if let Err(error) = write_output.await {
                crate::logging::warn(&format!("Cannot persist adopted task output: {error}"));
            }

            let status_guard = status_updates.lock().await;
            let (notify_flag, wake_flag) = *delivery_flags_rx.borrow();
            let prior_status = tokio::fs::read_to_string(&status_path_clone)
                .await
                .ok()
                .and_then(|content| serde_json::from_str::<TaskStatusFile>(&content).ok());
            let prior_progress = prior_status
                .as_ref()
                .and_then(|status| status.progress.clone());
            let prior_event_history = prior_status
                .map(|status| status.event_history)
                .unwrap_or_default();

            let mut final_status = TaskStatusFile {
                task_id: task_id_clone.clone(),
                tool_name: tool_name_owned.clone(),
                display_name: display_name_owned.clone(),
                session_id: session_id_owned.clone(),
                status: status.clone(),
                exit_code,
                error: error.clone(),
                started_at: started_at_rfc3339,
                completed_at: Some(chrono::Utc::now().to_rfc3339()),
                duration_secs: Some(duration_secs),
                pid: None,
                owner_pid: Some(std::process::id()),
                owner_instance: Some(model::process_instance_token().to_string()),
                detached: false,
                notify: notify_flag,
                wake: wake_flag,
                progress: prior_progress,
                event_history: prior_event_history,
                stall_wake_seconds: None,
            };
            // The task ID acknowledges admission, not the eventual workspace
            // effect. Notify the user but never start another autonomous turn.
            if final_status.outcome_unknown() {
                final_status.wake = false;
            }
            let wake_flag = final_status.wake;
            push_task_event(
                &mut final_status,
                terminal_event_record(status.clone(), exit_code, error.as_deref()),
            );
            Self::write_status_file(&status_path_clone, &final_status).await;

            // Prune the live-map entry only after the terminal status file is
            // persisted (and after registration below, so instant completions
            // cannot race the insert and leave a phantom entry).
            drop(status_guard);
            if let Err(error) = registered_rx.await {
                crate::logging::debug(&format!(
                    "Background task registration ended before completion: {error}"
                ));
            }
            tasks_for_prune.write().await.remove(&task_id_clone);

            let output_preview = final_status.completion_preview(output_text);

            Bus::global().publish(BusEvent::BackgroundTaskCompleted(BackgroundTaskCompleted {
                task_id: task_id_clone,
                tool_name: tool_name_owned,
                display_name: display_name_owned,
                session_id: session_id_owned,
                status: status.clone(),
                exit_code,
                output_preview,
                output_file: output_path_clone,
                duration_secs,
                notify: notify_flag,
                wake: wake_flag,
            }));

            Ok(TaskResult {
                exit_code,
                error,
                status: Some(status),
            })
        }));

        let running_task = RunningTask {
            terminal,
            task_id: task_id.clone(),
            tool_name: tool_name.to_string(),
            display_name: None,
            session_id: session_id.to_string(),
            status_path: status_path.clone(),
            started_at,
            started_at_rfc3339: initial_status.started_at.clone(),
            delivery_flags: delivery_flags_tx,
            handle: wrapper_handle,
            handoff: None,
        };

        self.tasks
            .write()
            .await
            .insert(task_id.clone(), running_task);
        let _ = registered_tx.send(());
        self.arm_elapsed_review(tool_name, &task_id);

        BackgroundTaskInfo {
            task_id,
            output_file: output_path,
            status_file: status_path,
        }
    }

    /// Periodic maintenance pass: reconcile tasks that may still be running
    /// and return the number of status files on disk.
    ///
    /// `list` opens, parses and reconciles every status file through tokio's
    /// blocking pool, which costs several thread wakeups per file, and the
    /// task directory keeps thousands of finished tasks. A once-a-minute
    /// caller (the runtime memory heartbeat) made that the server's largest
    /// source of idle wakeups. This lists the directory in one blocking call
    /// and only reads files not yet seen in a terminal state, so a quiet
    /// server reads nothing after the first pass.
    ///
    /// Reconciliation is kept because it is what finalizes a detached task,
    /// and publishes its completion, when the task outlived the server that
    /// started it and no one is waiting on it. The count is by file
    /// extension, so an unparseable status file is included.
    pub async fn sweep(&self) -> usize {
        let dir = self.output_dir.clone();
        let paths = tokio::task::spawn_blocking(move || {
            std::fs::read_dir(dir)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| path.extension().is_some_and(|e| e == "json"))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();

        let pending: Vec<PathBuf> = {
            let mut settled = self.settled.lock().await;
            // Drop entries for files that were cleaned up.
            if settled.len() > paths.len() {
                let present: std::collections::HashSet<&PathBuf> = paths.iter().collect();
                settled.retain(|path| present.contains(path));
            }
            paths
                .iter()
                .filter(|path| !settled.contains(*path))
                .cloned()
                .collect()
        };

        for path in pending {
            let Some(status) = self.read_status_file(&path).await else {
                continue;
            };
            let status = self.finalize_detached_status_if_needed(status, &path).await;
            let status = self.finalize_orphaned_status_if_needed(status, &path).await;
            if status.status != BackgroundTaskStatus::Running {
                self.settled.lock().await.insert(path);
            }
        }

        paths.len()
    }

    /// Runtime-owned futures cannot cross a serverless generation boundary.
    pub async fn has_live_session_tasks(&self, session_id: &str) -> bool {
        self.tasks
            .read()
            .await
            .values()
            .any(|task| task.session_id == session_id)
    }

    /// IDs only include the last six digits of epoch milliseconds and wrap
    /// every 1,000 seconds. Use the actual start instant for list and latest,
    /// including across offsets, with ID as a deterministic tiebreaker.
    fn newest_first(tasks: &mut [TaskStatusFile]) {
        tasks.sort_by_cached_key(|task| {
            std::cmp::Reverse((
                DateTime::parse_from_rfc3339(&task.started_at).ok(),
                task.task_id.clone(),
            ))
        });
    }

    /// List all tasks (both running and completed from disk)
    pub async fn list(&self) -> Vec<TaskStatusFile> {
        let mut results = Vec::new();

        // Read all status files from disk
        if let Ok(mut entries) = fs::read_dir(&self.output_dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                if path.extension().map(|e| e == "json").unwrap_or(false)
                    && let Some(status) = self.read_status_file(&path).await
                {
                    let reconciled = self.finalize_detached_status_if_needed(status, &path).await;
                    let reconciled = self
                        .finalize_orphaned_status_if_needed(reconciled, &path)
                        .await;
                    results.push(reconciled);
                }
            }
        }

        Self::newest_first(&mut results);
        results
    }

    /// Get status of a specific task
    pub async fn status(&self, task_id: &str) -> Option<TaskStatusFile> {
        let status_path = self.status_path_for(task_id);
        let status = self.read_status_file(&status_path).await?;
        let status = self
            .finalize_detached_status_if_needed(status, &status_path)
            .await;
        Some(
            self.finalize_orphaned_status_if_needed(status, &status_path)
                .await,
        )
    }

    /// Best-effort synchronous check for whether a task is still live in this process.
    pub fn is_live_task(&self, task_id: &str) -> bool {
        let Ok(tasks) = self.tasks.try_read() else {
            return false;
        };
        tasks.contains_key(task_id)
    }

    /// Live tasks publish after persisting completion or progress. Use disk
    /// as a slower safety net for these, but retain the one-second fallback
    /// for detached work and tasks owned by another process.
    pub fn wait_recheck_interval(&self, tasks: &[TaskStatusFile]) -> Duration {
        let local = tasks.iter().all(|task| {
            task.status != BackgroundTaskStatus::Running
                || (!task.detached && self.is_live_task(&task.task_id))
        });
        Duration::from_secs(if local { 5 } else { 1 })
    }

    /// Get full output of a task
    pub async fn output(&self, task_id: &str) -> Option<String> {
        let output_path = self.output_path_for(task_id);
        fs::read_to_string(&output_path).await.ok()
    }

    /// Wait for a task to finish, emit progress, or reach the caller's maximum wait.
    ///
    /// This combines bus-driven wakeups with a light periodic status reconciliation so
    /// detached tasks, missed broadcast messages, or crash/reload edges still return no
    /// later than `max_wait` and can notice completion without active polling by the agent.
    pub async fn wait(
        &self,
        task_id: &str,
        max_wait: Duration,
        return_on_progress: bool,
    ) -> Option<BackgroundTaskWaitResult> {
        let mut bus_rx = Bus::global().subscribe();
        let initial = self.status(task_id).await?;
        if initial.status != BackgroundTaskStatus::Running {
            return Some(BackgroundTaskWaitResult {
                reason: BackgroundTaskWaitReason::AlreadyFinished,
                task: initial,
                progress_event: None,
                event_record: None,
            });
        }
        if max_wait.is_zero() {
            return Some(BackgroundTaskWaitResult {
                reason: BackgroundTaskWaitReason::Timeout,
                task: initial,
                progress_event: None,
                event_record: None,
            });
        }

        let mut last_progress = initial.progress.clone();
        let deadline = TokioInstant::now() + max_wait;
        let timeout = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout);
        let interval = self.wait_recheck_interval(std::slice::from_ref(&initial));
        let mut poll = tokio::time::interval_at(TokioInstant::now() + interval, interval);
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = &mut timeout => {
                    let task = self.status(task_id).await?;
                    let reason = if task.status == BackgroundTaskStatus::Running {
                        BackgroundTaskWaitReason::Timeout
                    } else {
                        BackgroundTaskWaitReason::Finished
                    };
                    return Some(BackgroundTaskWaitResult {
                        reason,
                        task,
                        progress_event: None,
                        event_record: None,
                    });
                }
                _ = poll.tick() => {
                    let task = self.status(task_id).await?;
                    if task.status != BackgroundTaskStatus::Running {
                        return Some(BackgroundTaskWaitResult {
                            reason: BackgroundTaskWaitReason::Finished,
                            task,
                            progress_event: None,
                            event_record: None,
                        });
                    }
                    if return_on_progress && task.progress != last_progress {
                        let event_record = task.event_history.last().cloned();
                        return Some(BackgroundTaskWaitResult {
                            reason: progress_wait_reason(event_record.as_ref()),
                            progress_event: None,
                            task,
                            event_record,
                        });
                    }
                    last_progress = task.progress.clone();
                }
                event = bus_rx.recv() => {
                    match event {
                        Ok(BusEvent::BackgroundTaskCompleted(event)) if ownership::matches(&initial.session_id, task_id, &event.session_id, &event.task_id) => {
                            let task = self.status(task_id).await?;
                            return Some(BackgroundTaskWaitResult {
                                reason: BackgroundTaskWaitReason::Finished,
                                task,
                                progress_event: None,
                                event_record: None,
                            });
                        }
                        Ok(BusEvent::BackgroundTaskProgress(event)) if ownership::matches(&initial.session_id, task_id, &event.session_id, &event.task_id) => {
                            if return_on_progress {
                                let task = self.status(task_id).await?;
                                let event_record = task.event_history.last().cloned();
                                return Some(BackgroundTaskWaitResult {
                                    reason: progress_wait_reason(event_record.as_ref()),
                                    task,
                                    progress_event: Some(event),
                                    event_record,
                                });
                            }
                        }
                        Ok(BusEvent::BackgroundTaskStalled(event)) if ownership::matches(&initial.session_id, task_id, &event.session_id, &event.task_id) => {
                            // A stall is always worth returning: the caller
                            // should decide whether to keep waiting or act.
                            let task = self.status(task_id).await?;
                            return Some(BackgroundTaskWaitResult {
                                reason: BackgroundTaskWaitReason::Stalled,
                                task,
                                progress_event: None,
                                event_record: None,
                            });
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let task = self.status(task_id).await?;
                            if task.status != BackgroundTaskStatus::Running {
                                return Some(BackgroundTaskWaitResult {
                                    reason: BackgroundTaskWaitReason::Finished,
                                    task,
                                    progress_event: None,
                                    event_record: None,
                                });
                            }
                            if return_on_progress && task.progress != last_progress {
                                let event_record = task.event_history.last().cloned();
                                return Some(BackgroundTaskWaitResult {
                                    reason: progress_wait_reason(event_record.as_ref()),
                                    progress_event: None,
                                    task,
                                    event_record,
                                });
                            }
                            last_progress = task.progress.clone();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            let task = self.status(task_id).await?;
                            let reason = if task.status == BackgroundTaskStatus::Running {
                                BackgroundTaskWaitReason::Timeout
                            } else {
                                BackgroundTaskWaitReason::Finished
                            };
                            return Some(BackgroundTaskWaitResult {
                                reason,
                                task,
                                progress_event: None,
                                event_record: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// How often a stall watchdog samples output size and progress state.
    const STALL_POLL_INTERVAL: Duration = Duration::from_secs(5);
    /// Minimum accepted stall window, to keep watchdogs from spamming wakes.
    pub const MIN_STALL_WAKE_SECONDS: u64 = 30;

    /// Update delivery behavior for an existing background task.
    ///
    /// This supports retroactively enabling notify/wake after the task was already started.
    pub async fn update_delivery(
        &self,
        task_id: &str,
        notify: bool,
        wake: bool,
    ) -> Result<Option<TaskStatusFile>> {
        let _status_guard = self.progress_updates.lock().await;
        let (notify, wake) = normalize_delivery(notify, wake);
        let status_path = self.status_path_for(task_id);
        let Some(mut status) = self.read_status_file(&status_path).await else {
            return Ok(None);
        };
        let wake = wake && !status.outcome_unknown();
        status.notify = notify;
        status.wake = wake;
        let event_status = status.status.clone();
        let event_exit_code = status.exit_code;
        let event_progress = status.progress.clone();
        push_task_event(
            &mut status,
            BackgroundTaskEventRecord {
                kind: BackgroundTaskEventKind::DeliveryUpdated,
                timestamp: Utc::now().to_rfc3339(),
                message: Some(format!("notify={}, wake={}", notify, wake)),
                status: Some(event_status),
                exit_code: event_exit_code,
                progress: event_progress,
            },
        );
        Self::write_status_file(&status_path, &status).await;

        if let Some(task) = self.tasks.read().await.get(task_id) {
            let _ = task.delivery_flags.send((notify, wake));
        }

        Ok(Some(status))
    }

    /// Stop tracking a running task. A true result is not proof that a
    /// remote shell stopped. Use cancel_outcome_with_grace for user feedback.
    pub async fn cancel(&self, task_id: &str) -> Result<bool> {
        self.cancel_with_grace(task_id, std::time::Duration::from_millis(400))
            .await
    }

    /// Cancel a running task, allowing detached processes a configurable grace period
    /// between TERM and KILL on Unix.
    pub async fn cancel_with_grace(
        &self,
        task_id: &str,
        graceful_timeout: std::time::Duration,
    ) -> Result<bool> {
        Ok(!matches!(
            self.cancel_outcome_with_grace(task_id, graceful_timeout)
                .await?,
            CancelOutcome::NotRunning
        ))
    }

    pub async fn cancel_outcome_with_grace(
        &self,
        task_id: &str,
        _graceful_timeout: std::time::Duration,
    ) -> Result<CancelOutcome> {
        // Never hold the map or status lock while awaiting the task: completion
        // needs both locks before it can exit.
        let task = {
            let mut tasks = self.tasks.write().await;
            if let Some(task) = tasks.get(task_id)
                && !task.terminal.take()
            {
                // The wrapper has the actual result. It must finish saving,
                // pruning and notifying, especially for a lost receipt.
                return Ok(CancelOutcome::NotRunning);
            }
            tasks.remove(task_id)
        };
        if let Some(mut task) = task {
            task.handle.abort();
            let _ = (&mut task.handle).await;
            let _status_guard = self.progress_updates.lock().await;

            // Hosted Bash owns a receipt, not the shell. Cancel is best effort
            // without a worker acknowledgement. After a device handoff only
            // a read may still be in flight. Never wake on an unknown effect.
            let (notify_flag, wake) = *task.delivery_flags.borrow();
            let remote_bash = is_hosted_bash(&task.tool_name, &task.session_id);
            let wake_flag = wake && !remote_bash;
            let message = if remote_bash {
                lost_bash_receipt("Stopped waiting.")
            } else {
                "Cancelled by user".to_owned()
            };
            let mut final_status = TaskStatusFile {
                task_id: task.task_id,
                tool_name: task.tool_name,
                display_name: task.display_name,
                session_id: task.session_id,
                status: BackgroundTaskStatus::Failed,
                exit_code: None,
                error: Some(message.clone()),
                started_at: task.started_at_rfc3339,
                completed_at: Some(chrono::Utc::now().to_rfc3339()),
                duration_secs: Some(task.started_at.elapsed().as_secs_f64()),
                pid: None,
                owner_pid: Some(std::process::id()),
                owner_instance: Some(model::process_instance_token().to_string()),
                detached: false,
                notify: notify_flag,
                wake: wake_flag,
                progress: None,
                event_history: Vec::new(),
                stall_wake_seconds: None,
            };
            let event_status = final_status.status.clone();
            let event_exit_code = final_status.exit_code;
            let event_error = final_status.error.clone();
            push_task_event(
                &mut final_status,
                terminal_event_record(event_status, event_exit_code, event_error.as_deref()),
            );
            Self::write_status_file(&task.status_path, &final_status).await;
            let output_path = self.output_path_for(&final_status.task_id);
            Bus::global().publish(BusEvent::BackgroundTaskCompleted(BackgroundTaskCompleted {
                task_id: final_status.task_id,
                tool_name: final_status.tool_name,
                display_name: final_status.display_name,
                session_id: final_status.session_id,
                status: final_status.status,
                exit_code: final_status.exit_code,
                output_preview: message,
                output_file: output_path,
                duration_secs: final_status.duration_secs.unwrap_or_default(),
                notify: notify_flag,
                wake: wake_flag,
            }));

            Ok(if remote_bash {
                CancelOutcome::StoppedWaiting
            } else {
                CancelOutcome::Cancelled
            })
        } else {
            let _status_guard = self.progress_updates.lock().await;

            let status_path = self.status_path_for(task_id);
            let Some(mut status) = self.read_status_file(&status_path).await else {
                return Ok(CancelOutcome::NotRunning);
            };
            status = self
                .finalize_detached_status_if_needed(status, &status_path)
                .await;
            if status.status != BackgroundTaskStatus::Running || !status.detached {
                return Ok(CancelOutcome::NotRunning);
            }

            let Some(pid) = status.pid else {
                return Ok(CancelOutcome::NotRunning);
            };

            #[cfg(unix)]
            {
                let _ = crate::platform::signal_detached_process_group(pid, libc::SIGTERM);
                tokio::time::sleep(_graceful_timeout).await;
                if crate::platform::is_process_running(pid) {
                    let _ = crate::platform::signal_detached_process_group(pid, libc::SIGKILL);
                }
            }
            #[cfg(windows)]
            {
                let _ = crate::platform::signal_detached_process_group(pid, 0);
            }

            let completed_at = Utc::now();
            status.status = BackgroundTaskStatus::Failed;
            status.exit_code = None;
            status.error = Some("Cancelled by user".to_string());
            status.completed_at = Some(completed_at.to_rfc3339());
            status.duration_secs = Self::status_duration_secs(&status.started_at, completed_at);
            let event_status = status.status.clone();
            let event_exit_code = status.exit_code;
            let event_error = status.error.clone();
            push_task_event(
                &mut status,
                terminal_event_record(event_status, event_exit_code, event_error.as_deref()),
            );
            Self::write_status_file(&status_path, &status).await;
            let output_path = self.output_path_for(&status.task_id);
            Bus::global().publish(BusEvent::BackgroundTaskCompleted(BackgroundTaskCompleted {
                task_id: status.task_id,
                tool_name: status.tool_name,
                display_name: status.display_name,
                session_id: status.session_id,
                status: status.status,
                exit_code: status.exit_code,
                output_preview: "Cancelled by user".to_string(),
                output_file: output_path,
                duration_secs: status.duration_secs.unwrap_or_default(),
                notify: status.notify,
                wake: status.wake,
            }));
            Ok(CancelOutcome::Cancelled)
        }
    }

    /// Best-effort synchronous snapshot of currently running tasks.
    /// This avoids async calls in render paths.
    pub fn running_snapshot(&self) -> (usize, Vec<String>, Option<RunningBackgroundProgress>) {
        let Ok(tasks) = self.tasks.try_read() else {
            return (0, Vec::new(), None);
        };

        let mut rows: Vec<RunningBackgroundProgress> = Vec::new();
        let mut running: Vec<_> = tasks.values().collect();
        running.sort_unstable_by_key(|task| std::cmp::Reverse((task.started_at, &task.task_id)));
        for task in running {
            let status = std::fs::read_to_string(&task.status_path)
                .ok()
                .and_then(|content| serde_json::from_str::<TaskStatusFile>(&content).ok());
            let progress = status.as_ref().and_then(|status| status.progress.clone());
            let label = status
                .as_ref()
                .and_then(|status| status.display_name.clone())
                .or_else(|| task.display_name.clone())
                .unwrap_or_else(|| task.tool_name.clone());

            rows.push(RunningBackgroundProgress {
                task_id: task.task_id.clone(),
                tool_name: task.tool_name.clone(),
                label,
                detail: progress.map(|progress| format_progress_display(&progress, 10)),
            });
        }

        let latest = rows.iter().find(|row| row.detail.is_some()).cloned();

        (
            tasks.len(),
            rows.iter().map(|row| row.label.clone()).collect(),
            latest,
        )
    }

    /// Best-effort synchronous lookup of detached tasks that are still running
    /// for a specific session.
    ///
    /// This is primarily used during self-dev reload recovery, where the new
    /// process needs to remind the agent that a previous `bash` command was
    /// persisted into the background instead of being interrupted.
    pub fn persisted_detached_running_tasks_for_session(
        &self,
        session_id: &str,
    ) -> Vec<TaskStatusFile> {
        // The task directory accumulates thousands of status files and every
        // History bootstrap asks this question, so a reconnect storm re-read,
        // re-parsed, and re-stat'ed all of them per client. Keep one index of
        // running detached tasks, rebuilt only when the directory changes
        // (its mtime moves when a status file is created, renamed, or removed;
        // status files are replaced atomically) or after a short TTL.
        struct Index {
            dir_mtime: Option<std::time::SystemTime>,
            built_at: Instant,
            running: Vec<TaskStatusFile>,
        }
        static INDEX: std::sync::LazyLock<std::sync::Mutex<Option<Index>>> =
            std::sync::LazyLock::new(Default::default);
        // New tasks create a status file (moving the dir mtime), and tasks that
        // finished are dropped below by the pid liveness filter, so the TTL
        // only bounds exotic in-place edits. Keep it long enough that the index
        // prewarmed at server start covers a whole reconnect storm.
        const TTL: std::time::Duration = std::time::Duration::from_secs(30);

        let dir_mtime = std::fs::metadata(&self.output_dir)
            .and_then(|meta| meta.modified())
            .ok();
        let mut guard = INDEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let fresh = guard.as_ref().is_some_and(|index| {
            index.dir_mtime.is_some()
                && index.dir_mtime == dir_mtime
                && index.built_at.elapsed() < TTL
        });
        if !fresh {
            let mut running = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&self.output_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                        continue;
                    }
                    let Some(status) = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|content| serde_json::from_str::<TaskStatusFile>(&content).ok())
                    else {
                        continue;
                    };
                    if status.status == BackgroundTaskStatus::Running && status.detached {
                        running.push(status);
                    }
                }
            }
            *guard = Some(Index {
                dir_mtime,
                built_at: Instant::now(),
                running,
            });
        }
        let mut matches: Vec<TaskStatusFile> = guard
            .as_ref()
            .map(|index| {
                index
                    .running
                    .iter()
                    .filter(|status| status.session_id == session_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        drop(guard);
        matches.retain(|status| status.pid.is_some_and(crate::platform::is_process_running));

        matches.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        matches
    }
}

impl Default for BackgroundTaskManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Global singleton for background task manager
static BACKGROUND_MANAGER: std::sync::OnceLock<BackgroundTaskManager> = std::sync::OnceLock::new();

/// Get the global background task manager
pub fn global() -> &'static BackgroundTaskManager {
    BACKGROUND_MANAGER.get_or_init(BackgroundTaskManager::new)
}

#[cfg(test)]
mod tests;

#[path = "background/cleanup.rs"]
mod cleanup;

#[path = "background/reload.rs"]
mod reload;
