//! Continuation retry limits and turn-loop nudges.

use super::*;

impl Agent {
    pub(super) fn count_compaction_retry(retries: &mut u32) -> Result<()> {
        *retries += 1;
        if *retries > Self::MAX_CONTEXT_LIMIT_RETRIES {
            logging::warn("Context-limit compaction retry limit reached; giving up");
            anyhow::bail!(
                "Context limit exceeded after {} compaction retries",
                Self::MAX_CONTEXT_LIMIT_RETRIES
            );
        }
        Ok(())
    }

    /// Maximum number of context-limit compaction retries before giving up.
    pub(in crate::agent) const MAX_CONTEXT_LIMIT_RETRIES: u32 = 5;
    pub(in crate::agent) const MAX_INCOMPLETE_CONTINUATION_ATTEMPTS: u32 = 3;
    /// Retries allowed when the provider returns an empty response right after
    /// tool results. This is a transient provider hiccup, not a signal that the
    /// task is finished, so a single retry is too few: one empty response
    /// observed once in 43 turns silently ended a 20-hour benchmark run with the
    /// task half-done. The counter is per turn-loop, so a genuinely finished
    /// agent still exits promptly.
    pub(crate) const MAX_EMPTY_POST_TOOL_CONTINUATION_ATTEMPTS: u32 = 5;
    pub(in crate::agent) const SEQUENTIAL_TOOL_ROUNDS_BEFORE_BATCH_NUDGE: u32 = 3;
    pub(in crate::agent) const BATCH_NUDGE: &str = "<system-reminder>Several tool calls have been made one at a time. If the next independent operations can run concurrently, use the batch tool instead of making more sequential calls. Keep sequential calls when one result is required to decide the next operation.</system-reminder>";
    pub(in crate::agent) const TOOL_CALLS_BEFORE_TODO_NUDGE: usize = 20;
    pub(in crate::agent) const TODO_NUDGE: &str = "<system-reminder>Many tool calls have been made but this session has no todos. Use the todo tool to plan and track this task.</system-reminder>";
    pub(in crate::agent) fn update_sequential_tool_rounds(
        current: u32,
        tool_count: usize,
        used_batch: bool,
    ) -> u32 {
        if tool_count == 1 && !used_batch {
            current.saturating_add(1)
        } else {
            0
        }
    }

    pub(in crate::agent) fn should_inject_batch_nudge(
        pending: bool,
        batch_available: bool,
    ) -> bool {
        pending && batch_available
    }

    pub(in crate::agent) fn plan_limit_reminder(
        notice: &crate::subscription_notice::QuotaExceeded,
    ) -> String {
        format!(
            "<system-reminder>Jcode plan limit: {notice} An upgrade card with a button is already shown to the user in the chat. Mention the limit in one short sentence, including the upgrade link if one is given. Do not open checkout or purchase anything. Continue the task without that feature.</system-reminder>"
        )
    }

    /// When the model is about to answer fresh user input, tell it which background
    /// tasks this session still runs: interrupting a turn never stops them, so a
    /// "stop" or "cancel that" must reach them through the bg tool.
    pub(in crate::agent) async fn running_tasks_reminder(&self, messages: &[Message]) -> Option<Message> {
        let last_is_user_input = messages.last().is_some_and(|message| {
            message.role == Role::User
                && message.content.iter().any(|block| matches!(block, ContentBlock::Text { .. }))
                && !message.content.iter().any(|block| matches!(block, ContentBlock::ToolResult { .. }))
        });
        if !last_is_user_input {
            return None;
        }
        let tasks = crate::background::global().list().await;
        Self::running_tasks_note(&self.session.id, &tasks, chrono::Utc::now())
            .map(|note| Message::user(&note))
    }

    pub(in crate::agent) fn running_tasks_note(
        session_id: &str,
        tasks: &[crate::background::TaskStatusFile],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<String> {
        let lines: Vec<String> = tasks
            .iter()
            .filter(|task| {
                task.session_id == session_id
                    && matches!(task.status, crate::bus::BackgroundTaskStatus::Running)
            })
            .map(|task| {
                let label = crate::message::background_task_display_label(
                    &task.tool_name,
                    task.display_name.as_deref(),
                );
                let age = chrono::DateTime::parse_from_rfc3339(&task.started_at)
                    .ok()
                    .and_then(|started| (now - started.with_timezone(&chrono::Utc)).to_std().ok())
                    .map(|elapsed| format!(", running {}m {}s", elapsed.as_secs() / 60, elapsed.as_secs() % 60))
                    .unwrap_or_default();
                format!("- task_id {}: {} ({}{})", task.task_id, label, task.tool_name, age)
            })
            .collect();
        (!lines.is_empty()).then(|| {
            format!(
                "<system-reminder>Background tasks started by this session are still running:\n{}\nInterrupting a turn does not stop them. If the user's message is about one of them (stop, cancel, kill, status...), act on it with the bg tool (action cancel or status, task_id as listed).</system-reminder>",
                lines.join("\n")
            )
        })
    }
}
