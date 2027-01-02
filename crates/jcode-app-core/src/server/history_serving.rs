//! A new connection's provider fork has no receipt for a turn already in flight.

use super::*;
use crate::server::state::provider_for_session;

pub(super) fn busy_provider(session_id: &str, connection: &Arc<dyn Provider>) -> Arc<dyn Provider> {
    provider_for_session(session_id)
        .filter(|provider| provider.name() == "serverless")
        .unwrap_or_else(|| Arc::clone(connection))
}

/// Compaction support of the provider running a busy session. The connection's
/// own provider may be a placeholder for a different one, so report unknown
/// rather than answer from it. `sessions` also covers headless sessions.
pub(super) fn busy_supports_compaction(
    session_id: &str,
    sessions: Option<&SessionAgents>,
) -> Option<bool> {
    sessions
        .and_then(|sessions| sessions.mobile_observer(session_id))
        .map(|(provider, _)| provider)
        .or_else(|| provider_for_session(session_id))
        .map(|provider| provider.supports_compaction())
}

pub(super) fn snapshot_model(provider: &dyn Provider, persisted: Option<String>) -> String {
    if provider.name() == "serverless" && provider.serving_account_key().is_some() {
        return provider.model();
    }
    persisted.unwrap_or_else(|| provider.model())
}

/// Write under one connection writer lock. History carries billing metadata,
/// but only a turn-scoped confirmation distinguishes a receipt from a pin.
pub(super) async fn write_history_snapshot(
    writer: &mut WriteHalf,
    json: &str,
    sessions: &SessionAgents,
    session_id: &str,
    supports_turn_identity: bool,
) -> std::io::Result<()> {
    let Some(observer) = supports_turn_identity
        .then(|| sessions.turn_observer(session_id))
        .flatten()
    else {
        return writer.write_all(json.as_bytes()).await;
    };
    let (latest_turn_id, active) = observer.snapshot();
    let state = ServerEvent::TurnState {
        session_id: session_id.to_owned(),
        runtime_generation: observer.runtime_generation().to_owned(),
        turn_id: active.as_ref().map(|identity| identity.turn_id),
        latest_turn_id,
    };
    writer.write_all(encode_event(&state).as_bytes()).await?;
    writer.write_all(json.as_bytes()).await?;

    // A large history can be backpressured across a credential switch or
    // even a new turn. Re-read the live provider and validate the turn fence.
    if let Some(identity) = active
        && let Some(provider) = provider_for_session(session_id)
        && provider.name() == "serverless"
        && observer.snapshot().1.as_ref() == Some(&identity)
    {
        // Keep the selected alias in History and ModelChanged. A reconnect
        // also needs the provider's response snapshot for the live footer.
        if let (Some(family), Some(model)) = (provider.serving_provider(), provider.serving_model())
        {
            let route = ServerEvent::TurnEvent {
                identity: identity.clone(),
                event: Box::new(ServerEvent::UpstreamProvider {
                    provider: family,
                    model: Some(model),
                    auth_method: provider.serving_auth_method(),
                }),
            };
            writer.write_all(encode_event(&route).as_bytes()).await?;
        }
        if provider.serving_account_key().is_none()
            || observer.snapshot().1.as_ref() != Some(&identity)
        {
            return Ok(());
        }
        let event = ServerEvent::TurnEvent {
            identity,
            event: Box::new(ServerEvent::ModelChanged {
                id: 0,
                model: provider.model(),
                provider_name: Some(provider.display_name()),
                context_window: Some(provider.context_window() as u64),
                error: None,
                resolved_credential: provider.active_resolved_credential(),
                provider_oauth_email: provider_oauth_email(provider.as_ref()),
                provider_oauth_account_label: provider.serving_oauth_account_label(),
                reasoning_effort: provider.reasoning_effort(),
            }),
        };
        writer.write_all(encode_event(&event).as_bytes()).await?;
    }
    Ok(())
}
