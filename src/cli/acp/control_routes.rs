//! Purpose: Route ACP daemon control requests through the bounded reply matcher.
//! Invariants: Only matching replies mutate control state and rejected routes preserve prior selection.
//! Outbound module/file tree:
//! src/cli/acp/control_routes.rs
//! ├── external: anyhow [runtime]
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! └── src/cli/acp/session_wire.rs
//! Inbound consuming file tree:
//! src/cli/acp/control_routes.rs
//! └── none
use super::*;

pub(super) async fn wait_for_done(session: &DaemonSession, request_id: u64) -> Result<()> {
    control::wait(
        session,
        request_id,
        |event| matches!(event, ServerEvent::Done { id } if *id == request_id),
    )
    .await?;
    Ok(())
}
pub(super) async fn request_history(session: &DaemonSession) -> Result<ServerEvent> {
    let id = session.next_id();
    session.send(&Request::GetHistory { id }).await?;
    control::wait(
        session,
        id,
        |event| matches!(event, ServerEvent::History { id: reply, .. } if *reply == id),
    )
    .await
}
pub(super) async fn request_model_catalog(session: &DaemonSession) -> Result<ServerEvent> {
    let id = session.next_id();
    session
        .send(&Request::GetModelCatalog {
            id,
            subscribe_usage_updates: false,
        })
        .await?;
    control::wait(
        session,
        id,
        |event| matches!(event, ServerEvent::History { id: reply, .. } if *reply == id),
    )
    .await
}
pub(super) async fn set_session_model(session: &DaemonSession, id: u64, value: &str) -> Result<()> {
    let request = session.ui_state.lock().await.model_request(id, value)?;
    let selection = match &request {
        Request::SetRoute { selection, .. } => Some(selection.clone()),
        _ => None,
    };
    session.send(&request).await?;
    wait_for_model_changed(session, id).await?;
    session.ui_state.lock().await.selected_route = selection;
    Ok(())
}
pub(super) async fn wait_for_model_changed(session: &DaemonSession, request_id: u64) -> Result<()> {
    let event = control::wait(
        session,
        request_id,
        |event| matches!(event, ServerEvent::ModelChanged { id, .. } if *id == request_id),
    )
    .await?;
    if let ServerEvent::ModelChanged {
        error: Some(error), ..
    } = &event
    {
        anyhow::bail!(error.clone());
    }
    session.ui_state.lock().await.apply_model_event(&event);
    Ok(())
}
pub(super) async fn wait_for_effort_changed(
    session: &DaemonSession,
    request_id: u64,
) -> Result<()> {
    let event = control::wait(session, request_id, |event| matches!(event, ServerEvent::ReasoningEffortChanged { id, .. } if *id == request_id)).await?;
    if let ServerEvent::ReasoningEffortChanged {
        effort,
        model,
        error,
        ..
    } = event
    {
        if let Some(error) = error {
            anyhow::bail!(error);
        }
        let mut state = session.ui_state.lock().await;
        state.reasoning_effort = effort;
        if let Some(model) = model {
            state.model = Some(model);
        }
    }
    Ok(())
}
