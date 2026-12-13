use super::*;

/// Sends a `poke` runtime command and waits for its matching result. Reader
/// ownership is required: non-matching events are dropped.
pub(super) async fn exchange_poke_control(
    session: &DaemonSession,
    arg: Option<String>,
) -> Result<(u64, Value, String)> {
    let args = arg.into_iter().collect::<Vec<_>>();
    let id = session.next_id();
    session
        .send(&Request::RuntimeCommand {
            id,
            command: "poke".to_string(),
            args,
        })
        .await?;
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::RuntimeCommandResult {
                id: event_id,
                data,
                message,
                ..
            } if event_id == id => return Ok((id, data, message)),
            ServerEvent::Error {
                id: event_id,
                message,
                ..
            } if event_id == id => anyhow::bail!(message),
            // This reader-owner window spans the whole poke exchange, so any
            // event not addressed to our request id would otherwise vanish
            // silently (e.g. bg-task notifications between turns).
            ServerEvent::Notification { message, .. } => {
                crate::logging::warn(&format!(
                    "ACP poke exchange dropped notification: {message}"
                ));
            }
            other => {
                crate::logging::warn(&format!("ACP poke exchange dropped event: {other:?}"));
            }
        }
    }
}
