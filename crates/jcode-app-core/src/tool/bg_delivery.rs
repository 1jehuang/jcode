use super::{
    ToolContext, ToolOutput, format_task_details, is_terminal, require_wait_receipt, status_label,
};
use crate::background;
use serde_json::json;

pub(super) struct DeliveryHold(pub(super) Option<String>);

impl DeliveryHold {
    pub(super) fn completion(&self) -> Option<background::TaskStatusFile> {
        background::global().held_completion(self.0.as_deref()?)
    }

    pub(super) async fn release(mut self) -> Option<background::TaskStatusFile> {
        let task_id = self.0.as_deref()?;
        let status = background::global().release_delivery(task_id, false).await;
        self.0.take();
        status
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

pub(super) fn finish_wait_result(
    mut wait_result: Option<background::BackgroundTaskWaitResult>,
    completion: Option<background::TaskStatusFile>,
) -> Option<background::BackgroundTaskWaitResult> {
    if let Some(completion) = completion
        && is_terminal(&completion.status)
        && wait_result
            .as_ref()
            .is_none_or(|result| !is_terminal(&result.task.status))
    {
        // It finished after the wait returned (or the wait lost
        // it): its completion went out without waking the model,
        // so this reply delivers it.
        let result = wait_result.get_or_insert(background::BackgroundTaskWaitResult {
            reason: background::BackgroundTaskWaitReason::Finished,
            task: completion.clone(),
            progress_event: None,
            event_record: None,
        });
        result.reason = background::BackgroundTaskWaitReason::Finished;
        result.task = completion;
    }
    wait_result
}

pub(super) const USER_INPUT_WAIT_NOTE: &str = "Wait ended early because the user sent a message. The task is still running in the background. Respond to the user first, then wait again if still needed.";

pub(super) async fn user_input_wait_output(
    manager: &background::BackgroundTaskManager,
    task_id: &str,
    ctx: &ToolContext,
) -> anyhow::Result<ToolOutput> {
    let task = manager.status(task_id).await;
    let mut output = format!("{USER_INPUT_WAIT_NOTE}\n\n");
    if let Some(task) = &task {
        require_wait_receipt(ctx, task)?;
        output.push_str(&format_task_details(task));
    }
    Ok(ToolOutput::new(output)
        .with_title(format!("bg wait {}", task_id))
        .with_metadata(json!({
            "task_id": task_id,
            "wait_reason": "user_message",
            "timed_out": false,
            "status": task.as_ref().map(|task| status_label(&task.status)),
        })))
}
