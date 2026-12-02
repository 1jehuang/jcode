use super::is_terminal;
use crate::background;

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
