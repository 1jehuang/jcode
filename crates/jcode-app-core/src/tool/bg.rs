//! Background task management tool
//!
//! Allows the agent to list, wait on, inspect, read output from, and manage
//! background tasks.

use super::{Tool, ToolContext, ToolOutput};
use crate::background;
use crate::bus::BackgroundTaskStatus;
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

fn default_watch_notify() -> bool {
    true
}

fn default_wait_return_on_progress() -> bool {
    true
}

const DEFAULT_WAIT_SECONDS: u64 = 60;
const MAX_WAIT_SECONDS: u64 = 60 * 60;
const DEFAULT_TAIL_LINES: usize = 80;
const DEFAULT_WAIT_PREVIEW_LINES: usize = 40;
const MAX_OUTPUT_BYTES: usize = 50_000;

pub struct BgTool;

impl BgTool {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
struct BgInput {
    /// Action to perform: list, status, output, tail, cancel, cleanup, watch, delivery, subscribe, wait
    #[serde(default)]
    action: Option<String>,
    /// Short display label describing why this tool call is being made.
    #[serde(deserialize_with = "deserialize_intent")]
    intent: String,
    /// Task ID (for single-task actions)
    #[serde(default)]
    task_id: Option<String>,
    /// Task IDs (for multi-task wait/status/output where supported)
    #[serde(default)]
    task_ids: Option<Vec<String>>,
    /// Use the latest matching task when task_id is omitted
    #[serde(default)]
    latest: Option<bool>,
    /// Restrict implicit selection/listing to this session. Defaults to false for list and true for implicit selection.
    #[serde(default)]
    session_only: Option<bool>,
    /// Status filter, either a string or array of strings: running/completed/failed/superseded/terminal/all
    #[serde(default)]
    status_filter: Option<Value>,
    /// Max age in hours for cleanup (default: 24)
    #[serde(default)]
    max_age_hours: Option<u64>,
    /// Dry-run cleanup without deleting files
    #[serde(default)]
    dry_run: Option<bool>,
    /// Whether to notify on completion when using watch/delivery (default: true)
    #[serde(default)]
    notify: Option<bool>,
    /// Whether to wake on completion when using watch/delivery (default: notify)
    #[serde(default)]
    wake: Option<bool>,
    /// For watch/delivery: also arm a stall watchdog that wakes the agent after
    /// this many seconds with no new output or progress (resets on activity)
    #[serde(default)]
    stall_wake_seconds: Option<u64>,
    /// Max seconds to block when using wait (default: 60, capped at 3600)
    #[serde(default)]
    max_wait_seconds: Option<u64>,
    /// Whether wait should return on progress/checkpoint events (default: true)
    #[serde(default)]
    return_on_progress: Option<bool>,
    /// Multi-task wait mode: any, all, first_failure
    #[serde(default)]
    wait_mode: Option<String>,
    /// Tail only the last N lines for output/tail and wait previews
    #[serde(default)]
    tail_lines: Option<usize>,
    /// Alias for tail_lines
    #[serde(default)]
    lines: Option<usize>,
    /// Include an output preview when wait returns; failed tasks preview by default
    #[serde(default)]
    include_output_preview: Option<bool>,
    /// Optional grace period for detached cancellation before SIGKILL
    #[serde(default)]
    graceful_timeout_ms: Option<u64>,
}

fn deserialize_intent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    let intent = String::deserialize(deserializer)?;
    if intent.trim().is_empty() {
        return Err(serde::de::Error::custom(
            "bg intent must be a nonblank string",
        ));
    }
    Ok(intent)
}

fn infer_action_from_intent(intent: Option<&str>) -> Option<&'static str> {
    let intent = intent?.trim().to_ascii_lowercase();
    if intent.is_empty() {
        return None;
    }

    if intent.contains("wait") || intent.contains("await") {
        Some("wait")
    } else if intent.contains("tail") {
        Some("tail")
    } else if intent.contains("output") || intent.contains("log") {
        Some("output")
    } else if intent.contains("status") || intent.contains("progress") || intent.contains("check") {
        Some("status")
    } else if intent.contains("cancel") || intent.contains("stop") {
        Some("cancel")
    } else if intent.contains("clean") {
        Some("cleanup")
    } else if intent.contains("list") || intent.contains("show") {
        Some("list")
    } else {
        None
    }
}

fn resolve_action(params: &BgInput) -> Result<String> {
    if let Some(action) = params
        .action
        .as_deref()
        .map(str::trim)
        .filter(|action| !action.is_empty())
    {
        return Ok(action.to_ascii_lowercase());
    }

    if let Some(action) = infer_action_from_intent(Some(&params.intent)) {
        return Ok(action.to_string());
    }

    Err(anyhow::anyhow!(
        "Missing required bg action. Use one of: list, status, output, tail, cancel, cleanup, delivery, wait. For example: bg action=\"wait\"."
    ))
}

fn status_label(status: &BackgroundTaskStatus) -> &'static str {
    match status {
        BackgroundTaskStatus::Running => "running",
        BackgroundTaskStatus::Completed => "completed",
        BackgroundTaskStatus::Superseded => "superseded",
        BackgroundTaskStatus::Failed => "failed",
    }
}

/// A `bg wait` delivery hold. Dropped without [`Self::release`] (the wait was
/// abandoned), it hands a completion that arrived meanwhile back to the model.
struct DeliveryHold(Option<String>);

impl DeliveryHold {
    fn release(mut self) -> Option<String> {
        self.0.take()
    }
}

impl Drop for DeliveryHold {
    fn drop(&mut self) {
        if let Some(task_id) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                background::global().release_delivery(&task_id, true).await;
            });
        }
    }
}

fn is_terminal(status: &BackgroundTaskStatus) -> bool {
    !matches!(status, BackgroundTaskStatus::Running)
}

fn is_success(status: &BackgroundTaskStatus, exit_code: Option<i32>) -> Option<bool> {
    match status {
        BackgroundTaskStatus::Running => None,
        BackgroundTaskStatus::Completed => Some(exit_code.unwrap_or(0) == 0),
        BackgroundTaskStatus::Superseded => Some(true),
        BackgroundTaskStatus::Failed => Some(false),
    }
}

fn parse_status_filter(value: Option<&Value>) -> HashSet<&'static str> {
    let mut set = HashSet::new();
    let Some(value) = value else {
        return set;
    };

    let mut add = |raw: &str| match raw.to_ascii_lowercase().as_str() {
        "running" => {
            set.insert("running");
        }
        "completed" | "success" | "succeeded" => {
            set.insert("completed");
        }
        "failed" | "failure" | "error" => {
            set.insert("failed");
        }
        "superseded" => {
            set.insert("superseded");
        }
        "terminal" | "finished" | "done" => {
            set.insert("completed");
            set.insert("failed");
            set.insert("superseded");
        }
        "all" | "any" => {}
        _ => {}
    };

    match value {
        Value::String(s) => add(s),
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    add(s);
                }
            }
        }
        _ => {}
    }

    set
}

fn task_matches_filter(task: &background::TaskStatusFile, filter: &HashSet<&str>) -> bool {
    filter.is_empty() || filter.contains(status_label(&task.status))
}

fn task_metadata(
    manager: &background::BackgroundTaskManager,
    task: &background::TaskStatusFile,
) -> Value {
    json!({
        "task_id": task.task_id,
        "display_name": task.display_name,
        "tool_name": task.tool_name,
        "status": status_label(&task.status),
        "is_terminal": is_terminal(&task.status),
        "is_success": is_success(&task.status, task.exit_code),
        "exit_code": task.exit_code,
        "error": task.error,
        "session_id": task.session_id,
        "started_at": task.started_at,
        "completed_at": task.completed_at,
        "duration_secs": task.duration_secs,
        "notify": task.notify,
        "wake": task.wake,
        "pid": task.pid,
        "detached": task.detached,
        "progress": task.progress,
        "event_history": task.event_history,
        "output_file": manager.output_path_for(&task.task_id).to_string_lossy(),
        "status_file": manager.status_path_for(&task.task_id).to_string_lossy(),
    })
}

fn format_task_details(task: &background::TaskStatusFile) -> String {
    let mut output = format!(
        "Task: {}\n\
         Name: {}\n\
         Tool: {}\n\
         Status: {}\n\
         Session: {}\n\
         Started: {}\n",
        task.task_id,
        crate::message::background_task_display_label(
            &task.tool_name,
            task.display_name.as_deref()
        ),
        task.tool_name,
        status_label(&task.status),
        task.session_id,
        task.started_at,
    );

    if let Some(completed) = task.completed_at.as_ref() {
        output.push_str(&format!("Completed: {}\n", completed));
    }
    if let Some(duration) = task.duration_secs {
        output.push_str(&format!("Duration: {:.2}s\n", duration));
    }
    if let Some(exit_code) = task.exit_code {
        output.push_str(&format!("Exit code: {}\n", exit_code));
    }
    if let Some(progress) = task.progress.as_ref() {
        output.push_str(&format!(
            "Progress: {}\n",
            crate::background::format_progress_display(progress, 18)
        ));
        output.push_str(&format!("Progress updated: {}\n", progress.updated_at));
    }
    output.push_str(&format!("Notify: {}\n", task.notify));
    output.push_str(&format!("Wake: {}\n", task.wake));
    if let Some(error) = task.error.as_ref() {
        output.push_str(&format!("Error: {}\n", error));
    }

    if !task.event_history.is_empty() {
        output.push_str("Recent events:\n");
        let start = task.event_history.len().saturating_sub(5);
        for event in &task.event_history[start..] {
            let message = event
                .message
                .as_deref()
                .filter(|message| !message.is_empty())
                .map(|message| format!(" · {}", crate::util::truncate_str(message, 80)))
                .unwrap_or_default();
            output.push_str(&format!(
                "- {:?} · {}{}\n",
                event.kind, event.timestamp, message
            ));
        }
    }

    output
}

fn tail_lines(output: &str, lines: usize) -> String {
    if lines == 0 {
        return String::new();
    }
    let collected: Vec<&str> = output.lines().rev().take(lines).collect();
    collected.into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn output_preview(output: &str, tail: Option<usize>) -> (String, bool) {
    if let Some(lines) = tail {
        let tailed = tail_lines(output, lines);
        let truncated = tailed.len() < output.len();
        return (tailed, truncated);
    }

    if output.len() > MAX_OUTPUT_BYTES {
        (
            format!(
                "{}...\n\n(Output truncated. Use `read` tool on the output file for full content, or `bg action=\"tail\"` for recent lines.)",
                crate::util::truncate_str(output, MAX_OUTPUT_BYTES)
            ),
            true,
        )
    } else {
        (output.to_string(), false)
    }
}

const USER_INPUT_WAIT_NOTE: &str = "Wait ended early because the user sent a message. The task is still running in the background. Respond to the user first, then wait again if still needed.";

async fn user_input_wait_output(
    manager: &background::BackgroundTaskManager,
    task_id: &str,
) -> ToolOutput {
    let task = manager.status(task_id).await;
    let mut output = format!("{USER_INPUT_WAIT_NOTE}\n\n");
    if let Some(task) = &task {
        output.push_str(&format_task_details(task));
    }
    ToolOutput::new(output)
        .with_title(format!("bg wait {}", task_id))
        .with_metadata(json!({
            "task_id": task_id,
            "wait_reason": "user_message",
            "timed_out": false,
            "status": task.as_ref().map(|task| status_label(&task.status)),
        }))
}

fn wait_reason_label(reason: background::BackgroundTaskWaitReason) -> &'static str {
    match reason {
        background::BackgroundTaskWaitReason::AlreadyFinished => "already_finished",
        background::BackgroundTaskWaitReason::Finished => "finished",
        background::BackgroundTaskWaitReason::Progress => "progress",
        background::BackgroundTaskWaitReason::Checkpoint => "checkpoint",
        background::BackgroundTaskWaitReason::Stalled => "stalled",
        background::BackgroundTaskWaitReason::Timeout => "timeout",
    }
}

async fn filtered_tasks(
    manager: &background::BackgroundTaskManager,
    ctx: &ToolContext,
    params: &BgInput,
    default_session_only: bool,
) -> Vec<background::TaskStatusFile> {
    let mut tasks = manager.list().await;
    let session_only = params.session_only.unwrap_or(default_session_only);
    let filter = parse_status_filter(params.status_filter.as_ref());
    tasks.retain(|task| {
        (!session_only || task.session_id == ctx.session_id) && task_matches_filter(task, &filter)
    });
    tasks
}

async fn resolve_task_ids(
    manager: &background::BackgroundTaskManager,
    ctx: &ToolContext,
    params: &BgInput,
    action: &str,
    allow_multiple: bool,
) -> Result<Vec<String>> {
    let task_ids = params.task_ids.as_deref().unwrap_or(&[]);
    if !task_ids.is_empty() {
        if !allow_multiple && task_ids.len() > 1 {
            return Err(anyhow::anyhow!(
                "action '{}' accepts only one task_id; got {} task_ids",
                action,
                task_ids.len()
            ));
        }
        return Ok(task_ids.to_vec());
    }
    if let Some(task_id) = params.task_id.clone() {
        return Ok(vec![task_id]);
    }

    let mut tasks = filtered_tasks(manager, ctx, params, true).await;
    if params.latest.unwrap_or(false) {
        return tasks
            .first()
            .map(|task| vec![task.task_id.clone()])
            .ok_or_else(|| anyhow::anyhow!("No matching background tasks found for latest=true"));
    }

    tasks.retain(|task| task.status == BackgroundTaskStatus::Running);
    match tasks.as_slice() {
        [task] => Ok(vec![task.task_id.clone()]),
        [] => Err(anyhow::anyhow!(
            "task_id is required for {} action unless exactly one matching running task exists in this session. Try `bg action=\"list\" status_filter=\"running\" session_only=true` or pass latest=true.",
            action
        )),
        _ => Err(anyhow::anyhow!(
            "Multiple matching running tasks found; pass task_id, task_ids, or latest=true. Matching task IDs: {}",
            tasks
                .iter()
                .map(|task| task.task_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn task_label(task: &background::TaskStatusFile) -> String {
    crate::message::background_task_display_label(&task.tool_name, task.display_name.as_deref())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Name what is being waited on so status rows say more than "a background task".
fn task_wait_reason(task: &background::TaskStatusFile) -> String {
    format!("Waiting for {}", task_label(task))
}

async fn wait_many_polling(
    manager: &background::BackgroundTaskManager,
    session_id: &str,
    task_ids: &[String],
    max_wait: Duration,
    return_on_progress: bool,
    mode: &str,
) -> Result<(String, Vec<background::TaskStatusFile>)> {
    let deadline = Instant::now() + max_wait;
    let mut last_progress = std::collections::HashMap::new();
    let mut wait_guard = None;
    for task_id in task_ids {
        if let Some(task) = manager.status(task_id).await {
            last_progress.insert(task_id.clone(), task.progress.clone());
        }
    }

    loop {
        let mut tasks = Vec::new();
        for task_id in task_ids {
            if let Some(task) = manager.status(task_id).await {
                tasks.push(task);
            }
        }

        if mode == "first_failure"
            && tasks
                .iter()
                .any(|task| matches!(task.status, BackgroundTaskStatus::Failed))
        {
            return Ok(("first_failure".to_string(), tasks));
        }
        if mode == "all" && tasks.iter().all(|task| is_terminal(&task.status)) {
            return Ok(("all_finished".to_string(), tasks));
        }
        if mode != "all" && tasks.iter().any(|task| is_terminal(&task.status)) {
            return Ok(("any_finished".to_string(), tasks));
        }
        if return_on_progress {
            for task in &tasks {
                let previous = last_progress.get(&task.task_id).cloned().unwrap_or(None);
                if task.progress != previous {
                    return Ok(("progress".to_string(), tasks));
                }
            }
        }

        if Instant::now() >= deadline {
            return Ok(("timeout".to_string(), tasks));
        }
        for task in &tasks {
            last_progress.insert(task.task_id.clone(), task.progress.clone());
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
            crate::wait_registry::register(session_id, &reason)
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[async_trait]
impl Tool for BgTool {
    fn name(&self) -> &str {
        "bg"
    }

    fn description(&self) -> &str {
        "Manage background tasks. Prefer action='wait' over polling or sleeping."
    }

    fn parameters_schema(&self) -> Value {
        // Advertise one spelling per capability. `execute` still accepts the
        // unadvertised aliases (watch, subscribe, lines), an array
        // status_filter, and the rarely needed dry_run and graceful_timeout_ms,
        // so older transcripts and prompts keep working without every request
        // paying for them.
        let mut intent_schema = super::intent_schema_property();
        intent_schema["minLength"] = json!(1);
        intent_schema["pattern"] = json!("\\S");
        json!({
            "type": "object",
            "required": ["action", "intent"],
            "properties": {
                "intent": intent_schema,
                "action": {
                    "type": "string",
                    "enum": ["list", "status", "output", "tail", "cancel", "cleanup", "delivery", "wait"],
                    "description": "delivery sets notify/wake on a running task."
                },
                "task_id": { "type": "string", "description": "Omit with latest." },
                "task_ids": { "type": "array", "items": {"type":"string"}, "description": "Multi-task wait/status." },
                "latest": { "type": "boolean", "description": "Use the latest matching task." },
                "session_only": { "type": "boolean", "description": "Only this session's tasks." },
                "status_filter": {
                    "type": "string",
                    "enum": ["running", "completed", "failed", "superseded", "terminal"]
                },
                "max_age_hours": { "type": "integer", "description": "cleanup: default 24." },
                "notify": { "type": "boolean", "description": "delivery: default true." },
                "wake": { "type": "boolean", "description": "delivery: default notify." },
                "stall_wake_seconds": { "type": "integer", "description": "delivery: also wake after N seconds without output (min 30)." },
                "max_wait_seconds": { "type": "integer", "description": "wait: default 60, cap 3600, 0 checks without blocking." },
                "return_on_progress": { "type": "boolean", "description": "wait: also return on first progress event. Default true." },
                "wait_mode": { "type": "string", "enum": ["any", "all", "first_failure"], "description": "Multi-task wait. Default any." },
                "tail_lines": { "type": "integer", "description": "Last N lines for output/tail/wait preview." },
                "include_output_preview": { "type": "boolean", "description": "wait: include recent output. Failed tasks always do." }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let params: BgInput = serde_json::from_value(input)?;
        let action = resolve_action(&params)?;
        let manager = background::global();

        match action.as_str() {
            "list" => {
                let tasks = filtered_tasks(manager, &ctx, &params, false).await;
                if tasks.is_empty() {
                    return Ok(ToolOutput::new("No matching background tasks found.")
                        .with_title("bg list"));
                }

                let mut output = String::from("Background Tasks:\n\n");
                output.push_str(&format!(
                    "{:<12} {:<28} {:<10} {:<12} {:<10} {:<28} {}\n",
                    "TASK_ID", "NAME", "TOOL", "STATUS", "DURATION", "PROGRESS", "SESSION"
                ));
                output.push_str(&"-".repeat(121));
                output.push('\n');

                for task in &tasks {
                    let duration = task
                        .duration_secs
                        .map(|d| format!("{:.1}s", d))
                        .unwrap_or_else(|| "running".to_string());
                    let progress = task
                        .progress
                        .as_ref()
                        .map(|progress| crate::background::format_progress_display(progress, 10))
                        .unwrap_or_else(|| "-".to_string());
                    let display_name = crate::message::background_task_display_label(
                        &task.tool_name,
                        task.display_name.as_deref(),
                    );
                    output.push_str(&format!(
                        "{:<12} {:<28} {:<10} {:<12} {:<10} {:<28} {}\n",
                        task.task_id,
                        crate::util::truncate_str(&display_name, 28),
                        task.tool_name,
                        status_label(&task.status),
                        duration,
                        crate::util::truncate_str(&progress, 28),
                        &task.session_id[..8.min(task.session_id.len())]
                    ));
                }

                Ok(ToolOutput::new(output).with_title("bg list").with_metadata(json!({
                    "tasks": tasks.iter().map(|task| task_metadata(manager, task)).collect::<Vec<_>>(),
                    "count": tasks.len(),
                })))
            }

            "status" => {
                let task_ids = resolve_task_ids(manager, &ctx, &params, "status", true).await?;
                let mut tasks = Vec::new();
                let mut output = String::new();
                for task_id in task_ids {
                    let task = manager
                        .status(&task_id)
                        .await
                        .ok_or_else(|| anyhow::anyhow!("Task not found: {}", task_id))?;
                    if !output.is_empty() {
                        output.push_str("\n---\n");
                    }
                    output.push_str(&format_task_details(&task));
                    if matches!(task.status, BackgroundTaskStatus::Failed) {
                        crate::logging::warn(&format!(
                            "[tool:bg] task {} ({}) failed in session {} exit_code={:?} error={}",
                            task.task_id,
                            task.tool_name,
                            task.session_id,
                            task.exit_code,
                            task.error.as_deref().unwrap_or("<none>")
                        ));
                    }
                    tasks.push(task);
                }
                Ok(ToolOutput::new(output).with_title("bg status").with_metadata(json!({
                    "tasks": tasks.iter().map(|task| task_metadata(manager, task)).collect::<Vec<_>>(),
                    "task": tasks.first().map(|task| task_metadata(manager, task)),
                })))
            }

            "output" | "tail" => {
                let task_id = resolve_task_ids(manager, &ctx, &params, "output", false)
                    .await?
                    .remove(0);
                let tail = if action == "tail" {
                    Some(
                        params
                            .tail_lines
                            .or(params.lines)
                            .unwrap_or(DEFAULT_TAIL_LINES),
                    )
                } else {
                    params.tail_lines.or(params.lines)
                };
                let output = manager.output(&task_id).await.ok_or_else(|| {
                    anyhow::anyhow!(
                        "Output not found for task: {}. Task may not exist or output file was deleted.",
                        task_id
                    )
                })?;
                let (rendered, truncated) = output_preview(&output, tail);
                let status = manager.status(&task_id).await;
                let rendered = if let Some(ref info) = status
                    && info.status != crate::bus::BackgroundTaskStatus::Running
                {
                    let mut header = format!(
                        "[task {} · status: {}",
                        task_id,
                        format!("{:?}", info.status).to_lowercase()
                    );
                    if let Some(code) = info.exit_code {
                        header.push_str(&format!(" · exit: {}", code));
                    }
                    if let Some(ref err) = info.error {
                        header.push_str(&format!(" · error: {}", err));
                    }
                    header.push(']');
                    if rendered.is_empty() {
                        header
                    } else {
                        format!("{header}\n\n{rendered}")
                    }
                } else {
                    rendered
                };
                Ok(ToolOutput::new(rendered)
                    .with_title(format!("bg {} {}", action, task_id))
                    .with_metadata(json!({
                        "task_id": task_id,
                        "task": status.as_ref().map(|task| task_metadata(manager, task)),
                        "tail_lines": tail,
                        "truncated": truncated,
                        "output_bytes": output.len(),
                    })))
            }

            "cancel" => {
                let task_id = resolve_task_ids(manager, &ctx, &params, "cancel", false)
                    .await?
                    .remove(0);
                let grace = Duration::from_millis(params.graceful_timeout_ms.unwrap_or(400));
                match manager.cancel_with_grace(&task_id, grace).await? {
                    true => Ok(ToolOutput::new(format!("Task {} cancelled.", task_id))
                        .with_title(format!("bg cancel {}", task_id))
                        .with_metadata(json!({"task_id": task_id, "cancelled": true, "graceful_timeout_ms": grace.as_millis()}))),
                    false => Err(anyhow::anyhow!(
                        "Task {} not found or already completed.",
                        task_id
                    )),
                }
            }

            "cleanup" => {
                let max_age = params.max_age_hours.unwrap_or(24);
                let filter = parse_status_filter(params.status_filter.as_ref());
                let dry_run = params.dry_run.unwrap_or(false);
                let result = manager.cleanup_filtered(max_age, &filter, dry_run).await?;
                Ok(ToolOutput::new(format!(
                    "{} {} old task files (older than {} hours). Skipped {} running task file(s).",
                    if dry_run { "Would remove" } else { "Removed" },
                    result.removed_files,
                    max_age,
                    result.skipped_running_files
                ))
                .with_title("bg cleanup")
                .with_metadata(json!({
                    "removed_files": result.removed_files,
                    "matched_files": result.matched_files,
                    "skipped_running_files": result.skipped_running_files,
                    "dry_run": dry_run,
                    "max_age_hours": max_age,
                })))
            }

            "watch" | "delivery" | "subscribe" => {
                let task_id = resolve_task_ids(manager, &ctx, &params, "delivery", false)
                    .await?
                    .remove(0);
                let notify = params.notify.unwrap_or_else(default_watch_notify);
                let wake = params.wake.unwrap_or(notify);
                let stall_armed = match params.stall_wake_seconds {
                    Some(requested) => manager.arm_stall_watchdog(&task_id, requested).await,
                    None => None,
                };
                match manager.update_delivery(&task_id, notify, wake).await? {
                    Some(task) => {
                        let stall_line = match stall_armed {
                            Some(effective) => format!(
                                "\nStall watchdog: wake after {}s of no output/progress (resets on activity)",
                                effective
                            ),
                            None => String::new(),
                        };
                        Ok(ToolOutput::new(format!(
                            "Updated background task delivery for {}.\nStatus: {}\nNotify: {}\nWake: {}{}",
                            task_id,
                            status_label(&task.status),
                            task.notify,
                            task.wake,
                            stall_line
                        ))
                        .with_title(format!("bg delivery {}", task_id))
                        .with_metadata(json!({
                            "task_id": task.task_id,
                            "task": task_metadata(manager, &task),
                            "status": status_label(&task.status),
                            "notify": task.notify,
                            "wake": task.wake,
                            "stall_wake_seconds": stall_armed,
                        })))
                    }
                    None => Err(anyhow::anyhow!("Task not found: {}", task_id)),
                }
            }

            "wait" => {
                let task_ids = resolve_task_ids(manager, &ctx, &params, "wait", true).await?;
                let requested_wait = params.max_wait_seconds.unwrap_or(DEFAULT_WAIT_SECONDS);
                let capped_wait = requested_wait.min(MAX_WAIT_SECONDS);
                let wait_duration = Duration::from_secs(capped_wait);
                // watch/delivery only updates notification settings and does not
                // block. Only the actual wait action owns foreground metadata.

                if task_ids.len() > 1 {
                    let mode = params.wait_mode.as_deref().unwrap_or("any");
                    let mode = if matches!(mode, "all" | "first_failure") {
                        mode
                    } else {
                        "any"
                    };
                    let user_input = crate::wait_registry::user_input_arrived(&ctx.session_id);
                    let polled = wait_many_polling(
                        manager,
                        &ctx.session_id,
                        &task_ids,
                        wait_duration,
                        params
                            .return_on_progress
                            .unwrap_or_else(default_wait_return_on_progress),
                        mode,
                    );
                    let (reason, tasks) = tokio::select! {
                        result = polled => result?,
                        _ = user_input, if capped_wait > 0 => {
                            let mut tasks = Vec::new();
                            for task_id in &task_ids {
                                if let Some(task) = manager.status(task_id).await {
                                    tasks.push(task);
                                }
                            }
                            ("user_message".to_string(), tasks)
                        }
                    };
                    let mut output =
                        format!("Multi-task wait returned: {}\nMode: {}\n\n", reason, mode);
                    if reason == "user_message" {
                        output.push_str(USER_INPUT_WAIT_NOTE);
                        output.push_str("\n\n");
                    }
                    for task in &tasks {
                        output.push_str(&format!(
                            "- {} · {} · {}\n",
                            task.task_id,
                            crate::message::background_task_display_label(
                                &task.tool_name,
                                task.display_name.as_deref()
                            ),
                            status_label(&task.status)
                        ));
                    }
                    return Ok(ToolOutput::new(output).with_title("bg wait multiple").with_metadata(json!({
                        "wait_reason": reason,
                        "wait_mode": mode,
                        "timed_out": reason == "timeout",
                        "max_wait_seconds": capped_wait,
                        "tasks": tasks.iter().map(|task| task_metadata(manager, task)).collect::<Vec<_>>(),
                    })));
                }

                let Some(task_id) = task_ids.into_iter().next() else {
                    return Err(anyhow::anyhow!(
                        "Missing task_id; provide a task_id or use latest=true"
                    ));
                };
                let current = manager.status(&task_id).await;
                let blocking = capped_wait > 0
                    && current
                        .as_ref()
                        .is_some_and(|task| !is_terminal(&task.status));
                let wait_reason = current
                    .as_ref()
                    .map(task_wait_reason)
                    .unwrap_or_else(|| "Waiting for background task".to_string());
                let wait_guard =
                    blocking.then(|| crate::wait_registry::register(&ctx.session_id, &wait_reason));
                // This reply carries the result, so hold the separate model
                // delivery while it waits; one completion reaches the model once.
                let hold = DeliveryHold(
                    (blocking && manager.hold_delivery(&task_id, &ctx.session_id).await)
                        .then(|| task_id.clone()),
                );
                let user_input = crate::wait_registry::user_input_arrived(&ctx.session_id);
                let mut wait_result = tokio::select! {
                    result = manager.wait(
                        &task_id,
                        wait_duration,
                        params
                            .return_on_progress
                            .unwrap_or_else(default_wait_return_on_progress),
                    ) => result,
                    _ = user_input, if blocking => {
                        drop(wait_guard);
                        // The task keeps running; its completion must still reach the model.
                        if let Some(held) = hold.release() {
                            manager.release_delivery(&held, true).await;
                        }
                        return Ok(user_input_wait_output(manager, &task_id).await);
                    }
                };
                drop(wait_guard);
                if let Some(held) = hold.release()
                    && let Some(released) = manager.release_delivery(&held, false).await
                    && is_terminal(&released.status)
                    && wait_result
                        .as_ref()
                        .is_none_or(|result| !is_terminal(&result.task.status))
                {
                    // It finished after the wait returned (or the wait lost
                    // it): its completion went out without waking the model,
                    // so this reply delivers it.
                    let result = wait_result.get_or_insert(background::BackgroundTaskWaitResult {
                        reason: background::BackgroundTaskWaitReason::Finished,
                        task: released.clone(),
                        progress_event: None,
                        event_record: None,
                    });
                    result.reason = background::BackgroundTaskWaitReason::Finished;
                    result.task = released;
                }
                match wait_result {
                    Some(wait_result) => {
                        let task = wait_result.task;
                        let reason = wait_result.reason;
                        let reason_str = wait_reason_label(reason);
                        let mut output = match reason {
                            background::BackgroundTaskWaitReason::AlreadyFinished => {
                                "Background task was already finished.\n\n".to_string()
                            }
                            background::BackgroundTaskWaitReason::Finished => {
                                "Background task finished.\n\n".to_string()
                            }
                            background::BackgroundTaskWaitReason::Progress => {
                                "Background task emitted a progress event.\n\n".to_string()
                            }
                            background::BackgroundTaskWaitReason::Checkpoint => {
                                "Background task emitted a checkpoint event.\n\n".to_string()
                            }
                            background::BackgroundTaskWaitReason::Stalled => {
                                "Background task stall watchdog fired: no output or progress for its stall window. The task is still running; inspect it and decide whether to keep waiting or cancel.\n\n".to_string()
                            }
                            background::BackgroundTaskWaitReason::Timeout => format!(
                                "No terminal event before max wait of {}s. Check again with `bg action=\"wait\" task_id=\"{}\"` or inspect status/output.\n\n",
                                capped_wait, task_id
                            ),
                        };
                        output.push_str(&format_task_details(&task));
                        if requested_wait > MAX_WAIT_SECONDS {
                            output.push_str(&format!(
                                "Requested wait was capped from {}s to {}s.\n",
                                requested_wait, MAX_WAIT_SECONDS
                            ));
                        }

                        let include_preview = params.include_output_preview.unwrap_or({
                            matches!(task.status, BackgroundTaskStatus::Failed)
                                || matches!(reason, background::BackgroundTaskWaitReason::Finished)
                        });
                        let mut preview_meta = Value::Null;
                        if include_preview
                            && let Some(full_output) = manager.output(&task.task_id).await
                        {
                            let tail = Some(
                                params
                                    .tail_lines
                                    .or(params.lines)
                                    .unwrap_or(DEFAULT_WAIT_PREVIEW_LINES),
                            );
                            let (preview, truncated) = output_preview(&full_output, tail);
                            if !preview.trim().is_empty() {
                                output.push_str("\nOutput preview:\n```text\n");
                                output.push_str(&preview);
                                if !preview.ends_with('\n') {
                                    output.push('\n');
                                }
                                output.push_str("```\n");
                            }
                            preview_meta = json!({
                                "tail_lines": tail,
                                "truncated": truncated,
                                "output_bytes": full_output.len(),
                            });
                        }

                        Ok(ToolOutput::new(output)
                            .with_title(format!("bg wait {}", task_id))
                            .with_metadata(json!({
                                "task_id": task.task_id,
                                "task": task_metadata(manager, &task),
                                "display_name": task.display_name,
                                "status": status_label(&task.status),
                                "wait_reason": reason_str,
                                "timed_out": matches!(reason, background::BackgroundTaskWaitReason::Timeout),
                                "max_wait_seconds": capped_wait,
                                "return_on_progress": params.return_on_progress.unwrap_or_else(default_wait_return_on_progress),
                                "exit_code": task.exit_code,
                                "progress": task.progress,
                                "progress_event": wait_result.progress_event,
                                "event_record": wait_result.event_record,
                                "output_preview": preview_meta,
                            })))
                    }
                    None => Err(anyhow::anyhow!("Task not found: {}", task_id)),
                }
            }

            _ => Err(anyhow::anyhow!(
                "Unknown action: {}. Valid actions: list, status, output, tail, cancel, cleanup, delivery, wait",
                action
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Result, anyhow};

    #[tokio::test]
    async fn multi_wait_metadata_tracks_only_blocking_lifetime() {
        let dir = tempfile::tempdir().unwrap();
        let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
        let sid = "bg_multi_wait_metadata";
        let task = manager
            .spawn("test", sid, |_| async {
                std::future::pending::<Result<background::TaskResult>>().await
            })
            .await;
        let ids = vec![task.task_id.clone()];
        let result = wait_many_polling(&manager, sid, &ids, Duration::ZERO, false, "all")
            .await
            .unwrap();
        assert_eq!(result.0, "timeout");
        assert_eq!(crate::wait_registry::current(sid), None);

        let mut future = Box::pin(wait_many_polling(
            &manager,
            sid,
            &ids,
            Duration::from_secs(30),
            false,
            "all",
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    result = &mut future => panic!("unexpected completion: {result:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {
                        if crate::wait_registry::current(sid).is_some() { break; }
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            crate::wait_registry::current(sid).map(|(reason, _)| reason),
            Some("Waiting for test".into())
        );
        drop(future);
        assert_eq!(crate::wait_registry::current(sid), None);
        manager.cancel(&task.task_id).await.unwrap();
    }

    #[test]
    fn status_filter_schema_is_a_typed_enum_and_arrays_still_parse() -> Result<()> {
        let schema = BgTool::new().parameters_schema();
        let filter = &schema["properties"]["status_filter"];
        assert_eq!(filter["type"], json!("string"));
        let advertised = filter["enum"]
            .as_array()
            .ok_or_else(|| anyhow!("status_filter should define an enum"))?;
        for value in advertised {
            assert!(
                !parse_status_filter(Some(value)).is_empty(),
                "advertised status_filter {value} selects nothing"
            );
        }

        // Unadvertised forms stay accepted at runtime.
        let both = parse_status_filter(Some(&json!(["running", "failed"])));
        assert_eq!(both, HashSet::from(["running", "failed"]));
        assert!(parse_status_filter(Some(&json!("all"))).is_empty());
        Ok(())
    }

    #[test]
    fn schema_advertises_only_parameters_the_input_accepts() -> Result<()> {
        let schema = BgTool::new().parameters_schema();
        let properties = schema["properties"]
            .as_object()
            .ok_or_else(|| anyhow!("bg schema should define properties"))?;

        // Every advertised parameter must deserialize into BgInput.
        for (name, property) in properties {
            let sample = match property["type"].as_str() {
                Some("boolean") => json!(true),
                Some("integer") => json!(1),
                Some("array") => json!(["a"]),
                _ => property["enum"][0]
                    .as_str()
                    .map_or(json!("x"), |value| json!(value)),
            };
            let mut input = json!({"action": "list", "intent": "Check schema"});
            input[name.as_str()] = sample;
            assert!(
                serde_json::from_value::<BgInput>(input).is_ok(),
                "advertised parameter {name} is rejected"
            );
        }

        // Aliases and rarely used knobs are accepted but not paid for per request.
        for hidden in ["lines", "dry_run", "graceful_timeout_ms"] {
            assert!(!properties.contains_key(hidden), "{hidden} is advertised");
        }
        let actions = schema["properties"]["action"]["enum"]
            .as_array()
            .ok_or_else(|| anyhow!("action should define an enum"))?;
        assert!(!actions.contains(&json!("watch")));
        assert!(!actions.contains(&json!("subscribe")));
        let hidden: BgInput = serde_json::from_value(json!({
            "action": "subscribe",
            "intent": "Check hidden aliases",
            "lines": 5,
            "dry_run": true,
            "graceful_timeout_ms": 1000,
            "status_filter": ["running"]
        }))?;
        assert_eq!(resolve_action(&hidden)?, "subscribe");
        assert_eq!(hidden.lines, Some(5));
        assert_eq!(hidden.dry_run, Some(true));
        assert_eq!(hidden.graceful_timeout_ms, Some(1000));
        Ok(())
    }

    #[test]
    fn bg_intent_is_required_and_nonblank() {
        for action in [
            "list",
            "status",
            "output",
            "tail",
            "cancel",
            "cleanup",
            "watch",
            "delivery",
            "subscribe",
            "wait",
        ] {
            assert!(serde_json::from_value::<BgInput>(json!({"action": action})).is_err());
            for intent in [
                Value::Null,
                json!(""),
                json!(" \t\n"),
                json!("\u{2003}"),
                json!(7),
                json!(false),
                json!([]),
                json!({}),
            ] {
                assert!(
                    serde_json::from_value::<BgInput>(json!({"action": action, "intent": intent}))
                        .is_err(),
                    "accepted invalid intent for {action}"
                );
            }
            let params: BgInput = serde_json::from_value(
                json!({"action": action, "intent": " Inspect background work "}),
            )
            .unwrap();
            assert_eq!(resolve_action(&params).unwrap(), action);
        }
    }

    #[test]
    fn bg_schema_requires_nonblank_intent() {
        for schema in [
            BgTool::new().parameters_schema(),
            BgTool::new().to_definition().input_schema,
        ] {
            assert!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("intent"))
            );
            assert_eq!(schema["properties"]["intent"]["type"], "string");
            assert_eq!(schema["properties"]["intent"]["minLength"], 1);
            assert_eq!(schema["properties"]["intent"]["pattern"], "\\S");
        }
    }

    #[test]
    fn resolve_action_infers_wait_from_intent_only_call() -> Result<()> {
        let params: BgInput = serde_json::from_value(json!({
            "intent": "Wait for library tests",
            "latest": true
        }))?;

        assert_eq!(resolve_action(&params)?, "wait");
        Ok(())
    }

    #[test]
    fn resolve_action_reports_clear_error_when_missing_and_not_inferable() -> Result<()> {
        let params: BgInput = serde_json::from_value(json!({
            "intent": "Background task",
        }))?;

        let err = resolve_action(&params).expect_err("action should be required");
        assert!(
            err.to_string().contains("Missing required bg action"),
            "err={err:?}"
        );
        Ok(())
    }
}
