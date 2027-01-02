use super::*;

/// Provider that only has the Claude OAuth credential: any request pinned to
/// the API-key route fails exactly like the real runtime does.
#[derive(Clone, Default)]
struct OAuthOnlyClaudeProvider {
    model: Arc<std::sync::Mutex<String>>,
    set_model_requests: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl Provider for OAuthOnlyClaudeProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("OAuthOnlyClaudeProvider does not complete requests")
    }

    fn name(&self) -> &str {
        "Claude"
    }

    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }

    fn set_model(&self, request: &str) -> Result<()> {
        self.set_model_requests
            .lock()
            .unwrap()
            .push(request.to_string());
        if request.starts_with("claude-api:") {
            anyhow::bail!("No Anthropic API key found");
        }
        let model = request
            .split_once(':')
            .map(|(_, model)| model)
            .unwrap_or(request);
        *self.model.lock().unwrap() = model.to_string();
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

/// A session created while the deployment used an Anthropic API key, resumed
/// after it moved to Claude OAuth, must come back on OAuth and persist that
/// route. Before the fix the restore failed, the stale `provider_key` stayed
/// on disk, and every swarm worker inheriting it died with
/// "No Anthropic API key found".
#[tokio::test]
async fn resume_heals_stale_credential_route_after_credential_type_change() {
    let _guard = crate::storage::lock_test_env();
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => crate::env::set_var(key, value),
                    None => crate::env::remove_var(key),
                }
            }
            crate::config::Config::invalidate_cache();
        }
    }
    let _restore = RestoreEnv(
        ["JCODE_HOME", "JCODE_RUNTIME_PROVIDER"]
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect(),
    );
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_RUNTIME_PROVIDER", "claude");
    crate::config::Config::invalidate_cache();

    let mut stale = crate::session::Session::create_with_id(
        "session_stale_api_key_route".to_string(),
        None,
        None,
    );
    stale.model = Some("claude-sonnet-5".to_string());
    stale.provider_key = Some("anthropic-api".to_string());
    stale.route_api_method = None;
    stale.save_prepared().expect("persist stale session");

    let provider = Arc::new(OAuthOnlyClaudeProvider::default());
    let provider_dyn: Arc<dyn Provider> = provider.clone();
    let registry = Registry::new(provider_dyn.clone()).await;
    let mut agent = Agent::new(provider_dyn, registry);
    agent
        .restore_session("session_stale_api_key_route")
        .expect("restore stale session");

    assert_eq!(
        provider.set_model_requests.lock().unwrap().as_slice(),
        [
            "claude-api:claude-sonnet-5",
            "claude-api:claude-sonnet-5",
            "claude-oauth:claude-sonnet-5"
        ],
        "restore tries the persisted route (plus the auth-refresh retry), then the runtime's"
    );
    assert_eq!(agent.provider_model(), "claude-sonnet-5");
    assert_eq!(
        agent.session_provider_key().as_deref(),
        Some("claude-oauth")
    );
    assert_eq!(
        agent.session_route_api_method().as_deref(),
        Some("claude-oauth")
    );

    // What a swarm spawn reads when the coordinator is mid-turn.
    let persisted = crate::session::Session::load("session_stale_api_key_route").unwrap();
    assert_eq!(persisted.provider_key.as_deref(), Some("claude-oauth"));
    assert_eq!(persisted.route_api_method.as_deref(), Some("claude-oauth"));
    assert_eq!(
        crate::provider::MultiProvider::model_switch_request_for_session_route(
            "claude-sonnet-5",
            persisted.provider_key.as_deref(),
            persisted.route_api_method.as_deref(),
        ),
        "claude-oauth:claude-sonnet-5",
        "workers inheriting the healed session must target the live credential"
    );
}

#[derive(Clone)]
struct ExplicitRelayRouteProvider(&'static str);

#[async_trait]
impl Provider for ExplicitRelayRouteProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("route identity test never executes inference")
    }
    fn name(&self) -> &str {
        "serverless"
    }
    fn model(&self) -> String {
        "gpt-future-2099".into()
    }
    fn set_model(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn active_route_api_method(&self) -> Option<String> {
        Some(self.0.into())
    }
    fn oauth_account_label(&self) -> Option<String> {
        jcode_provider_core::oauth_account_label(self.0).map(str::to_owned)
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn relay_upstream_identity_wins_over_generic_name_and_stale_session_route() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for method in ["openai-oauth@work", "claude-oauth@work", "openai-api-key"] {
        let provider: Arc<dyn Provider> = Arc::new(ExplicitRelayRouteProvider(method));
        let mut agent = Agent::new(provider, Registry::empty());
        assert_eq!(agent.session.route_api_method.as_deref(), Some(method));
        agent.persist_session_now().unwrap();
        assert_eq!(
            crate::session::Session::load(&agent.session.id)
                .unwrap()
                .route_api_method
                .as_deref(),
            Some(method)
        );
        agent.session.route_api_method = Some("claude-oauth@stale".into());
        assert_eq!(agent.session_route_api_method().as_deref(), Some(method));
        agent.set_model("gpt-future-2099").unwrap();
        assert_eq!(agent.session.route_api_method.as_deref(), Some(method));
        agent.persist_session_now().unwrap();
        let saved = crate::session::Session::load(&agent.session.id).unwrap();
        assert_eq!(saved.route_api_method.as_deref(), Some(method));
    }
}

fn hosted_openai_session() -> Session {
    let mut session = Session::create(None, None);
    session.runtime = Some("serverless".into());
    session.provider_key = Some("serverless".into());
    session.route_api_method = Some("openai-oauth@work".into());
    session.model = Some("gpt-6.3-astra".into());
    session
}

#[derive(Clone, Default)]
struct LocalOpenAi(Arc<std::sync::atomic::AtomicBool>);

#[async_trait]
impl Provider for LocalOpenAi {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("resume must not send inference")
    }
    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        if self.0.load(std::sync::atomic::Ordering::Relaxed) {
            "gpt-6.3-astra".into()
        } else {
            "gpt-5.5".into()
        }
    }
    fn oauth_account_label(&self) -> Option<String> {
        Some(if self.0.load(std::sync::atomic::Ordering::Relaxed) {
            "work".into()
        } else {
            "personal".into()
        })
    }
    fn set_model(&self, request: &str) -> Result<()> {
        anyhow::ensure!(request == "openai-oauth@work:gpt-6.3-astra", "unavailable");
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn local_resume_replaces_the_hosted_wrapper_and_persists_the_named_route() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut session = hosted_openai_session();
    session.save_prepared().unwrap();
    let mut agent = Agent::new(Arc::new(LocalOpenAi::default()), Registry::empty());
    agent
        .restore_session_deferring_save(&session.id, None)
        .unwrap();
    assert_eq!(agent.provider_name(), "OpenAI");
    assert_eq!(agent.provider_model(), "gpt-6.3-astra");
    assert_eq!(
        agent
            .provider_handle()
            .serving_oauth_account_label()
            .as_deref(),
        Some("work")
    );
    assert_eq!(agent.session_provider_key(), session.route_api_method);
    assert_eq!(agent.session_route_api_method(), session.route_api_method);
    assert_eq!(agent.session.runtime, None);
    agent.ensure_session_lease().unwrap();
    agent.persist_restored_session();
    let saved = Session::load(&session.id).unwrap();
    assert_eq!(saved.runtime, None);
    assert_eq!(saved.provider_key, session.route_api_method);
    assert_eq!(saved.route_api_method, session.route_api_method);
    assert_eq!(saved.model, session.model);
    assert!(!saved.allow_account_failover && !saved.allow_model_fallback);
}

#[tokio::test]
async fn local_resume_refuses_to_run_on_a_different_account_or_model() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for method in ["openai-oauth@work", "openai-oauth@personal"] {
        let mut session = hosted_openai_session();
        session.route_api_method = Some(method.into());
        session.model = Some("unavailable".into());
        let mut agent = Agent::new_with_session(
            Arc::new(LocalOpenAi::default()),
            Registry::empty(),
            session,
            None,
        );
        assert!(agent.ensure_session_lease().is_err());
        assert_eq!(agent.session.runtime, None);
        assert_eq!(agent.session.provider_key.as_deref(), Some("serverless"));
        assert_eq!(agent.session.route_api_method.as_deref(), Some(method));
        assert_eq!(agent.session.model.as_deref(), Some("unavailable"));
        agent.set_model("openai-oauth@work:gpt-6.3-astra").unwrap();
        agent.ensure_session_lease().unwrap();
        assert_eq!(
            agent.session.provider_key.as_deref(),
            Some("openai-oauth@work")
        );
    }
}

#[tokio::test]
async fn local_resume_cannot_heal_a_hosted_billing_pin_onto_another_credential() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut session = hosted_openai_session();
    session.runtime = Some("serverless · region".into());
    session.provider_key = Some("anthropic-api".into());
    session.route_api_method = None;
    session.model = Some("claude-sonnet-5".into());
    session.save_prepared().unwrap();
    let provider = Arc::new(OAuthOnlyClaudeProvider::default());
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    agent.restore_session(&session.id).unwrap();
    let saved = Session::load(&session.id).unwrap();
    assert_eq!(saved.runtime, None);
    assert_eq!(saved.provider_key.as_deref(), Some("serverless"));
    assert_eq!(saved.route_api_method.as_deref(), Some("anthropic-api-key"));
    assert_eq!(saved.model, session.model);
    assert_eq!(
        provider.set_model_requests.lock().unwrap().as_slice(),
        ["claude-api:claude-sonnet-5", "claude-api:claude-sonnet-5"]
    );
    assert!(agent.ensure_session_lease().is_err());
    agent.set_model("claude-oauth:claude-sonnet-5").unwrap();
    agent.ensure_session_lease().unwrap();
    assert_eq!(agent.session.provider_key.as_deref(), Some("claude-oauth"));
    assert_eq!(agent.session.route_api_method, None);
}

#[tokio::test]
async fn local_resume_preserves_a_hosted_account_key_when_the_login_is_missing() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut session = hosted_openai_session();
    session.provider_key = Some("openai-oauth@missing".into());
    session.route_api_method = None;
    let agent = Agent::new_with_session(
        Arc::new(LocalOpenAi::default()),
        Registry::empty(),
        session,
        None,
    );
    assert!(
        agent
            .ensure_session_lease()
            .unwrap_err()
            .to_string()
            .contains("missing")
    );
    assert_eq!(agent.session.runtime, None);
    assert_eq!(agent.session.provider_key.as_deref(), Some("serverless"));
    assert_eq!(
        agent.session.route_api_method.as_deref(),
        Some("openai-oauth@missing")
    );
}

#[tokio::test]
async fn hosted_resume_keeps_the_hosted_wrapper_and_named_route() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut session = hosted_openai_session();
    session.model = Some("gpt-future-2099".into());
    let agent = Agent::new_with_session(
        Arc::new(ExplicitRelayRouteProvider("openai-oauth@work")),
        Registry::empty(),
        session,
        None,
    );
    assert_eq!(agent.session.runtime.as_deref(), Some("serverless"));
    assert_eq!(agent.session.provider_key.as_deref(), Some("serverless"));
    assert_eq!(
        agent.session.route_api_method.as_deref(),
        Some("openai-oauth@work")
    );
    agent.ensure_session_lease().unwrap();
}

/// Provider stub that reports no active route method, standing in for a
/// native runtime after the user leaves Cursor ACP.
struct NativeAfterAcpProvider {
    model: Arc<std::sync::Mutex<String>>,
    name: &'static str,
}

#[async_trait]
impl Provider for NativeAfterAcpProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("NativeAfterAcpProvider does not complete requests")
    }

    fn name(&self) -> &str {
        self.name
    }

    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }

    fn set_model(&self, request: &str) -> Result<()> {
        let model = request
            .split_once(':')
            .map(|(_, model)| model)
            .unwrap_or(request);
        *self.model.lock().unwrap() = model.to_string();
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            model: Arc::clone(&self.model),
            name: self.name,
        })
    }
}

/// Leaving Cursor ACP must clear the saved `cursor-acp` route. `/model
/// gemini:<id>` used to keep it beside the new model and provider key, and
/// resume gives that route priority, so the native model was sent to ACP.
#[tokio::test]
async fn leaving_cursor_acp_clears_the_saved_acp_route() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider: Arc<dyn Provider> = Arc::new(NativeAfterAcpProvider {
        model: Arc::new(std::sync::Mutex::new("gemini-3.5-pro".to_string())),
        name: "Gemini",
    });
    let mut agent = Agent::new(provider, Registry::empty());
    // A session that had selected Cursor ACP before switching away.
    agent.session.route_api_method = Some("cursor-acp".to_string());
    agent.session.provider_key = Some("cursor-acp".to_string());
    agent.persist_session_now().unwrap();

    agent.set_model("gemini:gemini-3.5-pro").unwrap();
    assert_eq!(
        agent.session.route_api_method, None,
        "leaving ACP must clear the stale external route"
    );
    agent.persist_session_now().unwrap();
    let saved = crate::session::Session::load(&agent.session.id).unwrap();
    assert_eq!(
        saved.route_api_method, None,
        "the cleared route must be what resume reads"
    );
    assert_ne!(
        saved.provider_key.as_deref(),
        Some("cursor-acp"),
        "the provider key must not keep pointing at ACP"
    );
}
