use super::state::{
    QueueOutcome, SessionInterruptQueues, queue_soft_interrupt_with_images_for_session,
};
use jcode_agent_runtime::SoftInterruptSource;

/// Queue a soft interrupt counting only a live delivery as success: callers
/// that must not claim success on disk-only persistence use this.
pub(super) async fn queue_soft_interrupt_delivered_for_session(
    session_id: &str,
    content: String,
    urgent: bool,
    source: SoftInterruptSource,
    queues: &SessionInterruptQueues,
    sessions: &super::SessionAgents,
) -> bool {
    matches!(
        queue_soft_interrupt_with_images_for_session(
            session_id,
            content,
            Vec::new(),
            urgent,
            source,
            queues,
            sessions,
        )
        .await,
        QueueOutcome::Delivered
    )
}
