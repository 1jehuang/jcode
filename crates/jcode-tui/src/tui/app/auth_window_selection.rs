use super::*;

fn retain_auth_account_pins(
    provider: &dyn crate::provider::Provider,
    pins: &std::collections::BTreeMap<String, jcode_provider_core::AccountPin>,
) {
    for (family, pin) in pins {
        if let Some(kind) = jcode_provider_core::AccountProviderKind::from_key(family)
            && let Err(error) = provider.restore_account_pin(kind, pin)
        {
            crate::logging::debug(&format!("Auth account restoration deferred: {error:#}"));
        }
    }
}

pub(super) fn apply_auth_account_route(
    provider: &dyn crate::provider::Provider,
    pins: &std::collections::BTreeMap<String, jcode_provider_core::AccountPin>,
    selection: &crate::provider::RouteSelection,
) -> anyhow::Result<()> {
    if let Some(family) =
        crate::provider::account_routes::oauth_account_family(&selection.api_method)
        && let Some(pin) = pins.get(family.key())
    {
        let mut selection = selection.clone();
        let method = match family {
            jcode_provider_core::AccountProviderKind::Claude => "claude-oauth",
            jcode_provider_core::AccountProviderKind::OpenAi => "openai-oauth",
        };
        selection.api_method = format!("{method}@{}", pin.label);
        provider.set_account_route(&selection, pin)
    } else {
        provider.set_onboarding_route(selection)
    }
}

impl App {
    pub(super) fn trigger_provider_auth_changed(
        &mut self,
        provider_hint: Option<&str>,
        prefer_strongest: bool,
        select_local_model: bool,
    ) {
        crate::logging::auth_event(
            "auth_changed_triggered",
            self.provider.name(),
            &[("surface", "tui")],
        );
        crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
            crate::bus::UiActivity::auth(
                Some(self.session.id.clone()),
                "",
                Some("Auth: refreshing model routes..."),
            ),
        ));
        // Remote mode forwards the auth change to the server immediately after
        // this handler returns. Refreshing the client-side provider as well used
        // to duplicate every catalog network request and could race the first
        // onboarding prompt with a second model switch.
        if self.is_remote {
            return;
        }
        let provider = Arc::clone(&self.provider);
        let provider_hint = provider_hint.map(str::to_string);
        let session_id = self.session.id.clone();
        let auto_selection_active = Arc::clone(&self.onboarding_auto_model_selection_active);
        let auto_selection_baseline = Arc::clone(&self.onboarding_auto_model_selection_baseline);
        let selection_gate = Arc::clone(&self.account_controls.generation);
        let selection_generation = *selection_gate.lock().unwrap_or_else(|e| e.into_inner());
        let account_pins = self.session.account_pins.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let generation = selection_gate.lock().unwrap_or_else(|e| e.into_inner());
                if *generation != selection_generation {
                    crate::bus::Bus::global().publish(crate::bus::BusEvent::AuthCatalogRefreshReady);
                    return;
                }
                let activation = crate::auth::lifecycle::activate_auth_change(
                    &crate::auth::lifecycle::AuthActivationRequest::new(provider_hint, None),
                );
                provider.on_auth_changed();
                retain_auth_account_pins(provider.as_ref(), &account_pins);
                if select_local_model && activation.provider_id.is_some() {
                    let model_before_catalog_wait = provider.model();
                    // Select from hot/local routes once. Live catalogs publish
                    // ModelsUpdated and are handled by the UI without holding the
                    // login flow in a polling loop.
                    'select_local: {
                        let routes = provider.model_routes();
                        let selection = if prefer_strongest {
                            if !auto_selection_active.load(std::sync::atomic::Ordering::Acquire)
                                || provider.model() != model_before_catalog_wait
                            {
                                break 'select_local;
                            }
                            let Some(route) =
                                crate::auth::lifecycle::globally_preferred_default_route(&routes)
                            else {
                                break 'select_local;
                            };
                            let exact_route = crate::provider::RouteSelection::from_model_route(&route);
                            let default_selection =
                                crate::provider::MultiProvider::default_model_selection_from_route(
                                    &route.model,
                                    &route.api_method,
                                    &route.provider,
                                );
                            Some((
                                route.model,
                                exact_route.routed_model_spec(),
                                default_selection.provider_key,
                                Some(exact_route),
                            ))
                        } else {
                            let current_model = provider.model();
                            crate::auth::lifecycle::provider_model_to_select_after_auth_with_configured_default(
                                &activation,
                                crate::config::config().provider.default_model.as_deref(),
                                Some(&current_model),
                                &routes,
                            )
                            .map(|model| {
                                let model_request =
                                    activation.model_switch_request(provider.name(), &model);
                                let provider_key = crate::provider::MultiProvider::session_provider_key_for_model_request(
                                    &model_request,
                                    provider.name(),
                                );
                                (model, model_request, provider_key, None)
                            })
                        };
                        let Some((model, model_request, provider_key, exact_route)) = selection else {
                            break 'select_local;
                        };
                        if prefer_strongest
                            && (!auto_selection_active
                                .load(std::sync::atomic::Ordering::Acquire)
                                || provider.model() != model_before_catalog_wait)
                        {
                            break 'select_local;
                        }
                        let applied = exact_route.as_ref().map_or_else(
                            || provider.set_model(&model_request),
                            |selection| apply_auth_account_route(provider.as_ref(), &account_pins, selection),
                        );
                        if applied.is_ok() {
                            *auto_selection_baseline
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                Some(provider.model());
                            crate::bus::Bus::global().publish_models_updated();
                            crate::bus::Bus::global().publish(
                                crate::bus::BusEvent::ProviderModelActivated {
                                    session_id: session_id.clone(),
                                    model: model.clone(),
                                    provider_key,
                                    message: format!(
                                        "Login ready. Switched to the strongest available default model: {model}."
                                    ),
                                    open_picker: false,
                                },
                            );
                        }
                    }
                }
                // Hot provider initialization is complete even if live catalog
                // prefetches are still running. Wake the picker now so it can use
                // the newly available routes instead of the pre-login snapshot.
                crate::bus::Bus::global().publish(crate::bus::BusEvent::AuthCatalogRefreshReady);
            });
        } else {
            let generation = selection_gate.lock().unwrap_or_else(|e| e.into_inner());
            let activation = crate::auth::lifecycle::activate_auth_change(
                &crate::auth::lifecycle::AuthActivationRequest::new(provider_hint, None),
            );
            provider.on_auth_changed();
            retain_auth_account_pins(provider.as_ref(), &account_pins);
            if select_local_model && activation.provider_id.is_some() {
                let routes = provider.model_routes();
                if prefer_strongest {
                    if let Some(route) =
                        crate::auth::lifecycle::globally_preferred_default_route(&routes)
                    {
                        let selection = crate::provider::RouteSelection::from_model_route(&route);
                        let model_request = selection.routed_model_spec();
                        if apply_auth_account_route(provider.as_ref(), &account_pins, &selection)
                            .is_ok()
                        {
                            self.finalize_model_switch(&model_request);
                        }
                    }
                } else {
                    let current_model = provider.model();
                    if let Some(model) = crate::auth::lifecycle::provider_model_to_select_after_auth_with_configured_default(
                        &activation,
                        crate::config::config().provider.default_model.as_deref(),
                        Some(&current_model),
                        &routes,
                    ) {
                        let model_request =
                            activation.model_switch_request(provider.name(), &model);
                        if provider.set_model(&model_request).is_ok() {
                            self.finalize_model_switch(&model_request);
                        }
                    }
                }
            }
            drop(generation);
            self.finish_auth_catalog_refresh();
        }
    }
}
