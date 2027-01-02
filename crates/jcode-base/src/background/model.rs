use crate::bus::{BackgroundTaskProgress, BackgroundTaskProgressEvent, BackgroundTaskStatus};
use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Own an adopted task rather than detaching it when its wrapper is aborted.
/// Construct before the first await, including before spawning the wrapper, so
/// cancellation during registration or before its first poll is also safe.
pub(super) struct AbortAdoptedTask<T>(pub(super) JoinHandle<T>);

impl<T> Drop for AbortAdoptedTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Directory for background task output files
pub(super) fn task_dir() -> PathBuf {
    std::env::temp_dir().join("jcode-bg-tasks")
}

pub(super) const EXIT_MARKER_PREFIX: &str = "--- Command finished with exit code: ";
const MAX_EVENT_HISTORY: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskEventKind {
    Progress,
    Checkpoint,
    Completed,
    Failed,
    Superseded,
    Cancelled,
    DeliveryUpdated,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackgroundTaskEventRecord {
    pub kind: BackgroundTaskEventKind,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<BackgroundTaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<BackgroundTaskProgress>,
}

/// Status file format (written to disk)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStatusFile {
    pub task_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub session_id: String,
    pub status: BackgroundTaskStatus,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub pid: Option<u32>,
    /// PID of the process whose in-process future owns (or owned) this task.
    /// `None` for files written by older builds. Used to reconcile phantom
    /// `Running` entries after the owning server crashes or exec-reloads;
    /// files without owner metadata are deliberately never reconciled, so a
    /// task genuinely running in another live process cannot be clobbered.
    #[serde(default)]
    pub owner_pid: Option<u32>,
    /// Per-process random instance token of the owning process. Exec-based
    /// server reloads keep the PID, so PID alone cannot distinguish "this
    /// process, task still bootstrapping" from "same PID after exec, task
    /// future is gone". A fresh token per process image resolves that.
    #[serde(default)]
    pub owner_instance: Option<String>,
    #[serde(default)]
    pub detached: bool,
    #[serde(default = "default_true")]
    pub notify: bool,
    #[serde(default)]
    pub wake: bool,
    #[serde(default)]
    pub progress: Option<BackgroundTaskProgress>,
    #[serde(default)]
    pub event_history: Vec<BackgroundTaskEventRecord>,
    /// Stall watchdog window in seconds, when armed: the agent is woken after
    /// this long with no new output bytes and no progress events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_wake_seconds: Option<u64>,
}

impl TaskStatusFile {
    /// Only the persisted error of a failed task is authoritative. Never
    /// classify arbitrary tool stdout, which may quote a previous error.
    pub fn outcome_unknown(&self) -> bool {
        self.status == BackgroundTaskStatus::Failed
            && self.error.as_deref().is_some_and(|error| {
                error.starts_with(jcode_tool_types::UnknownToolOutcome::MARKER)
                    || error.starts_with("hosted turn outcome unknown:")
            })
    }
}

fn default_true() -> bool {
    true
}

/// Random per-process-image instance token for `owner_instance`. Generated
/// once per process image (exec-based reloads get a fresh token even though
/// the PID is unchanged), so status files can tell "this process, task still
/// alive" apart from "same PID after exec, task future is gone".
pub fn process_instance_token() -> &'static str {
    use std::sync::OnceLock;
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

pub(super) fn normalize_delivery(notify: bool, wake: bool) -> (bool, bool) {
    (notify || wake, wake)
}

pub(super) fn push_task_event(status: &mut TaskStatusFile, event: BackgroundTaskEventRecord) {
    status.event_history.push(event);
    let overflow = status.event_history.len().saturating_sub(MAX_EVENT_HISTORY);
    if overflow > 0 {
        status.event_history.drain(0..overflow);
    }
}

pub(super) fn progress_event_record(
    kind: BackgroundTaskEventKind,
    progress: BackgroundTaskProgress,
) -> BackgroundTaskEventRecord {
    BackgroundTaskEventRecord {
        kind,
        timestamp: Utc::now().to_rfc3339(),
        message: progress.message.clone(),
        status: Some(BackgroundTaskStatus::Running),
        exit_code: None,
        progress: Some(progress),
    }
}

fn terminal_event_kind(
    status: &BackgroundTaskStatus,
    error: Option<&str>,
) -> BackgroundTaskEventKind {
    match status {
        BackgroundTaskStatus::Completed => BackgroundTaskEventKind::Completed,
        BackgroundTaskStatus::Superseded => BackgroundTaskEventKind::Superseded,
        BackgroundTaskStatus::Failed if error == Some("Cancelled by user") => {
            BackgroundTaskEventKind::Cancelled
        }
        BackgroundTaskStatus::Failed => BackgroundTaskEventKind::Failed,
        BackgroundTaskStatus::Running => BackgroundTaskEventKind::Progress,
    }
}

pub(super) fn terminal_event_record(
    status: BackgroundTaskStatus,
    exit_code: Option<i32>,
    error: Option<&str>,
) -> BackgroundTaskEventRecord {
    BackgroundTaskEventRecord {
        kind: terminal_event_kind(&status, error),
        timestamp: Utc::now().to_rfc3339(),
        message: error.map(ToString::to_string),
        status: Some(status),
        exit_code,
        progress: None,
    }
}

pub(super) fn progress_wait_reason(
    event: Option<&BackgroundTaskEventRecord>,
) -> BackgroundTaskWaitReason {
    match event.map(|event| &event.kind) {
        Some(BackgroundTaskEventKind::Checkpoint) => BackgroundTaskWaitReason::Checkpoint,
        _ => BackgroundTaskWaitReason::Progress,
    }
}

// Progress-display formatting now lives in `jcode-background-types` (pure
// functions over BackgroundTaskProgress); re-export for existing callers.
pub use jcode_background_types::{
    format_progress_display, format_progress_summary, render_progress_bar,
};

pub(super) fn progress_equivalent(a: &BackgroundTaskProgress, b: &BackgroundTaskProgress) -> bool {
    a.kind == b.kind
        && a.percent == b.percent
        && a.message == b.message
        && a.current == b.current
        && a.total == b.total
        && a.unit == b.unit
        && a.eta_seconds == b.eta_seconds
        && a.source == b.source
}

#[derive(Debug, Clone, Default)]
pub struct RunningBackgroundProgress {
    pub task_id: String,
    pub tool_name: String,
    pub label: String,
    pub detail: Option<String>,
}

/// Information returned when a background task is started
#[derive(Debug, Clone, Serialize)]
pub struct BackgroundTaskInfo {
    pub task_id: String,
    pub output_file: PathBuf,
    pub status_file: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskWaitReason {
    AlreadyFinished,
    Finished,
    Progress,
    Checkpoint,
    /// Time to reassess a long wait, even if the task is making progress.
    ElapsedReview,
    /// The task's stall watchdog fired while this wait was blocked.
    Stalled,
    Timeout,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackgroundTaskWaitResult {
    pub reason: BackgroundTaskWaitReason,
    pub task: TaskStatusFile,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_event: Option<BackgroundTaskProgressEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_record: Option<BackgroundTaskEventRecord>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackgroundCleanupResult {
    pub matched_files: usize,
    pub removed_files: usize,
    pub skipped_running_files: usize,
}

/// Cancellation and the returned result have one terminal writer. The live
/// map entry must survive until the receipt reaches disk, so membership alone
/// cannot tell a cancel request whether it may still abort the owner.
#[derive(Clone, Default)]
pub(super) struct TerminalClaim(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl TerminalClaim {
    pub(super) fn take(&self) -> bool {
        // Only arbitration, not publication. Status writes and delivery flags
        // remain serialized by the manager's normal update lock.
        !self.0.swap(true, std::sync::atomic::Ordering::Relaxed)
    }
}

/// Internal tracking for a running task
pub(super) struct RunningTask {
    pub(super) terminal: TerminalClaim,
    pub(super) task_id: String,
    pub(super) tool_name: String,
    pub(super) display_name: Option<String>,
    pub(super) session_id: String,
    pub(super) status_path: PathBuf,
    pub(super) started_at: Instant,
    pub(super) started_at_rfc3339: String,
    pub(super) delivery_flags: watch::Sender<(bool, bool)>,
    pub(super) output_sources: std::sync::Arc<std::sync::Mutex<Vec<PathBuf>>>,
    pub(super) handle: JoinHandle<Result<TaskResult>>,
    /// Present when the task can pass its command to the next process image.
    pub(super) handoff: Option<super::handoff::HandoffHandle>,
}

/// Result from a background task execution
pub struct TaskResult {
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub status: Option<BackgroundTaskStatus>,
}

impl TaskResult {
    /// `Ok` means the tool returned, not necessarily that the process exited
    /// successfully. Never infer an exit or a handoff from command output.
    pub(super) fn adopted(tool: &str, output: &jcode_tool_types::ToolOutput) -> Self {
        if tool != "bash" {
            return Self::completed(Some(0));
        }
        let metadata = output.metadata.as_ref();
        if metadata.is_some_and(|m| m["background"] == true || m["timeout_promoted"] == true) {
            return Self::failed(None, jcode_tool_types::UnknownToolOutcome::new(
                "Bash handed off the command without a final receipt. Check the original task before continuing.",
            ).to_string());
        }
        if metadata.is_some_and(|m| m["timed_out"] == true) {
            return Self::failed(
                None,
                "Bash reached its execution time limit. Check for partial effects before continuing.",
            );
        }
        let Some(status) = metadata.and_then(|m| m.get("exit_code")) else {
            // Legacy workers supplied no numeric exit. Do not invent one.
            return Self::completed(None);
        };
        match status.as_i64().map(i32::try_from) {
            Some(Ok(0)) => Self::completed(Some(0)),
            Some(Ok(code)) => Self::failed(Some(code), format!("Command exited with code {code}")),
            None if status.is_null() => {
                Self::failed(None, "Command terminated without an exit code")
            }
            None | Some(Err(_)) => Self::failed(
                None,
                jcode_tool_types::UnknownToolOutcome::new("Invalid Bash completion receipt.")
                    .to_string(),
            ),
        }
    }

    pub fn completed(exit_code: Option<i32>) -> Self {
        Self {
            exit_code,
            error: None,
            status: Some(BackgroundTaskStatus::Completed),
        }
    }

    pub fn failed(exit_code: Option<i32>, error: impl Into<String>) -> Self {
        Self {
            exit_code,
            error: Some(error.into()),
            status: Some(BackgroundTaskStatus::Failed),
        }
    }

    pub fn superseded(exit_code: Option<i32>, detail: impl Into<String>) -> Self {
        Self {
            exit_code,
            error: Some(detail.into()),
            status: Some(BackgroundTaskStatus::Superseded),
        }
    }
}
