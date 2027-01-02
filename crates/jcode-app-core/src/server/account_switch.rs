use super::*;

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
        crate::auth::lifecycle::default_model_for_saved_account(
            provider_id,
            account_label,
            crate::config::config().provider.default_model.as_deref(),
            &provider.model_routes(),
        )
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

pub(super) fn apply_account_switch(
    id: u64,
    provider_kind: &str,
    pin: &jcode_provider_core::AccountPin,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let current = agent.provider_model();
    let result = account_switch_selection(agent, provider_kind, &pin.label)
        .and_then(|selection| agent.set_account_route(&selection, pin))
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

pub(super) async fn spawn_account_switch_refresh(
    id: u64,
    provider_kind: &'static str,
    pin: jcode_provider_core::AccountPin,
    agent: Arc<Mutex<Agent>>,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
) {
    let account_label = pin.label.clone();
    // Clear the selected login's failure before waiting for a busy agent. The
    // global active account can change while the asynchronous refresh waits.
    match provider_kind {
        "anthropic" => {
            crate::provider::clear_claude_provider_unavailability_for_account_label(Some(
                &account_label,
            ));
        }
        "openai" => {
            crate::provider::clear_openai_provider_unavailability_for_account_label(Some(
                &account_label,
            ));
            crate::provider::models::clear_all_model_unavailability_for_saved_account(
                &account_label,
            );
        }
        _ => {}
    }
    let pending = super::deferred_operations::ordered_agent_lock(Arc::clone(&agent)).await;
    crate::runtime_activity::spawn(async move {
        let started = Instant::now();
        crate::logging::event_info(
            "SERVER_PROVIDER_CONTROL_ACCOUNT_SWITCH",
            vec![
                ("phase", "refresh_start".to_string()),
                ("provider", provider_kind.to_string()),
                ("request_id", id.to_string()),
            ],
        );
        let queued_at = log_provider_control_deferred("account_switch_refresh", id);
        let mut agent_guard = pending.await;
        log_provider_control_lock_acquired("account_switch_refresh", id, queued_at);
        apply_account_switch(id, provider_kind, &pin, &mut agent_guard, &client_event_tx);
        drop(agent_guard);
        log_provider_control_completed("account_switch_refresh", id, queued_at);

        match provider_kind {
            "anthropic" => {
                tokio::spawn(async {
                    // Populate the shared usage cache, without sending a client response.
                    crate::usage::get().await;
                });
            }
            "openai" => {
                tokio::spawn(async {
                    // Populate the shared usage cache, without sending a client response.
                    crate::usage::get_openai_usage().await;
                });
            }
            _ => {}
        }

        crate::bus::Bus::global().publish_models_updated();
        let event = available_models_updated_event(&agent).await;
        // Account activation remains valid if its requesting client disconnected.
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

/// A vault login need not exist on this machine. Check the selected route,
/// not the relay's display name or the local active account.
fn relay_source_is_pool_member(provider: &dyn Provider, method: &str) -> bool {
    use crate::auth::account_pool::{AccountPool, account_key};
    use jcode_provider_core::{AuthRoute, oauth_account_label};

    let label = oauth_account_label(method);
    let base = match method.split_once('@') {
        Some((base, _)) if label.is_some() => base,
        Some(_) => return false,
        None => method,
    };
    let Some(route) = AuthRoute::parse_explicit_credential_prefix(base) else {
        return false;
    };
    let bound = provider.oauth_account_label();
    // A quota rejection can arrive before the gateway identifies any serving
    // account. In that case the selected subscription is still the source of
    // the request, but is NOT evidence of who served it. Keep this fallback
    // local to the consent check and never infer a login from the local CLI.
    let credential = provider.active_resolved_credential().or_else(|| {
        if route.mode.is_subscription()
            && (label.is_none() || provider.automatic_account_failover())
            && label == bound.as_deref()
            && provider.active_route_api_method().as_deref() == Some(method)
            && provider.serving_account_key().is_none()
            && provider.serving_auth_method().is_none()
        {
            provider.active_explicit_credential()
        } else {
            None
        }
    });
    if credential != Some(route.resolved_credential()) {
        return false;
    }
    let pool = AccountPool::load();
    if !route.mode.is_subscription() {
        return jcode_provider_core::route_pool_key(route.route_api_method())
            .is_some_and(|key| pool.is_member(&key, false));
    }
    let family = route.provider.bare_model_prefix();
    if label.zip(bound.as_deref()).is_some_and(|(a, b)| a != b) {
        return false;
    }
    if let Some(label) = label.or(bound.as_deref()) {
        return pool.is_member(&account_key(family, Some(label)), true);
    }
    // Older relays persisted just the subscription method. If a login is
    // excluded and the source is ambiguous, don't infer consent to leave it.
    let prefix = format!("{family}:");
    !pool
        .excluded
        .iter()
        .any(|key| key == family || key.starts_with(&prefix))
}

pub(in crate::server) fn automatic_failover_source_is_pool_member(agent: &Agent) -> bool {
    let provider = agent.provider_handle();
    let name = provider.name().to_ascii_lowercase();
    let name = match name.as_str() {
        "anthropic" | "claude" => "claude",
        "openai" => "openai",
        "copilot" | "gemini" | "cursor" | "antigravity" | "bedrock" | "openrouter" => name.as_str(),
        "serverless" => {
            return agent
                .session_route_api_method()
                .is_some_and(|method| relay_source_is_pool_member(provider.as_ref(), &method));
        }
        _ => return false,
    };
    let key = match (name, provider.active_resolved_credential()) {
        ("claude" | "openai", Some(jcode_provider_core::ResolvedCredential::Oauth)) => {
            // Unpinned sessions run on the global active login, which is
            // exactly the account the router just proposed leaving.
            let label = match crate::provider::account_routes::resolve_serving_oauth_account(
                provider.as_ref(),
            ) {
                Ok(label) => label.or_else(|| {
                    // A default follower may be using an approved external grant.
                    if provider.oauth_account_scope() != jcode_provider_core::AccountScope::Legacy {
                        return None;
                    }
                    if name == "openai" {
                        crate::auth::codex::active_account_label()
                    } else {
                        crate::auth::claude::active_account_label()
                    }
                }),
                Err(error) => {
                    crate::logging::debug(&format!(
                        "Auto-switch source identity is unavailable: {error:#}"
                    ));
                    None
                }
            };
            let Some(label) = label else {
                return false;
            };
            let exists = if name == "openai" {
                crate::auth::codex::list_accounts()
                    .unwrap_or_else(|error| {
                        crate::logging::warn(&format!(
                            "Failed to inspect OpenAI accounts for pool routing: {error}"
                        ));
                        Vec::new()
                    })
                    .iter()
                    .any(|account| account.label == label)
            } else {
                crate::auth::claude::list_accounts()
                    .unwrap_or_else(|error| {
                        crate::logging::warn(&format!(
                            "Failed to inspect Claude accounts for pool routing: {error}"
                        ));
                        Vec::new()
                    })
                    .iter()
                    .any(|account| account.label == label)
            };
            if !exists {
                return false;
            }
            crate::auth::account_pool::account_key(name, Some(&label))
        }
        ("claude", Some(jcode_provider_core::ResolvedCredential::ApiKey)) => {
            "anthropic-api".to_string()
        }
        ("openai", Some(jcode_provider_core::ResolvedCredential::ApiKey)) => {
            "openai-api".to_string()
        }
        ("claude" | "openai", _) => return false,
        _ => name.to_string(),
    };
    let api_key = key.ends_with("-api")
        || provider.active_resolved_credential()
            == Some(jcode_provider_core::ResolvedCredential::ApiKey)
        || crate::provider_catalog::login_providers()
            .iter()
            .any(|login| {
                login.id == key
                    && login.auth_kind == crate::provider_catalog::LoginProviderAuthKind::ApiKey
            });
    let pool = crate::auth::account_pool::AccountPool::load();
    !pool.excluded.contains(&key)
        && pool.is_member(
            &key,
            crate::auth::account_pool::default_member(&key, api_key),
        )
}
