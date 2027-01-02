//! Exact model/account selection for the gateway relay. Never infer account
//! identity from a numeric vault slot or discard a saved OAuth label.

use anyhow::{Result, bail, ensure};
use jcode_serverless::gateway::TurnRoute;

#[derive(Clone)]
pub(super) struct Selection {
    pub provider: String,
    pub route: Option<TurnRoute>,
    /// The exact desktop runtime for this choice. A turn holds its own Arc,
    /// so later switches cannot redirect an already accepted worker call.
    pub bound: Option<std::sync::Arc<dyn crate::provider::Provider>>,
    pub allow_account_failover: bool,
    pub allow_model_fallback: bool,
    /// A fresh bootstrap may consume a prefetched catalog once. Unlike denial
    /// repair consent this is never restored from a saved session.
    pub initial_model_pending: bool,
    pub reasoning_effort: Option<String>,
}

/// Native vault routes are not arbitrary OpenAI-compatible endpoints. Reject
/// known mismatches without turning the offline catalog into an allowlist.
pub(super) fn compatible(provider: &str, method: Option<&str>, model: &str) -> bool {
    if model == jcode_provider_core::CHATGPT_WEB_MODEL
        || jcode_provider_core::is_model_picker_placeholder(model)
    {
        return false;
    }
    if matches!(
        (
            provider,
            jcode_provider_core::core_provider_for_model(model)
        ),
        ("openai", Some("claude" | "gemini")) | ("anthropic", Some("openai" | "gemini"))
    ) {
        return false;
    }
    !(method.is_some_and(|m| {
        matches!(
            jcode_provider_core::ModelRouteApiMethod::parse(m),
            jcode_provider_core::ModelRouteApiMethod::OpenAIOAuth
        )
    }) && jcode_provider_core::is_openai_api_only_pro_model(model))
}

impl super::ServerlessGatewayProvider {
    pub(super) fn lock_selection(&self) -> std::sync::MutexGuard<'_, Selection> {
        self.selection.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Selection {
    pub(super) fn available_efforts(&self) -> Vec<&'static str> {
        jcode_provider_core::inferred_reasoning_efforts(
            Some(&self.provider),
            self.route.as_ref().map(|route| route.model.as_str()),
        )
    }

    pub(super) fn effective_effort(&self) -> Option<String> {
        self.reasoning_effort.clone().or_else(|| {
            self.available_efforts()
                .contains(&"persistent")
                .then(|| "persistent".into())
        })
    }

    pub fn new(provider: String) -> Self {
        Self {
            provider,
            route: None,
            bound: None,
            allow_account_failover: false,
            allow_model_fallback: true,
            initial_model_pending: false,
            reasoning_effort: None,
        }
    }

    pub(super) fn select_onboarding(
        &self,
        choice: &crate::provider::RouteSelection,
        gateway_url: &str,
        keys: &[String],
    ) -> Result<Self> {
        let mut next = self.select_with_keys(&choice.routed_model_spec(), gateway_url, keys)?;
        // The catalog includes the login even when bootstrap chose it for us.
        // A model suggestion on that same login is not a manual account pin.
        // Never carry consent to a different login or a metered credential.
        if self.allow_account_failover
            && let (Some(old), Some(new)) = (&self.route, &next.route)
            && old.api_method == new.api_method
            && next.account_label().is_some()
        {
            next.allow_account_failover = true;
        }
        // An unlabelled OAuth choice may now have an uploaded account label.
        if let Some(route) = &next.route
            && route.model == choice.model
            && let Some(method) = route.api_method.as_deref()
            && (method == choice.api_method
                || method
                    .split_once('@')
                    .is_some_and(|(base, _)| base == choice.api_method))
        {
            next.allow_model_fallback = true;
            next.initial_model_pending = true;
        }
        Ok(next)
    }

    pub(super) fn enable_model_fallback_for(&mut self, model: &str, method: Option<&str>) {
        if self
            .route
            .as_ref()
            .is_some_and(|r| r.model == model && r.api_method.as_deref() == method)
        {
            self.allow_model_fallback = true;
            self.initial_model_pending = false;
        }
    }

    #[cfg(test)]
    pub(super) fn select(&self, request: &str, gateway_url: &str) -> Result<Self> {
        self.select_with_keys(
            request,
            gateway_url,
            &super::ServerlessGatewayProvider::vault_provider_keys(),
        )
    }

    pub(super) fn select_with_keys(
        &self,
        request: &str,
        gateway_url: &str,
        keys: &[String],
    ) -> Result<Self> {
        let request = request.trim();
        ensure!(!request.is_empty(), "Serverless model must not be empty");
        let host = gateway_url
            .strip_prefix("https://")
            .or_else(|| gateway_url.strip_prefix("http://"))
            .unwrap_or(gateway_url);
        // Old serverless sessions saved the relay's display name as a model.
        // It is a provider default, not an upstream model identifier.
        let mut selected = self.select_spec(
            request
                .strip_suffix(&format!(" ({host})"))
                .unwrap_or(request),
        )?;
        // Old sessions persisted the credential but not its implicit account.
        // Restore them against this upload, not an unrelated machine login.
        selected.bind_implicit_subscription(keys);
        Ok(selected)
    }

    /// Choosing OAuth specifies the billing method, not a particular login.
    /// The uploaded primary comes first. Never skip an unidentified primary to
    /// guess another login, or turn a named pin into a pooled selection.
    pub(super) fn bind_implicit_subscription(&mut self, keys: &[String]) {
        let Some(route) = self.route.as_mut() else {
            return;
        };
        let family = match route.api_method.as_deref() {
            Some("openai-oauth") => "openai",
            Some("claude-oauth") => "claude",
            _ => return,
        };
        if let Some(key) = keys
            .iter()
            .find(|key| key.split(':').next() == Some(family))
        {
            let method = super::ServerlessGatewayProvider::pool_key_to_api_method(key);
            if jcode_provider_core::oauth_account_label(&method).is_some() {
                route.api_method = Some(method);
                self.allow_account_failover = true;
            }
        }
    }

    pub(super) fn select_spec(&self, request: &str) -> Result<Self> {
        if matches!(request, "anthropic" | "claude" | "openai") {
            return Ok(Self::new(
                if request == "claude" {
                    "anthropic"
                } else {
                    request
                }
                .into(),
            ));
        }
        let model_only = !request.contains(':');
        let (provider, model, method) = if let Some((prefix, model)) = request.split_once(':') {
            ensure!(
                !model.trim().is_empty(),
                "Serverless model must not be empty"
            );
            let base = prefix.split_once('@').map_or(prefix, |(base, _)| base);
            if prefix.contains('@') {
                ensure!(
                    jcode_provider_core::oauth_account_label(prefix).is_some(),
                    "Invalid saved-account route '{prefix}'"
                );
            }
            let provider = match base {
                "claude" | "anthropic" | "claude-oauth" | "claude-api" | "anthropic-api"
                | "anthropic-api-key" => "anthropic",
                "openai" | "openai-oauth" | "openai-api" | "openai-api-key" => "openai",
                _ => bail!("Unsupported serverless model route '{prefix}'"),
            };
            let method = if prefix.contains('@') {
                Some(prefix.to_string())
            } else {
                jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(prefix)
                    .map(|route| route.route_api_method().to_string())
            };
            (provider.to_string(), model.trim().to_string(), method)
        } else {
            // Bare model switches stay on this provider and credential route.
            // Restoring a persisted session uses the qualified request helper.
            ensure!(
                self.provider != "worker",
                "Choose an available desktop route with /model"
            );
            (
                self.provider.clone(),
                request.to_string(),
                self.route
                    .as_ref()
                    .and_then(|route| route.api_method.clone()),
            )
        };
        ensure!(
            !model.chars().any(char::is_control),
            "Invalid serverless model"
        );
        ensure!(
            compatible(&provider, method.as_deref(), &model),
            "Model '{model}' cannot use this {provider} route. Choose a compatible model and account with /model. No request was sent."
        );
        let mut next = Self {
            provider,
            bound: None,
            route: Some(TurnRoute {
                model,
                api_method: method,
            }),
            // A model-only change retains the current account policy as well
            // as its credential. Only an explicit route selection pins it.
            allow_account_failover: model_only && self.allow_account_failover,
            // Even selecting the same model by name is an explicit pin.
            allow_model_fallback: false,
            initial_model_pending: false,
            reasoning_effort: None,
        };
        next.reasoning_effort = self.reasoning_effort.clone().filter(|effort| {
            let levels = next.available_efforts();
            // Preserve ordinary effort on unknown aliases, never carry Astra mode across routes.
            levels.contains(&effort.as_str()) || (levels.is_empty() && effort != "persistent")
        });
        Ok(next)
    }

    pub fn account_label(&self) -> Option<String> {
        self.route
            .as_ref()?
            .api_method
            .as_deref()
            .and_then(jcode_provider_core::oauth_account_label)
            .map(str::to_string)
    }

    pub fn explicit_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        use jcode_provider_core::{ModelRouteApiMethod, ResolvedCredential};
        let method = self.route.as_ref()?.api_method.as_deref()?;
        match ModelRouteApiMethod::parse(method) {
            ModelRouteApiMethod::ClaudeOAuth | ModelRouteApiMethod::OpenAIOAuth => {
                Some(ResolvedCredential::Oauth)
            }
            ModelRouteApiMethod::AnthropicApiKey | ModelRouteApiMethod::OpenAIApiKey => {
                Some(ResolvedCredential::ApiKey)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::live_relay::RelayItem::Event;
    use super::*;
    use crate::provider::Provider;

    fn gateway() -> super::super::ServerlessGatewayProvider {
        super::super::ServerlessGatewayProvider {
            inference: None,
            gateway_url: "https://runtime.jcode.sh".into(),
            grant: "test-grant".into(),
            grant_lifecycle: None,
            selection: std::sync::Mutex::new(Selection::new("anthropic".into())),
            serving: Default::default(),
            interrupts: Default::default(),
            execution: super::super::exec_worker::ExecutionWorker::new(
                std::env::current_dir().unwrap(),
            ),
        }
    }

    #[test]
    fn incompatible_model_never_replaces_the_saved_route() {
        let provider = gateway();
        provider.set_model("openai-oauth@work:gpt-future").unwrap();
        for wrong in [
            "Loading models…",
            "openai-oauth@work:Loading models...",
            "claude-opus-5-5",
            "openai-oauth@work:claude-opus-5-5",
            "gpt-5.4-pro",
            jcode_provider_core::CHATGPT_WEB_MODEL,
        ] {
            assert!(
                provider
                    .set_model(wrong)
                    .unwrap_err()
                    .to_string()
                    .contains("/model")
            );
            assert_eq!(provider.model(), "gpt-future");
            assert_eq!(provider.oauth_account_label().as_deref(), Some("work"));
        }
        provider.set_model("future-alias-2099").unwrap();
        provider.set_model("openai-api:gpt-5.4-pro").unwrap();
        provider
            .set_model("claude-oauth@other:claude-opus-5-5")
            .unwrap();
        assert!(provider.set_model("gpt-future").is_err());
    }

    #[tokio::test]
    async fn serverless_auto_model_is_committed_only_on_an_unresumed_first_turn() -> Result<()> {
        use crate::message::Message;

        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let _mobile = jcode_env::EnvVarGuard::remove(super::super::mobile_relay::READ_ONLY);
        let mut relay = gateway();
        // Drop each stream immediately: selection must already be committed
        // before the spawned gateway task can send the request.
        relay.gateway_url = "http://127.0.0.1:1".into();
        let method = "claude-oauth@first-submit";
        let original = jcode_provider_core::DEFAULT_CLAUDE_MODEL;
        relay.set_onboarding_route(&crate::provider::RouteSelection {
            model: original.into(),
            api_method: method.into(),
            runtime_key: jcode_provider_core::RuntimeKey::ClaudeOAuth,
            provider_label: "Claude".into(),
            detail: String::new(),
        })?;
        crate::provider::populate_anthropic_models_for_scope(
            "oauth::first-submit",
            vec![original.into(), "claude-opus-13-7".into()],
        );
        let first = [Message::user("hello")];
        let continued = [Message::assistant_text("hello"), Message::user("again")];
        for (messages, resume) in [(&first[..], Some("resume")), (&continued[..], None)] {
            let saved = relay.fork();
            drop(saved.complete(messages, &[], "", resume).await?);
            assert_eq!(saved.model(), original);
        }
        // A restored session can have neither an assistant row nor a native
        // resume token. Its saved automatic denial policy is not a new login.
        let restored = relay.fork();
        restored.set_model(&format!("{method}:{original}"))?;
        restored.set_automatic_model_fallback_for(original, Some(method));
        drop(restored.complete(&first, &[], "", None).await?);
        assert!(restored.automatic_model_fallback());
        assert_eq!(restored.model(), original);
        drop(relay.complete(&first, &[], "", None).await?);
        assert_eq!(relay.model(), "claude-opus-13-7");
        assert_eq!(relay.active_route_api_method().as_deref(), Some(method));
        crate::provider::populate_anthropic_models_for_scope(
            "oauth::first-submit",
            vec!["claude-opus-19-8".into()],
        );
        drop(relay.complete(&first, &[], "", None).await?);
        assert_eq!(relay.model(), "claude-opus-13-7");
        Ok(())
    }

    #[tokio::test]
    async fn serverless_onboarding_choice_survives_resume_but_same_model_pin_revokes_it() {
        use crate::{agent::Agent, session::Session, tool::Registry};
        use std::sync::Arc;

        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let model = jcode_provider_core::DEFAULT_OPENAI_MODEL;
        let route = crate::provider::RouteSelection {
            model: model.into(),
            api_method: "openai-oauth@a".into(),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
            provider_label: "OpenAI".into(),
            detail: String::new(),
        };
        let original = Arc::new(gateway());
        let mut agent = Agent::new(original.clone(), Registry::empty());
        agent.set_route_selection_from_auth(&route).unwrap();
        assert!(original.automatic_model_fallback());
        assert!(!original.automatic_account_failover());
        agent.persist_session_now().unwrap();
        let id = agent.session_id().to_owned();
        drop(agent);
        for automatic in [true, false] {
            let relay = Arc::new(gateway());
            let mut agent = Agent::new_with_session(
                relay.clone(),
                Registry::empty(),
                Session::load(&id).unwrap(),
                None,
            );
            agent.ensure_session_lease().unwrap();
            assert_eq!(relay.automatic_model_fallback(), automatic);
            assert_eq!(relay.oauth_account_label().as_deref(), Some("a"));
            agent.set_route_selection(&route).unwrap();
            assert!(!relay.automatic_model_fallback());
            agent.persist_session_now().unwrap();
        }
    }

    #[tokio::test]
    async fn serverless_onboarding_reuses_only_the_same_automatic_oauth_source() -> Result<()> {
        use crate::{agent::Agent, provider::RouteSelection, tool::Registry};
        use jcode_provider_core::RuntimeKey;

        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let _keys = jcode_env::EnvVarGuard::set(
            super::super::SERVERLESS_VAULT_KEYS_ENV,
            "openai-api,openai:primary,openai:other",
        );
        let relay = std::sync::Arc::new(gateway());
        let mut agent = Agent::new(relay.clone(), Registry::empty());
        let mut route = RouteSelection {
            model: "gpt-future".into(),
            api_method: "openai-oauth".into(),
            runtime_key: RuntimeKey::OpenAIOAuth,
            provider_label: "OpenAI".into(),
            detail: String::new(),
        };
        // Choosing the method manually pins the model, not the implicit login.
        agent.set_route_selection(&route)?;
        let saved = agent.session_for_split();
        assert_eq!(
            saved.route_api_method.as_deref(),
            Some("openai-oauth@primary")
        );
        assert!(saved.allow_account_failover && !saved.allow_model_fallback);
        agent.set_route_selection_from_auth(&route)?;
        assert!(relay.automatic_account_failover() && relay.automatic_model_fallback());

        // A catalog refresh supplies the exact login even for an automatic choice.
        route.api_method = "openai-oauth@primary".into();
        route.model = "gpt-future-2".into();
        agent.set_route_selection_from_auth(&route)?;
        assert!(relay.automatic_account_failover() && relay.lock_selection().initial_model_pending);
        let saved = agent.session_for_split();
        assert!(saved.allow_account_failover && saved.allow_model_fallback);
        for (api_method, runtime_key) in [
            ("openai-oauth@other", RuntimeKey::OpenAIOAuth),
            ("openai-api-key", RuntimeKey::OpenAIApiKey),
        ] {
            let fork = relay.fork();
            fork.set_onboarding_route(&RouteSelection {
                api_method: api_method.into(),
                runtime_key,
                ..route.clone()
            })?;
            assert_eq!(fork.active_route_api_method().as_deref(), Some(api_method));
            assert!(!fork.automatic_account_failover());
        }
        agent.set_route_selection(&route)?;
        assert!(!relay.automatic_account_failover() && !relay.automatic_model_fallback());
        agent.set_route_selection_from_auth(&route)?;
        assert!(!relay.automatic_account_failover());
        assert!(!agent.session_for_split().allow_account_failover);
        Ok(())
    }

    #[tokio::test]
    async fn serverless_restore_keeps_legacy_oauth_source_and_policy_together() -> Result<()> {
        use crate::{agent::Agent, session::Session, tool::Registry};

        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let _keys = jcode_env::EnvVarGuard::set(
            super::super::SERVERLESS_VAULT_KEYS_ENV,
            "anthropic-api,claude:primary,claude:other",
        );
        for (key, method, saved_auto, label, automatic) in [
            ("serverless", Some("claude-oauth"), false, "primary", true),
            ("claude-oauth@other", None, true, "other", true),
            ("claude-oauth@other", None, false, "other", false),
        ] {
            let mut session = Session::create(None, None);
            session.model = Some("claude-opus-5-5".into());
            session.provider_key = Some(key.into());
            session.route_api_method = method.map(str::to_owned);
            session.allow_account_failover = saved_auto;
            session.allow_model_fallback = automatic;
            let relay = std::sync::Arc::new(gateway());
            let agent = Agent::new_with_session(relay.clone(), Registry::empty(), session, None);
            agent.ensure_session_lease()?;
            assert_eq!(relay.oauth_account_label().as_deref(), Some(label));
            assert_eq!(relay.automatic_account_failover(), automatic);
            assert_eq!(relay.automatic_model_fallback(), automatic);
            assert!(!relay.lock_selection().initial_model_pending);
            let saved = agent.session_for_split();
            assert_eq!(saved.allow_account_failover, automatic);
            if automatic {
                assert_eq!(saved.route_api_method, relay.active_route_api_method());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn serverless_split_restores_account_policy_not_just_the_label() {
        use crate::{agent::Agent, session::Session, tool::Registry};
        use std::sync::Arc;

        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        for automatic in [false, true] {
            let original = Arc::new(gateway());
            original.set_model("openai-oauth@a:gpt-future").unwrap();
            original.selection.lock().unwrap().allow_account_failover = automatic;
            let mut parent = Agent::new(original, Registry::empty());
            parent.persist_session_now().unwrap();
            let (child, _) = crate::server::fork_session(parent.session_id(), None).unwrap();

            let relay = Arc::new(gateway());
            // The fresh process can start with the opposite policy.
            relay.selection.lock().unwrap().allow_account_failover = !automatic;
            let mut agent = Agent::new_with_session(
                relay.clone(),
                Registry::empty(),
                Session::load(&child).unwrap(),
                None,
            );
            agent.ensure_session_lease().unwrap();
            assert_eq!(relay.oauth_account_label().as_deref(), Some("a"));
            assert_eq!(
                relay.selection.lock().unwrap().allow_account_failover,
                automatic
            );
            agent.set_model("gpt-future-2").unwrap();
            assert_eq!(
                relay.selection.lock().unwrap().allow_account_failover,
                automatic
            );
            agent.set_model("openai-oauth@a:gpt-future-2").unwrap();
            assert!(!relay.selection.lock().unwrap().allow_account_failover);
            assert!(!agent.session_for_split().allow_account_failover);
            agent.enable_account_failover().unwrap();
            assert!(relay.automatic_account_failover());
            assert!(agent.session_for_split().allow_account_failover);
            assert!(Session::load(&child).unwrap().allow_account_failover);
            assert_eq!(relay.model(), "gpt-future-2");
            assert_eq!(relay.oauth_account_label().as_deref(), Some("a"));
        }
    }

    #[tokio::test]
    async fn serverless_auto_account_refuses_a_different_live_route_or_model() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let relay = std::sync::Arc::new(gateway());
        relay.set_model("openai-oauth@a:gpt-future").unwrap();
        let mut agent = crate::agent::Agent::new(relay.clone(), crate::tool::Registry::empty());
        for live in ["openai-oauth@b:gpt-future", "openai-oauth@a:gpt-other"] {
            relay.set_model(live).unwrap();
            assert!(agent.enable_account_failover().is_err());
            assert!(!relay.automatic_account_failover());
            let saved = agent.session_for_split();
            assert_eq!(saved.model.as_deref(), Some("gpt-future"));
            assert_eq!(saved.route_api_method.as_deref(), Some("openai-oauth@a"));
            assert!(!saved.allow_account_failover);
        }
        relay.set_model("openai-oauth@a:gpt-future").unwrap();
        let mut missing = agent.session_for_split().clone();
        missing.model = None;
        let err = missing.enable_account_failover(relay.as_ref()).unwrap_err();
        assert!(err.to_string().contains("Select a serverless model"));
        assert!(!relay.automatic_account_failover());
        assert!(!missing.allow_account_failover);
    }

    #[tokio::test]
    async fn serverless_bare_provider_after_api_does_not_repin_a_credential_on_fork() {
        use crate::{agent::Agent, session::Session, tool::Registry};
        use std::sync::Arc;
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let mut agent = Agent::new(Arc::new(gateway()), Registry::empty());
        agent.set_model("openai-api:gpt-future").unwrap();
        agent.set_model("openai:gpt-future").unwrap();
        agent.persist_session_now().unwrap();
        let (id, _) = crate::server::fork_session(agent.session_id(), None).unwrap();
        let child = Session::load(&id).unwrap();
        assert_eq!(child.route_api_method, None);
        assert_eq!(child.provider_key.as_deref(), Some("openai"));
        let relay = Arc::new(gateway());
        let _child = Agent::new_with_session(relay.clone(), Registry::empty(), child, None);
        assert_eq!(relay.model(), "gpt-future");
        assert_eq!(relay.active_route_api_method(), None);
        assert_eq!(relay.selection.lock().unwrap().provider, "openai");
    }

    #[tokio::test]
    async fn serverless_auto_account_never_enrolls_manual_routes_or_unlabelled_credentials() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let mut pool = crate::auth::account_pool::AccountPool::default();
        pool.excluded.push("openai:manual".into());
        pool.save().unwrap();
        let relay = std::sync::Arc::new(gateway());
        let mut agent = crate::agent::Agent::new(relay.clone(), crate::tool::Registry::empty());
        for method in ["openai-api", "openai-oauth", "openai-oauth@manual"] {
            agent.set_model(&format!("{method}:gpt-future")).unwrap();
            assert!(agent.enable_account_failover().is_err());
            assert!(!relay.automatic_account_failover());
        }
    }

    #[tokio::test]
    async fn restored_serverless_saved_account_passes_lease_guard_without_local_login() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let provider = std::sync::Arc::new(gateway());
        let mut session = crate::session::Session::create(None, None);
        session.model = Some("claude-opus-5-5".into());
        session.provider_key = Some("claude-oauth".into());
        session.route_api_method = Some("claude-oauth@claude-otter".into());
        let agent = crate::agent::Agent::new_with_session(
            provider.clone(),
            crate::tool::Registry::empty(),
            session,
            None,
        );
        assert_eq!(provider.model(), "claude-opus-5-5");
        assert_eq!(
            provider.oauth_account_label().as_deref(),
            Some("claude-otter")
        );
        assert!(agent.ensure_session_lease().is_ok());
        // A real missing/wrong binding must still fail closed.
        provider
            .set_model("claude-oauth@other:claude-opus-5-5")
            .unwrap();
        assert!(
            agent
                .ensure_session_lease()
                .unwrap_err()
                .to_string()
                .contains("Saved account 'claude-otter'")
        );
    }

    #[test]
    fn serverless_persistent_effort_is_model_scoped() {
        let provider = gateway();
        provider
            .set_model("openai-oauth@personal:gpt-6.3-astra")
            .unwrap();
        assert_eq!(provider.reasoning_effort().as_deref(), Some("persistent"));
        provider.set_reasoning_effort("low").unwrap();
        assert_eq!(provider.reasoning_effort().as_deref(), Some("low"));
        provider.set_reasoning_effort("persistent").unwrap();
        assert!(provider.set_reasoning_effort("minimal").is_err());
        assert_eq!(provider.reasoning_effort().as_deref(), Some("persistent"));
        provider
            .set_model("claude-oauth@claude-otter:claude-opus-5-5")
            .unwrap();
        assert_eq!(provider.reasoning_effort(), None);
        assert!(provider.set_reasoning_effort("persistent").is_err());
    }

    #[test]
    fn fork_model_switch_does_not_change_parent_account_or_model() {
        let provider = gateway();
        provider
            .set_model("claude-oauth@claude-otter:claude-opus-5-5")
            .unwrap();
        provider.set_reasoning_effort("high").unwrap();
        let fork = provider.fork();
        assert_eq!(fork.reasoning_effort().as_deref(), Some("high"));
        fork.set_reasoning_effort("low").unwrap();
        fork.set_model("openai-oauth@personal:gpt-future").unwrap();
        assert_eq!(provider.model(), "claude-opus-5-5");
        assert_eq!(
            provider.oauth_account_label().as_deref(),
            Some("claude-otter")
        );
        assert_eq!(fork.model(), "gpt-future");
        assert_eq!(fork.oauth_account_label().as_deref(), Some("personal"));
        assert_eq!(fork.reasoning_effort().as_deref(), Some("low"));
        assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));
        assert!(provider.set_reasoning_effort("not-an-effort").is_err());
    }

    #[test]
    fn explicit_credential_metadata_tracks_session_pin_not_local_login() {
        use jcode_provider_core::ResolvedCredential;
        let provider = gateway();
        assert_eq!(provider.active_resolved_credential(), None);
        provider.set_model("claude-oauth@work:opus").unwrap();
        assert_eq!(
            provider.active_explicit_credential(),
            Some(ResolvedCredential::Oauth)
        );
        let fork = provider.fork();
        fork.set_model("openai-api:gpt-future").unwrap();
        assert_eq!(
            fork.active_resolved_credential(),
            Some(ResolvedCredential::ApiKey)
        );
        assert_eq!(
            provider.active_resolved_credential(),
            Some(ResolvedCredential::Oauth)
        );
        provider.set_model("sonnet-future").unwrap();
        assert_eq!(
            provider.active_resolved_credential(),
            Some(ResolvedCredential::Oauth)
        );
        provider.set_model("openai").unwrap();
        assert_eq!(provider.active_resolved_credential(), None);
        assert_eq!(provider.oauth_account_label(), None);
    }

    #[test]
    fn serverless_served_credential_supersedes_pin_until_route_switch() {
        use jcode_provider_core::ResolvedCredential;
        let provider = gateway();
        provider.set_model("claude-oauth@work:opus").unwrap();
        provider.lock_serving().account = Some("anthropic-api".into());
        assert_eq!(
            provider.active_resolved_credential(),
            Some(ResolvedCredential::ApiKey)
        );
        assert_eq!(provider.serving_oauth_account_label(), None);
        provider.set_model("claude-oauth@other:opus").unwrap();
        assert_eq!(provider.serving_account_key(), None);
        assert_eq!(
            provider.serving_oauth_account_label().as_deref(),
            Some("other")
        );
    }

    #[tokio::test]
    async fn serverless_model_is_a_validated_receipt_not_a_selected_route() {
        use super::super::live_relay::serving_stream;
        use crate::message::StreamEvent;
        use futures::StreamExt;

        let provider = gateway();
        let selected = provider.model();
        assert_eq!(selected, "anthropic (runtime.jcode.sh)");
        assert_eq!(provider.serving_provider().as_deref(), Some("anthropic"));
        assert_eq!(provider.serving_model(), None);
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut stream = serving_stream(&provider, "anthropic", rx);
        for model in [
            selected.as_str(),
            "",
            "  ",
            "unknown",
            "serverless",
            "invalid\nmodel",
            "https://private",
            "sk-example",
            "gpt-wrong-family",
            "claude-actual",
            "claude-actual",
            "claude-late",
        ] {
            tx.try_send(Event(Ok(StreamEvent::ResolvedModel {
                model: model.into(),
            })))
            .unwrap();
        }
        drop(tx);
        assert_eq!(
            provider.serving_model(),
            None,
            "queued events must not overtake consumption"
        );
        assert!(matches!(stream.next().await.unwrap().unwrap(),
            StreamEvent::ResolvedModel { model } if model == "claude-actual"));
        assert_eq!(provider.serving_model().as_deref(), Some("claude-actual"));
        assert_eq!(provider.model(), selected);
        assert!(provider.lock_selection().route.is_none());
        assert_eq!(provider.fork().serving_model(), None);

        provider.set_model("openai").unwrap();
        assert_eq!(provider.serving_model(), None);
        assert_eq!(provider.serving_provider().as_deref(), Some("openai"));
        provider.set_model("anthropic").unwrap();
        assert!(
            stream.next().await.is_none(),
            "old stream survived a route round trip"
        );
        assert_eq!(provider.serving_model(), None);
    }

    #[tokio::test]
    async fn legacy_call_clears_model_and_supersedes_queued_receipts_on_the_same_route() {
        use super::super::live_relay::serving_stream;
        use crate::message::StreamEvent;
        use futures::StreamExt;

        let provider = gateway();
        provider.set_model("openai-oauth@work:gpt-alias").unwrap();
        provider.lock_serving().account = Some("openai-api".into());
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let mut old = serving_stream(&provider, "openai", rx);
        for model in ["gpt-live", "gpt-live", "gpt-refined", "gpt-late"] {
            tx.try_send(Event(Ok(StreamEvent::ResolvedModel {
                model: model.into(),
            })))
            .unwrap();
        }
        drop(tx);
        for expected in ["gpt-live", "gpt-refined"] {
            assert!(matches!(old.next().await.unwrap().unwrap(),
                StreamEvent::ResolvedModel { model } if model == expected));
            assert_eq!(provider.serving_model().as_deref(), Some(expected));
            assert_eq!(provider.serving_account_key(), None);
        }
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let mut legacy = serving_stream(&provider, "openai", rx);
        assert_eq!(provider.serving_model(), None);
        tx.try_send(Event(Ok(StreamEvent::MessageEnd { stop_reason: None })))
            .unwrap();
        assert!(matches!(
            legacy.next().await,
            Some(Ok(StreamEvent::MessageEnd { .. }))
        ));
        assert!(old.next().await.is_none());
        assert_eq!(provider.serving_model(), None);
        assert_eq!(provider.model(), "gpt-alias");
        assert_eq!(
            provider.active_route_api_method().as_deref(),
            Some("openai-oauth@work")
        );
    }

    #[tokio::test]
    async fn hosted_receipt_reconfirms_same_identity_after_handoff_or_rollback() -> Result<()> {
        use super::super::{
            handoff::FinishedTurn,
            live_relay::{self, RelayItem},
        };
        use crate::message::StreamEvent as S;
        use futures::StreamExt;
        use jcode_provider_core::ResolvedCredential::ApiKey;
        let provider = gateway();
        provider.set_model("openai-api:gpt-5.4")?;
        for reset in [
            RelayItem::Reset,
            Event(Ok(S::RetryRollback { attempt: 1, max: 2 })),
        ] {
            let (tx, rx) = tokio::sync::mpsc::channel(12);
            let mut stream = live_relay::serving_stream(&provider, "openai", rx);
            let rollback = matches!(reset, Event(_));
            let account = Some("openai-api".to_owned());
            let model = Some("gpt-5.4".to_owned());
            for e in live_relay::identity_events(account.clone(), model.clone()) {
                tx.try_send(Event(Ok(e))).unwrap();
            }
            tx.try_send(reset).unwrap();
            live_relay::finish(
                &tx,
                FinishedTurn {
                    response: String::new(),
                    served_account: account,
                    served_model: model,
                    response_usage: None,
                    session_api_cost: None,
                },
                "openai",
                &Default::default(),
                None,
            )
            .await;
            drop(tx);
            for round in 0..2 {
                if rollback && round == 1 {
                    assert!(matches!(
                        stream.next().await.unwrap()?,
                        S::RetryRollback { .. }
                    ));
                    assert_eq!(provider.active_resolved_credential(), None);
                    assert_eq!(provider.serving_model(), None);
                }
                assert!(
                    matches!(stream.next().await.unwrap()?, S::ServingAccount {account_key} if account_key == "openai-api")
                );
                assert_eq!(provider.active_resolved_credential(), Some(ApiKey));
                assert!(
                    matches!(stream.next().await.unwrap()?, S::ResolvedModel {model} if model == "gpt-5.4")
                );
            }
            assert!(matches!(
                stream.next().await.unwrap()?,
                S::MessageEnd { .. }
            ));
            assert!(stream.next().await.is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn hosted_receipt_without_account_clears_pin_and_same_model_progress() -> Result<()> {
        use super::super::{handoff::FinishedTurn, live_relay};
        use crate::message::StreamEvent as S;
        use futures::StreamExt;
        let provider = gateway();
        provider.set_model("openai-oauth@work:gpt-5.4")?;
        for progress in [false, true] {
            provider.lock_serving().account = Some("openai-api".into());
            let (tx, rx) = tokio::sync::mpsc::channel(12);
            let mut stream = live_relay::serving_stream(&provider, "openai", rx);
            let model = Some("gpt-5.4".to_owned());
            if progress {
                for e in live_relay::identity_events(Some("openai-api".into()), model.clone()) {
                    tx.try_send(Event(Ok(e))).unwrap();
                }
                assert!(matches!(
                    stream.next().await.unwrap()?,
                    S::ServingAccount { .. }
                ));
                assert!(matches!(
                    stream.next().await.unwrap()?,
                    S::ResolvedModel { .. }
                ));
                assert!(provider.active_resolved_credential().is_some());
            }
            live_relay::finish(
                &tx,
                FinishedTurn {
                    response: String::new(),
                    served_account: None,
                    served_model: model,
                    session_api_cost: None,
                    response_usage: Some(jcode_serverless::gateway::ResponseUsage {
                        input_tokens: Some(1000),
                        output_tokens: Some(1000),
                        ..Default::default()
                    }),
                },
                "openai",
                &Default::default(),
                None,
            )
            .await;
            drop(tx);
            assert!(
                matches!(stream.next().await.unwrap()?, S::ResolvedModel { model } if model == "gpt-5.4")
            );
            assert_eq!(provider.serving_account_key(), None);
            assert_eq!(provider.serving_oauth_account_label(), None);
            assert_eq!(provider.active_resolved_credential(), None);
            assert_eq!(provider.oauth_account_label().as_deref(), Some("work"));
            assert!(matches!(
                stream.next().await.unwrap()?,
                S::InputIncludesCache(true)
            ));
            assert!(matches!(
                stream.next().await.unwrap()?,
                S::TokenUsage {
                    input_tokens: Some(1000),
                    output_tokens: Some(1000),
                    ..
                }
            ));
            assert!(matches!(
                stream.next().await.unwrap()?,
                S::MessageEnd { .. }
            ));
            assert!(stream.next().await.is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn serverless_receipt_is_reset_when_the_provider_is_rebound_to_a_new_session() {
        use crate::message::StreamEvent;
        use futures::StreamExt;
        let provider = gateway();
        provider.set_session_id("first");
        provider
            .set_model("openai-oauth@configured:gpt-future")
            .unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(3);
        let mut old = super::super::live_relay::serving_stream(&provider, "openai", rx);
        provider.lock_serving().account = Some("openai:rotated".into());
        provider.lock_serving().model = Some("gpt-snapshot".into());
        provider.set_session_id("first");
        assert_eq!(provider.serving_model().as_deref(), Some("gpt-snapshot"));
        assert_eq!(
            provider.serving_oauth_account_label().as_deref(),
            Some("rotated")
        );
        provider.set_session_id("next");
        assert!(provider.serving_account_key().is_none());
        assert_eq!(provider.serving_model(), None);
        assert_eq!(
            provider.serving_oauth_account_label().as_deref(),
            Some("configured")
        );
        provider.lock_serving().account = Some("openai-api".into());
        tx.send(Event(Ok(StreamEvent::ServingAccount {
            account_key: "openai:old".into(),
        })))
        .await
        .unwrap();
        tx.send(Event(Ok(StreamEvent::ResolvedModel {
            model: "gpt-old".into(),
        })))
        .await
        .unwrap();
        tx.send(Event(Ok(StreamEvent::MessageEnd { stop_reason: None })))
            .await
            .unwrap();
        drop(tx);
        assert!(matches!(
            old.next().await,
            Some(Ok(StreamEvent::MessageEnd { .. }))
        ));
        assert_eq!(
            provider.serving_account_key().as_deref(),
            Some("openai-api")
        );
        assert_eq!(provider.serving_model(), None);
    }

    #[test]
    fn saved_account_identity_and_exact_model_survive_restore() {
        let selected = Selection::new("anthropic".into())
            .select(
                "claude-oauth@claude-otter:claude-opus-5-5",
                "https://runtime.jcode.sh",
            )
            .unwrap();
        assert_eq!(selected.provider, "anthropic");
        assert_eq!(selected.account_label().as_deref(), Some("claude-otter"));
        assert_eq!(selected.route.as_ref().unwrap().model, "claude-opus-5-5");
        let changed = selected
            .select("claude-sonnet-5", "https://runtime.jcode.sh")
            .unwrap();
        assert_eq!(changed.account_label(), selected.account_label());
        assert_eq!(changed.route.unwrap().model, "claude-sonnet-5");
    }

    #[test]
    fn model_only_switch_preserves_automatic_routing_but_explicit_pin_disables_it() {
        let mut automatic = Selection::new("anthropic".into())
            .select("claude-oauth@work:opus", "https://runtime.jcode.sh")
            .unwrap();
        automatic.allow_account_failover = true;
        automatic.reasoning_effort = Some("high".into());
        let changed = automatic
            .select("sonnet-future", "https://runtime.jcode.sh")
            .unwrap();
        assert!(changed.allow_account_failover);
        assert_eq!(changed.account_label().as_deref(), Some("work"));
        assert_eq!(changed.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(changed.route.as_ref().unwrap().model, "sonnet-future");

        let pinned = changed
            .select(
                "claude-oauth@work:sonnet-future",
                "https://runtime.jcode.sh",
            )
            .unwrap();
        assert!(!pinned.allow_account_failover);
        assert!(
            !pinned
                .select("opus-future", "https://runtime.jcode.sh")
                .unwrap()
                .allow_account_failover
        );
        assert!(
            !changed
                .select("openai-api:gpt-future", "https://runtime.jcode.sh")
                .unwrap()
                .allow_account_failover
        );
    }

    #[test]
    fn switching_provider_drops_old_pin_but_api_route_remains_explicit() {
        let selected = Selection::new("anthropic".into())
            .select("claude-oauth@work:opus", "https://runtime.jcode.sh")
            .unwrap();
        let openai = selected
            .select("openai-api:gpt-future", "https://runtime.jcode.sh")
            .unwrap();
        assert_eq!(openai.provider, "openai");
        assert_eq!(openai.account_label(), None);
        assert_eq!(
            openai.route.unwrap().api_method.as_deref(),
            Some("openai-api-key")
        );
        assert!(
            selected
                .select("openai", "https://runtime.jcode.sh")
                .unwrap()
                .route
                .is_none()
        );
        assert!(
            selected
                .select("cursor:model", "https://runtime.jcode.sh")
                .is_err()
        );
        assert!(
            selected
                .select("claude-oauth@work@other:model", "https://runtime.jcode.sh")
                .is_err()
        );
    }

    #[test]
    fn legacy_gateway_display_is_not_sent_as_upstream_model() {
        let selected = Selection::new("openai".into())
            .select("anthropic (runtime.jcode.sh)", "https://runtime.jcode.sh")
            .unwrap();
        assert_eq!(selected.provider, "anthropic");
        assert!(selected.route.is_none());
    }
}
