use super::*;

fn verify_origin(
    agent: &Agent,
    verification: &jcode_provider_core::AuthRouteVerification,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        agent.provider_model() == verification.previous_model
            && jcode_provider_core::model_route_provider_labels_match(
                &agent.provider_name(),
                &verification.previous_provider
            )
            && match &verification.previous_account_scope {
                Some(scope) => {
                    use jcode_provider_core::AccountScope;
                    let provider = agent.provider_handle();
                    let current = AccountScope::from_pin(provider.oauth_account_pin());
                    match (scope, &current) {
                        (AccountScope::Pinned(previous), AccountScope::Pinned(current)) => {
                            let kind =
                                jcode_provider_core::AccountProviderKind::from_key(provider.name())
                                    .ok_or_else(|| {
                                        anyhow::anyhow!("Unknown saved account provider")
                                    })?;
                            crate::auth::account_pins::same_saved_account(kind, previous, current)?
                        }
                        _ => *scope == current,
                    }
                }
                None =>
                    agent.provider_handle().serving_oauth_account_label()
                        == verification.previous_serving_account_label,
            }
            && match verification.previous_credential {
                Some(expected) => agent.active_resolved_credential() == Some(expected),
                None =>
                    agent.active_resolved_credential()
                        != Some(jcode_provider_core::ResolvedCredential::ApiKey),
            },
        "Model or account selection changed before the completed Claude login could be applied"
    );
    Ok(())
}

#[cfg(test)]
pub(in crate::server) async fn handle_set_route(
    id: u64,
    selection: RouteSelection,
    automatic_failover: bool,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    handle_set_route_verified(
        id,
        selection,
        automatic_failover,
        None,
        agent,
        client_event_tx,
    )
    .await;
}

pub(super) fn apply_set_route(
    id: u64,
    selection: crate::provider::RouteSelection,
    automatic_failover: bool,
    verification: Option<jcode_provider_core::AuthRouteVerification>,
    captured: anyhow::Result<Option<jcode_provider_core::AccountPin>>,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    crate::logging::event_info(
        "server_set_route_request",
        vec![
            ("id", id.to_string()),
            ("requested_model", selection.model.clone()),
            ("requested_provider", selection.provider_label.clone()),
            ("requested_api_method", selection.api_method.clone()),
            ("current_model", agent.provider_model()),
            ("current_provider", agent.provider_name()),
        ],
    );

    let mut selection = selection;
    let captured = captured.and_then(|captured| {
        let Some(pin) = captured else { return Ok(None) };
        let kind = crate::provider::account_routes::oauth_account_family(&selection.api_method)
            .ok_or_else(|| anyhow::anyhow!("Captured account requires an OAuth route"))?;
        let pin = match kind {
            jcode_provider_core::AccountProviderKind::Claude => {
                crate::auth::account_pins::normalize_claude_pin(&pin)
            }
            jcode_provider_core::AccountProviderKind::OpenAi => {
                crate::auth::account_pins::normalize_openai_pin(&pin)
            }
        }?;
        selection.api_method = format!("{}-oauth@{}", kind.key(), pin.label);
        Ok(Some(pin))
    });
    let current = agent.provider_model();
    let result = {
        let result = if automatic_failover {
            let spec = selection.routed_model_spec();
            match captured {
                // A new login can reuse a removed login's label. A relay's
                // vault login need not exist on this machine.
                Err(error)
                    if agent.provider_handle().name() != "serverless"
                        && super::super::turn_failover::automatic_switch_denial(agent, &spec)
                            .is_none() =>
                {
                    Err(error)
                }
                _ => super::super::turn_failover::apply_automatic_switch(
                    agent,
                    &spec,
                    Some(&selection),
                ),
            }
        } else if let Some(verification) = &verification {
            crate::auth::claude_cli_completion::with_verified_receipt(
                &verification.completion_path,
                &verification.attempt,
                &verification.fingerprint,
                || {
                    verify_origin(agent, verification)?;
                    agent.set_route_selection_verified(&selection, &verification.fingerprint)
                },
            )
        } else {
            captured.and_then(|captured| match captured {
                Some(pin) => agent.set_account_route(&selection, &pin),
                None => agent.set_route_selection(&selection),
            })
        };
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
    if verification.is_some()
        && let Err(error) = client_event_tx.send(ServerEvent::AuthRouteVerified {
            id,
            verified: result.is_ok(),
        })
    {
        crate::logging::debug(&format!(
            "Client disconnected before sign-in acknowledgement: {error}"
        ));
    }
    send_model_changed_result(id, result, current, agent, client_event_tx);
}

pub(in crate::server) async fn handle_set_route_verified(
    id: u64,
    selection: crate::provider::RouteSelection,
    automatic_failover: bool,
    verification: Option<jcode_provider_core::AuthRouteVerification>,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let captured = if verification.is_none() {
        super::captured_routes::capture_account(&selection)
    } else {
        Ok(None)
    };
    if let Ok(mut agent_guard) = agent.try_lock() {
        apply_set_route(
            id,
            selection,
            automatic_failover,
            verification,
            captured,
            &mut agent_guard,
            client_event_tx,
        );
    } else {
        spawn_deferred_agent_mutation(
            "set_route",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            move |agent_guard, client_event_tx| {
                apply_set_route(
                    id,
                    selection,
                    automatic_failover,
                    verification,
                    captured,
                    agent_guard,
                    client_event_tx,
                );
            },
        )
        .await;
    }
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
