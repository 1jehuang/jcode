//! The gateway owns the agent loop. The submitting worker owns the configured
//! provider, including desktop-only transports, keys and private endpoints.
use super::*;
use crate::message::StreamEvent;
use crate::provider::Provider;
use jcode_provider_core::SimpleCompletionUsage;
use jcode_serverless::gateway::ResponseUsage;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::watch;

/// Launch policy is immutable. A desktop's selected transport, in contrast,
/// belongs to a session and can change without changing anyone else's grant.
pub(super) enum Local {
    Dedicated(Arc<dyn Provider>),
    Desktop(Arc<desktop_routes::Desktop>),
}

/// One replaceable snapshot. A model refinement can arrive before the client
/// polls the accepted request, and must not overwrite its access method.
#[derive(Clone, Debug, Default)]
pub(super) struct WorkerRoute {
    pub call: u64,
    pub accepted: Option<(String, jcode_provider_core::ServingAuth)>,
    pub resolved: Option<String>,
    pub upstream: Option<String>,
}

struct ActiveBinding {
    lifetime: tokio_util::sync::CancellationToken,
    session: String,
    // complete() returns an owned stream. Its submission can outlive the
    // wrapper that selected the provider, even before the first reverse RPC.
    // Keep that exact instance, never resolve a replacement from credentials.
    provider: Arc<dyn Provider>,
    route: watch::Sender<WorkerRoute>,
    call: u64,
    response: Option<LocalResponse>,
}

impl ActiveBinding {
    fn advance(&mut self) {
        self.call = self.call.wrapping_add(1);
        self.response = None;
        self.route.send_replace(WorkerRoute {
            call: self.call,
            ..Default::default()
        });
    }
}

static ACTIVE: LazyLock<Mutex<HashMap<String, ActiveBinding>>> = LazyLock::new(Default::default);

/// Single-turn capability, never a provider name or a credential lookup.
pub(super) struct Binding(pub String);
impl Binding {
    pub fn new(
        session: &str,
        provider: &Arc<dyn Provider>,
        route: watch::Sender<WorkerRoute>,
    ) -> Self {
        let key = uuid::Uuid::new_v4().to_string();
        let binding = ActiveBinding {
            lifetime: Default::default(),
            session: session.into(),
            provider: Arc::clone(provider),
            route,
            call: 0,
            response: None,
        };
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), binding);
        Self(key)
    }

    /// Revoke atomically with final RPC settlement, but release the provider
    /// outside the registry lock. The turn guard owns the only registration.
    fn retire(&self) -> Option<ActiveBinding> {
        let active = ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0)?;
        active.lifetime.cancel();
        Some(active)
    }

    pub(super) fn take_response(self) -> Option<LocalResponse> {
        self.retire()?.response
    }

    #[cfg(test)]
    fn response_usage(&self) -> Option<ResponseUsage> {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.0)?
            .response
            .as_ref()
            .map(|response| response.counters)
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        drop(self.retire());
    }
}

/// Invalidate both completed evidence and late callbacks from before a handoff.
pub(super) fn reset_response_usage(binding: &str, session: &str) {
    let mut bindings = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(active) = bindings.get_mut(binding).filter(|b| b.session == session) {
        active.advance();
    }
}

pub(crate) struct InferenceObserver(Option<Arc<Coordinator>>);

struct Coordinator {
    binding: String,
    call: u64,
    draft: Mutex<Measurement>,
}

/// Process-local evidence from the already settled provider. No serialization
/// and no path through the gateway or the reverse-worker protocol. Keeping at
/// most two actual receipts preserves duplicate ambiguity without adding them.
pub(super) struct LocalResponse {
    pub counters: ResponseUsage,
    pub receipts: Vec<Option<u64>>,
}

#[derive(Default)]
struct Measurement {
    usage: SimpleCompletionUsage,
    receipts: Vec<Option<u64>>,
    ended: bool,
    failed: bool,
}

impl Measurement {
    fn completed(&mut self) -> Option<LocalResponse> {
        if !self.ended || self.failed || self.usage.is_empty() {
            return None;
        }
        let [
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        ] = self.usage.counters();
        let counters = ResponseUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            input_includes_cache: self.usage.input_includes_cache,
        };
        Some(LocalResponse {
            counters,
            receipts: std::mem::take(&mut self.receipts),
        })
    }
}

/// Cancellation of the owning desktop turn is independent of the link.
pub(crate) fn inference_lifetime(
    binding: &str,
    session: &str,
) -> Option<tokio_util::sync::CancellationToken> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(binding)
        .filter(|b| b.session == session)
        .map(|b| b.lifetime.clone())
}

pub(crate) fn bound_inference_provider(
    binding: &str,
    session: &str,
    coordinator: bool,
) -> Result<(Arc<dyn Provider>, InferenceObserver)> {
    let mut bindings = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let active = bindings
        .get_mut(binding)
        .filter(|b| b.session == session)
        .context("No active provider for this worker inference request")?;
    // A fork uses this same capability. It must neither publish a model nor
    // invalidate the coordinator's observer. A later root RPC supersedes it.
    let observer = coordinator.then(|| {
        active.advance();
        Arc::new(Coordinator {
            binding: binding.to_owned(),
            call: active.call,
            draft: Default::default(),
        })
    });
    Ok((Arc::clone(&active.provider), InferenceObserver(observer)))
}

impl InferenceObserver {
    /// Capture the same transport layout as the reverse RPC, after complete()
    /// accepted the request. A different fork may switch providers mid-stream.
    pub(crate) fn observe(&self, provider: &dyn Provider) -> impl Fn(&Result<StreamEvent>) + use<> {
        let observer = self.0.clone();
        let layout = jcode_provider_core::input_includes_cache(provider.name());
        move |item: &Result<StreamEvent>| {
            let Some(root) = &observer else { return };
            match item {
                Err(_) | Ok(StreamEvent::Error { .. }) => root.draft().failed = true,
                Ok(StreamEvent::MeteredCost(nanos)) => {
                    let mut draft = root.draft();
                    if draft.receipts.len() < 2 {
                        draft.receipts.push(*nanos);
                    }
                }
                Ok(StreamEvent::MessageEnd { stop_reason }) => {
                    let mut draft = root.draft();
                    draft.ended = true;
                    draft.failed |= stop_reason.as_deref().is_some_and(|reason| {
                        let reason = reason.to_ascii_lowercase();
                        reason.contains("cancel") || reason.contains("error") || reason == "failed"
                    });
                }
                Ok(StreamEvent::TokenUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                }) => {
                    let usage = &mut root.draft().usage;
                    usage.observe_cumulative(
                        *input_tokens,
                        *output_tokens,
                        *cache_read_input_tokens,
                        *cache_creation_input_tokens,
                    );
                    usage.input_includes_cache = layout;
                }
                Ok(
                    event @ (StreamEvent::RetryRollback { .. } | StreamEvent::ServingRoute { .. }),
                ) => {
                    *root.draft() = Measurement::default();
                    root.observe_route(event);
                }
                Ok(event) => root.observe_route(event),
            }
        }
    }

    /// Dropping a cancelled or failed RPC drops its draft. Only expose the
    /// successful snapshot once the worker queues its terminal frame. Hold the
    /// binding lock across that nonblocking send so the client can't race it.
    pub(crate) fn finish(self, send_end: impl FnOnce() -> bool) -> bool {
        let Some(root) = self.0 else {
            return send_end();
        };
        let Some(usage) = root.draft().completed() else {
            return send_end();
        };
        let mut bindings = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let sent = send_end();
        if sent
            && let Some(active) = bindings
                .get_mut(&root.binding)
                .filter(|a| a.call == root.call)
        {
            active.response = Some(usage);
        }
        sent
    }
}

impl Coordinator {
    fn draft(&self) -> std::sync::MutexGuard<'_, Measurement> {
        self.draft.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn observe_route(&self, event: &StreamEvent) {
        match event {
            StreamEvent::RetryRollback { .. } => {}
            StreamEvent::ServingRoute { model, .. } | StreamEvent::ResolvedModel { model }
                if jcode_serverless::gateway::valid_served_model(model) => {}
            StreamEvent::UpstreamProvider { provider }
                if !provider.trim().is_empty()
                    && provider.len() <= 96
                    && !provider.chars().any(char::is_control) => {}
            _ => return,
        }
        let bindings = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = bindings.get(&self.binding).filter(|a| a.call == self.call) else {
            return;
        };
        active.route.send_modify(|route| {
            if route.call != self.call
                || matches!(
                    event,
                    StreamEvent::ServingRoute { .. } | StreamEvent::RetryRollback { .. }
                )
            {
                *route = WorkerRoute {
                    call: self.call,
                    ..Default::default()
                };
            }
            match event {
                StreamEvent::RetryRollback { .. } => {}
                StreamEvent::ServingRoute { model, auth_method } => {
                    route.accepted = Some((model.clone(), *auth_method))
                }
                StreamEvent::ResolvedModel { model } => route.resolved = Some(model.clone()),
                StreamEvent::UpstreamProvider { provider } => {
                    route.upstream = Some(provider.clone())
                }
                _ => unreachable!(),
            }
        });
    }
}

impl ServerlessGatewayProvider {
    pub(super) fn dedicated(&self) -> Option<&Arc<dyn Provider>> {
        match &self.inference {
            Some(Local::Dedicated(runtime)) => Some(runtime),
            _ => None,
        }
    }

    pub(super) fn desktop(&self) -> Option<&Arc<desktop_routes::Desktop>> {
        match &self.inference {
            Some(Local::Desktop(desktop)) => Some(desktop),
            _ => None,
        }
    }

    pub(super) fn active_inference(&self) -> Option<Arc<dyn Provider>> {
        self.dedicated()
            .cloned()
            .or_else(|| self.lock_selection().bound.clone())
    }

    pub fn from_env() -> Result<Self> {
        Self::from_env_inner(None)
    }

    pub fn from_env_with_inference(local: Arc<dyn Provider>) -> Result<Self> {
        anyhow::ensure!(
            local.name() != "serverless",
            "Cannot delegate serverless inference to itself"
        );
        Self::from_env_inner(Some(local))
    }

    fn from_env_inner(inference: Option<Arc<dyn Provider>>) -> Result<Self> {
        let gateway_url = jcode_env::var(SERVERLESS_URL_ENV)
            .unwrap_or_else(|_| DEFAULT_SERVERLESS_URL.to_string());
        let grant =
            jcode_env::var(SERVERLESS_GRANT_ENV).context("JCODE_SERVERLESS_GRANT is not set")?;
        let mut provider_name =
            jcode_env::var(SERVERLESS_PROVIDER_ENV).unwrap_or_else(|_| "anthropic".to_string());
        // The local runtime owns model and account selection on a worker. A saved
        // qualified vault default must not turn a worker request into hosted inference.
        let selection = if provider_name.trim().eq_ignore_ascii_case("worker") {
            anyhow::ensure!(
                inference.is_some(),
                jcode_provider_core::failover::MISSING_PROVIDER
            );
            provider_name = "worker".into();
            exact_route::Selection::new(provider_name.clone())
        } else {
            anyhow::ensure!(
                inference.is_none(),
                "Local inference requires a serverless worker grant"
            );
            routing_catalog::initial_selection(&provider_name, &Self::vault_provider_keys())
        };
        let inference = match inference {
            Some(local) => Some(Local::Dedicated(local)),
            None if !mobile_relay::read_only()
                && !mobile_relay::execution()
                && matches!(provider_name.as_str(), "anthropic" | "openai") =>
            {
                Some(Local::Desktop(Arc::new(desktop_routes::Desktop::new(
                    &provider_name,
                ))))
            }
            None => None,
        };
        Ok(Self {
            inference,
            grant_lifecycle: Some(credential_lifecycle::GrantLifecycle::new(
                gateway_url.clone(),
                grant.clone(),
                provider_name,
                jcode_env::var(SERVERLESS_TENANT_ENV)
                    .context("JCODE_SERVERLESS_TENANT is not set")?,
            )),
            gateway_url,
            grant,
            selection: Mutex::new(selection),
            serving: Default::default(),
            interrupts: Default::default(),
            execution: exec_worker::ExecutionWorker::new(
                std::env::current_dir().context("cannot determine execution workspace")?,
            ),
        })
    }
}

/// The daemon may start before login. Recheck the actual local runtime on
/// every turn, before creating a binding or sending the prompt to the gateway.
pub(super) fn worker_turn_route(
    local: &dyn Provider,
) -> Result<jcode_serverless::gateway::TurnRoute> {
    local.ensure_inference_ready()?;
    let model = local.model();
    anyhow::ensure!(
        jcode_provider_core::is_listable_model_name(&model) && !model.chars().any(char::is_control),
        "No valid worker model selected. Use `/model` to choose a model or `/login` to connect a provider."
    );
    Ok(jcode_serverless::gateway::TurnRoute {
        model,
        api_method: local.active_route_api_method(),
    })
}

/// No inferred account labels, cross-provider switch or private endpoint.
/// A ready worker grant is used only for discovery, before any user input.
pub(super) fn stored_primary(ex: &GrantExchange, hidden: &[String]) -> Option<&'static str> {
    if ex.provider != "worker"
        || ex.imported_providers != 0
        || ex.grant.is_empty()
        || jcode_serverless::TenantId::remote(&ex.tenant_id).is_err()
    {
        return None;
    }
    ["anthropic", "openai"]
        .into_iter()
        .find(|p| !provider_hidden(p, hidden) && ex.stored_providers.iter().any(|slot| slot == p))
}

pub(super) fn bootstrap_provider(
    requested: &str,
    credentials: &HashMap<String, String>,
) -> &'static str {
    match requested {
        "" | "auto" => {
            if credentials.contains_key("anthropic") {
                "anthropic"
            } else if credentials.contains_key("openai") {
                "openai"
            } else {
                "worker"
            }
        }
        "claude" | "anthropic" | "anthropic-api" => "anthropic",
        "openai" | "openai-api" => "openai",
        _ => "worker",
    }
}

#[cfg(test)]
#[path = "worker_callback_tests.rs"]
mod callback_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::RouteSelection;

    struct Local(&'static str, Mutex<bool>);

    #[async_trait::async_trait]
    impl Provider for Local {
        fn name(&self) -> &str {
            "local"
        }
        fn model(&self) -> String {
            self.0.into()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self(self.0, Mutex::new(self.automatic_model_fallback())))
        }
        fn set_model(&self, _: &str) -> Result<()> {
            *self.1.lock().unwrap() = false;
            Ok(())
        }
        fn set_onboarding_route(&self, route: &RouteSelection) -> Result<()> {
            anyhow::ensure!(
                route.model == self.0 && route.api_method == "copilot",
                "wrong route"
            );
            *self.1.lock().unwrap() = true;
            Ok(())
        }
        fn automatic_model_fallback(&self) -> bool {
            *self.1.lock().unwrap()
        }
        fn set_automatic_model_fallback_for(&self, model: &str, method: Option<&str>) {
            if model == self.0 && method == Some("copilot") {
                *self.1.lock().unwrap() = true;
            }
        }
        async fn complete(
            &self,
            _: &[crate::message::Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            panic!("readiness must not probe inference")
        }
    }

    #[tokio::test]
    async fn unbound_worker_prompt_cannot_be_sent() {
        let error = send_turn(
            "http://127.0.0.1:1",
            "test",
            "grant",
            "worker",
            "stay local",
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            jcode_provider_core::failover::MISSING_PROVIDER
        );
    }

    #[test]
    fn worker_route_rejects_placeholders_but_allows_uncatalogued_local_models() {
        let route = |model| worker_turn_route(&Local(model, Default::default()));
        for invalid in [" ", "Loading models…", "copilot models", "bad\nmodel"] {
            let error = route(invalid).unwrap_err();
            assert!(error.to_string().contains("/model"));
        }
        let custom = "local/org-model:latest";
        assert_eq!(route(custom).unwrap().model, custom);
    }

    #[test]
    fn worker_onboarding_preserves_automatic_intent_until_a_manual_pin() -> Result<()> {
        use jcode_env::EnvVarGuard;
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let _env = [
            EnvVarGuard::set(SERVERLESS_URL_ENV, "http://127.0.0.1:1"),
            EnvVarGuard::set(SERVERLESS_TENANT_ENV, "test"),
            EnvVarGuard::set(SERVERLESS_GRANT_ENV, "test-grant"),
            EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "worker"),
        ];
        let local = Arc::new(Local("future-default", Default::default()));
        let relay = ServerlessGatewayProvider::from_env_with_inference(local)?;
        let mut route = RouteSelection {
            model: relay.model(),
            api_method: "other".into(),
            runtime_key: jcode_provider_core::RuntimeKey::Copilot,
            provider_label: "Copilot".into(),
            detail: String::new(),
        };
        relay.lock_serving().model = Some("previous".into());
        assert!(relay.set_onboarding_route(&route).is_err());
        assert_eq!(relay.serving_model().as_deref(), Some("previous"));
        route.api_method = "copilot".into();
        relay.set_onboarding_route(&route)?;
        assert!(relay.serving_model().is_none());
        assert!(relay.automatic_model_fallback());
        assert!(!relay.automatic_account_failover());
        relay.set_route_selection(&route)?;
        assert!(!relay.automatic_model_fallback());
        relay.set_automatic_model_fallback_for(&route.model, Some("other"));
        assert!(!relay.automatic_model_fallback());
        relay.set_automatic_model_fallback_for(&route.model, Some(&route.api_method));
        assert!(relay.automatic_model_fallback());
        Ok(())
    }

    #[test]
    fn only_visible_native_primaries_can_replace_an_unpinned_worker_grant() {
        let mut ex = GrantExchange {
            tenant_id: "alice".into(),
            provider: "worker".into(),
            grant: "read-only".into(),
            expires_in: 3600,
            imported_providers: 0,
            stored_providers: vec!["openai#2".into(), "gemini".into()],
        };
        assert_eq!(stored_primary(&ex, &[]), None);
        ex.stored_providers
            .extend(["openai".into(), "anthropic".into()]);
        assert_eq!(stored_primary(&ex, &[]), Some("anthropic"));
        assert_eq!(stored_primary(&ex, &["claude".into()]), Some("openai"));
        assert_eq!(
            stored_primary(&ex, &["anthropic".into(), "openai".into()]),
            None
        );
        ex.imported_providers = 1;
        assert_eq!(stored_primary(&ex, &[]), None);
        ex.imported_providers = 0;
        ex.provider = "openai".into();
        assert_eq!(stored_primary(&ex, &[]), None);
    }

    #[test]
    fn unsupported_vault_slots_do_not_select_anthropic() {
        let mut credentials = HashMap::from([("gemini".into(), "key".into())]);
        assert_eq!(bootstrap_provider("auto", &credentials), "worker");
        credentials.insert("gemini#2".into(), "second".into());
        assert_eq!(bootstrap_provider("auto", &credentials), "worker");
        credentials.insert("openai".into(), "native".into());
        assert_eq!(bootstrap_provider("auto", &credentials), "openai");
        for requested in [
            "gemini",
            "gemini-api",
            "ollama",
            "openrouter",
            "bedrock",
            "copilot",
            "antigravity",
        ] {
            assert_eq!(bootstrap_provider(requested, &credentials), "worker");
        }
    }
}
