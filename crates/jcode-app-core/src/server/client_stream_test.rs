use super::*;

/// Process a message and stream events (mpsc channel - per-client)
pub(in crate::server) async fn process_message_streaming_mpsc(
    agent: Arc<Mutex<Agent>>,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: tokio::sync::mpsc::UnboundedSender<ServerEvent>,
) -> Result<()> {
    let mut agent = agent.lock().await;
    let lease = agent.claim_server_turn()?;
    process_reserved_message_streaming_mpsc(
        &mut agent,
        &lease,
        content,
        images,
        system_reminder,
        event_tx,
    )
    .await
}
