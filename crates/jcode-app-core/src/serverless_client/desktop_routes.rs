//! A desktop relay has two kinds of routes, not two kinds of sessions. The
//! vault owns native account identity. All other routes are discovered by the
//! local provider stack and executed through a per-turn worker capability.
use super::*;
use crate::provider::{
    ModelRoute, ModelRouteApiMethod, MultiProvider, Provider, RouteSelection, RuntimeKey,
};
use exact_route::Selection;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};

/// Shared inventory only. The selected model, runtime and receipt are never
/// shared between sessions, even while a login is being reconciled.
pub(super) struct Desktop {
    native: String,
    catalog: RwLock<Arc<MultiProvider>>,
    last_refresh: Mutex<Option<(u64, bool)>>,
    pending: Arc<AtomicUsize>,
}

impl Desktop {
    pub(super) fn new(native: &str) -> Self {
        Self {
            native: native.to_owned(),
            catalog: RwLock::new(Arc::new(MultiProvider::worker_catalog())),
            last_refresh: Default::default(),
            pending: Default::default(),
        }
    }

    fn catalog(&self) -> Arc<MultiProvider> {
        self.catalog
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0
    }

    pub(super) fn reload(self: &Arc<Self>, relay: &ServerlessGatewayProvider, sync_native: bool) {
        // The server notifies both its template and the live forks. Rebuild
        // once, synchronously, so even the immediate picker sees the login.
        let mut last = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|(generation, uploading)| {
            generation == crate::auth::auth_status_generation() && (uploading || !sync_native)
        }) && self.pending()
        {
            return;
        }
        crate::auth::AuthStatus::invalidate_cached_status();
        let catalog = Arc::new(MultiProvider::worker_catalog());
        *self.catalog.write().unwrap_or_else(|e| e.into_inner()) = catalog.clone();
        *last = Some((crate::auth::auth_status_generation(), sync_native));
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let pending = crate::provider::catalog_scheduler::AuthRefreshGuard::start(&self.pending);
        let desktop = self.clone();
        let gateway = relay.gateway_url.clone();
        let lifecycle = relay.grant_lifecycle.clone();
        let native_grant = sync_native.then(|| relay.grant.clone());
        handle.spawn(async move {
            let _pending = pending;
            let sync = async {
                let Some(grant) = native_grant.as_deref() else {
                    return;
                };
                if reupload_local_vault(&gateway, &desktop.native, grant, None, lifecycle.as_ref())
                    .await
                    .is_err()
                {
                    crate::logging::warn("Could not update the serverless vault after login");
                }
            };
            let (discovery, ()) = tokio::join!(catalog.prefetch_models(), sync);
            if discovery.is_err() {
                crate::logging::warn("Could not refresh all desktop model catalogs after login");
            }
            crate::bus::Bus::global().publish_models_updated();
        });
    }

    pub(super) async fn refresh(
        &self,
        relay: &ServerlessGatewayProvider,
        force: bool,
    ) -> Result<()> {
        let worker_key = {
            let selected = relay.lock_selection();
            selected.bound.as_ref().map(|provider| {
                selected
                    .route
                    .as_ref()
                    .and_then(|route| route.api_method.as_deref())
                    .and_then(|method| {
                        jcode_provider_core::route_pool_key_for_provider(method, provider.name())
                    })
                    .unwrap_or_else(|| provider.name().to_owned())
            })
        };
        let keys = relay.current_keys();
        let catalog = self.catalog();
        let (vault, local) = tokio::join!(
            routing_catalog::refresh(&keys, force),
            catalog.refresh_catalogs(force, worker_key.as_deref()),
        );
        // Both catalogs may have new entries even on partial failure.
        crate::bus::Bus::global().publish_models_updated();
        // Follow local refresh semantics: a missing inactive credential is
        // not a failure of the selected transport's catalog.
        let (active, other) = if worker_key.is_some() {
            (local, vault)
        } else {
            (vault, local)
        };
        if other.is_err() {
            crate::logging::warn("Could not refresh all inactive serverless model catalogs");
        }
        active
    }

    pub(super) fn routes(&self, keys: &[String]) -> Vec<ModelRoute> {
        let mut routes = routing_catalog::routes(keys);
        routes.extend(worker_routes(&self.catalog()));
        routes
    }
}

fn worker_routes(catalog: &MultiProvider) -> impl Iterator<Item = ModelRoute> + use<> {
    let config = crate::config::config();
    catalog.model_routes().into_iter().filter(move |route| {
        let method = route.api_method_kind();
        if method.is_openai_credential_route()
            || method.is_anthropic_credential_route()
            || matches!(
                method,
                ModelRouteApiMethod::Current
                    | ModelRouteApiMethod::RemoteCatalog
                    | ModelRouteApiMethod::Other(_)
            )
        {
            return false;
        }
        let hidden = &config.provider.hidden_providers;
        route.available
            && crate::provider::is_listable_model_name(&route.model)
            && jcode_provider_core::route_pool_key_for_provider(&route.api_method, &route.provider)
                .is_none_or(|key| !provider_hidden(&key, hidden))
    })
}

impl ServerlessGatewayProvider {
    pub(super) fn current_keys(&self) -> Vec<String> {
        self.grant_lifecycle
            .as_ref()
            .map_or_else(Self::vault_provider_keys, |lifecycle| {
                lifecycle.vault_keys()
            })
    }

    /// Resolve only catalog-backed desktop identities. Unknown prefixes and
    /// failed vault selections must never trigger a best-effort local fallback.
    fn worker_choice(
        &self,
        current: &Selection,
        request: &str,
        typed: Option<&RouteSelection>,
    ) -> Result<Option<(Arc<MultiProvider>, RouteSelection)>> {
        let prefix = request.split_once(':');
        if let Some(choice) = typed {
            let method =
                ModelRouteApiMethod::parse_for_provider(&choice.api_method, &choice.provider_label);
            anyhow::ensure!(
                choice.runtime_key == RuntimeKey::from_api_method(&method, &choice.provider_label),
                "Model and runtime identity do not match. Choose the route again with /model."
            );
            if method.is_openai_credential_route() || method.is_anthropic_credential_route() {
                return Ok(None);
            }
            anyhow::ensure!(
                self.desktop().is_some(),
                "This relay cannot run desktop inference"
            );
        } else if prefix.is_some_and(|(prefix, _)| {
            jcode_provider_core::AuthRoute::parse(prefix.split('@').next().unwrap_or(prefix))
                .is_some()
        }) || matches!(request, "openai" | "anthropic" | "claude")
        {
            return Ok(None);
        }
        let Some(desktop) = self.desktop() else {
            return Ok(None);
        };
        let active = current
            .bound
            .as_ref()
            .and_then(|_| current.route.as_ref())
            .and_then(|r| r.api_method.as_deref());
        if typed.is_none() && prefix.is_none() && active.is_none() && !request.contains('@') {
            return Ok(None);
        }
        let catalog = desktop.catalog();
        for route in worker_routes(&catalog) {
            let mut choice = RouteSelection::from_model_route(&route);
            if let Some(wanted) = typed {
                if wanted.api_method != choice.api_method
                    || wanted.runtime_key != choice.runtime_key
                    || wanted.provider_label != choice.provider_label
                    || wanted.model != choice.model
                {
                    continue;
                }
            } else if choice.routed_model_spec() != request
                || (!request.contains([':', '@']) && active != Some(&route.api_method))
            {
                // A qualified model may be newer than the cached catalog.
                // Use the shared account key vocabulary, not a provider list.
                let key = jcode_provider_core::route_pool_key_for_provider(
                    &route.api_method,
                    &route.provider,
                );
                let model = match prefix {
                    Some((name, model)) if Some(name) == key.as_deref() => model,
                    Some(("openai-compatible", model))
                        if route.api_method == "openai-compatible" =>
                    {
                        model
                    }
                    None if !request.contains('@') && active == Some(&route.api_method) => request,
                    _ => continue,
                };
                if choice.runtime_key == RuntimeKey::OpenRouter {
                    // An explicit upstream pin is part of the model spec.
                    choice.provider_label = "auto".into();
                }
                choice.model = model.trim().to_owned();
            }
            anyhow::ensure!(
                crate::provider::is_listable_model_name(&choice.model)
                    && !choice.model.chars().any(char::is_control),
                "Invalid desktop model. Choose a model with /model."
            );
            return Ok(Some((catalog, choice)));
        }
        anyhow::ensure!(
            typed.is_none() && (prefix.is_some() || (active.is_none() && !request.contains('@'))),
            "Desktop route is unavailable. Use /login or choose a different route with /model."
        );
        Ok(None)
    }

    pub(super) fn select_route(
        &self,
        request: &str,
        typed: Option<&RouteSelection>,
        onboarding: bool,
    ) -> Result<()> {
        let mut current = self.lock_selection();
        let next =
            if let Some((catalog, choice)) = self.worker_choice(&current, request.trim(), typed)? {
                let local = catalog.bind_worker_route(&choice, onboarding)?;
                self.execution.bind_inference(local.as_ref());
                let mut route = inference::worker_turn_route(local.as_ref())?;
                route.api_method = Some(choice.api_method);
                Selection {
                    provider: "worker".into(),
                    route: Some(route),
                    bound: Some(local),
                    allow_account_failover: false,
                    allow_model_fallback: false,
                    initial_model_pending: false,
                    reasoning_effort: None,
                }
            } else {
                let keys = self.current_keys();
                if let Some(typed) = typed.filter(|_| onboarding) {
                    current.select_onboarding(typed, &self.gateway_url, &keys)?
                } else {
                    current.select_with_keys(request, &self.gateway_url, &keys)?
                }
            };
        if onboarding
            || current.provider != next.provider
            || current.route != next.route
            || current.allow_account_failover != next.allow_account_failover
            || current.allow_model_fallback != next.allow_model_fallback
        {
            self.lock_serving().reset();
        }
        *current = next;
        Ok(())
    }
}
