use super::*;

pub(super) fn apply_cycle_model(
    id: u64,
    direction: i8,
    persist_default: bool,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let models = agent.available_models_for_switching();
    if models.is_empty() {
        if client_event_tx
            .send(ServerEvent::ModelChanged {
                id,
                model: agent.provider_model(),
                provider_name: None,
                context_window: Some(agent.provider_context_window() as u64),
                error: Some("Model switching is not available for this provider.".to_string()),
                resolved_credential: None,
                provider_oauth_email: None,
                provider_oauth_account_label: None,
                reasoning_effort: None,
            })
            .is_err()
        {
            crate::logging::debug("Client disconnected before model-cycle reply");
        }
        return;
    }

    let current = agent.provider_model();
    let current_index = models.iter().position(|m| *m == current).unwrap_or(0);
    let len = models.len();
    let next_index = if direction >= 0 {
        (current_index + 1) % len
    } else {
        (current_index + len - 1) % len
    };
    let next_model = models[next_index].clone();
    crate::logging::event_info(
        "server_cycle_model_request",
        vec![
            ("id", id.to_string()),
            ("direction", (direction as i64).to_string()),
            ("current_model", current.clone()),
            ("next_model", next_model.clone()),
            ("available_models", len.to_string()),
        ],
    );
    let result = {
        let result = agent.set_model(&next_model);
        if result.is_ok() {
            agent.reset_provider_session();
        }
        result.map(|_| {
            (
                agent.provider_model(),
                agent.provider_name(),
                agent.active_resolved_credential(),
                agent.provider_reasoning_effort(),
            )
        })
    };
    let confirmed = persist_default && result.is_ok();
    let confirmed_effort = confirmed
        .then(|| agent.provider_reasoning_effort())
        .flatten();
    send_model_changed_result(id, result, current, agent, client_event_tx);
    if confirmed {
        let provider_key = crate::provider::MultiProvider::session_provider_key_after_model_switch(
            &next_model,
            &agent.provider_name(),
            agent.session_provider_key().as_deref(),
        );
        super::persist_confirmed_model_default(
            &next_model,
            provider_key.as_deref(),
            confirmed_effort.as_deref(),
            false,
        );
    }
}
