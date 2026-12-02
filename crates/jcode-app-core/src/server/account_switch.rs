// Purpose: Resolve, apply and refresh a provider account switch for a server session.
use super::*;

#[cfg(test)]
pub(super) fn account_switch_selection(
    agent: &Agent,
    provider_kind: &str,
    account_label: &str,
) -> anyhow::Result<RouteSelection> {
    use jcode_provider_core::{ActiveProvider, RuntimeKey};
    let (target, runtime_key, method, provider_label, provider_id) = match provider_kind {
        "anthropic" => (
            ActiveProvider::Claude,
            RuntimeKey::ClaudeOAuth,
            "claude-oauth",
            "Claude",
            "claude",
        ),
        "openai" => (
            ActiveProvider::OpenAI,
            RuntimeKey::OpenAIOAuth,
            "openai-oauth",
            "OpenAI",
            "openai",
        ),
        _ => anyhow::bail!("Unsupported account provider: {provider_kind}"),
    };
    let provider = agent.provider_handle();
    let model = if jcode_provider_core::parse_provider_hint(provider.name()) == Some(target) {
        // A same-provider account switch must not silently select another model.
        provider.model()
    } else {
        let routes = provider.model_routes();
        let models: Vec<_> = routes
            .iter()
            .filter(|route| {
                route.available
                    && RouteSelection::from_model_route(route).runtime_key == runtime_key
            })
            .map(|route| route.model.as_str())
            .collect();
        crate::auth::lifecycle::preferred_model_for_provider(provider_id, &models)
            .or_else(|| models.first().map(|model| (*model).to_string()))
            .or_else(|| {
                crate::auth::lifecycle::default_model_for_provider(provider_id).map(str::to_owned)
            })
            .ok_or_else(|| anyhow::anyhow!("No OAuth model is available for {provider_label}"))?
    };
    Ok(RouteSelection {
        model,
        runtime_key,
        api_method: format!("{method}@{account_label}"),
        provider_label: provider_label.to_string(),
        detail: String::new(),
    })
}

#[cfg(test)]
pub(super) fn apply_account_switch(
    id: u64,
    provider_kind: &str,
    account_label: &str,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let current = agent.provider_model();
    let result = account_switch_selection(agent, provider_kind, account_label)
        .and_then(|selection| agent.set_route_selection(&selection))
        .map(|_| {
            agent.reset_provider_session();
            (
                agent.provider_model(),
                agent.provider_name(),
                agent.active_resolved_credential(),
                agent.provider_reasoning_effort(),
            )
        });
    // A global login preference is not this session's credential. The explicit
    // route binds a replacement runtime to the requested account and persists
    // that pin. Acknowledge it even when the model itself did not change.
    send_model_changed_result(id, result, current, agent, client_event_tx);
}

pub(super) fn spawn_account_switch_refresh(
    id: u64,
    provider_kind: &'static str,
    account_label: Option<String>,
    agent: Arc<Mutex<Agent>>,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
) {
    // Clear this login's failure before waiting; the global default can change.
    match provider_kind {
        "anthropic" => {
            crate::provider::clear_claude_provider_unavailability_for_account_label(
                account_label.as_deref(),
            );
        }
        "openai" => {
            crate::provider::clear_openai_provider_unavailability_for_account_label(
                account_label.as_deref(),
            );
            crate::provider::clear_all_model_unavailability_for_account();
        }
        _ => {}
    }
    tokio::spawn(async move {
        let started = Instant::now();
        crate::logging::event_info(
            "SERVER_PROVIDER_CONTROL_ACCOUNT_SWITCH",
            vec![
                ("phase", "refresh_start".to_string()),
                ("provider", provider_kind.to_string()),
                ("request_id", id.to_string()),
            ],
        );
        let provider = if let Ok(mut agent_guard) = agent.try_lock() {
            let provider = agent_guard.provider_handle();
            agent_guard.reset_provider_session();
            provider
        } else {
            let queued_at = log_provider_control_deferred("account_switch_refresh", id);
            let mut agent_guard = agent.lock().await;
            log_provider_control_lock_acquired("account_switch_refresh", id, queued_at);
            let provider = agent_guard.provider_handle();
            agent_guard.reset_provider_session();
            log_provider_control_completed("account_switch_refresh", id, queued_at);
            provider
        };
        provider.invalidate_credentials().await;
        crate::provider::clear_all_provider_unavailability_for_account();
        crate::provider::clear_all_model_unavailability_for_account();
        super::super::usage_limit_resume::resume_after_account_change(
            &*agent.lock().await,
            provider_kind,
            account_label.as_deref(),
        );
        crate::bus::Bus::global().publish(crate::bus::BusEvent::CredentialsChanged {
            provider: Some(provider_kind.to_string()),
            account_label,
        });
        match provider_kind {
            "anthropic" => {
                crate::usage::invalidate_active_anthropic_usage();
                tokio::spawn(async {
                    let _ = crate::usage::get().await;
                });
            }
            "openai" => {
                tokio::spawn(async {
                    let _ = crate::usage::get_openai_usage().await;
                });
            }
            _ => {}
        }

        crate::bus::Bus::global().publish_models_updated();
        let event = available_models_updated_event(&agent).await;
        if let Err(error) = client_event_tx.send(event) {
            crate::logging::debug(&format!(
                "Account switch catalog notification was not delivered: {error}"
            ));
        }
        if let Err(error) = client_event_tx.send(ServerEvent::Done { id }) {
            crate::logging::debug(&format!(
                "Account switch completion was not delivered: {error}"
            ));
        }
        crate::logging::event_info(
            "SERVER_PROVIDER_CONTROL_ACCOUNT_SWITCH",
            vec![
                ("phase", "refresh_done".to_string()),
                ("provider", provider_kind.to_string()),
                ("request_id", id.to_string()),
                ("elapsed_ms", started.elapsed().as_millis().to_string()),
            ],
        );
    });
}
