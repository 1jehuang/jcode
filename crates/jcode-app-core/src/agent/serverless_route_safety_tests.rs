use super::*;

struct GatewayOnlyProvider;

#[async_trait::async_trait]
impl Provider for GatewayOnlyProvider {
    fn name(&self) -> &str {
        "serverless"
    }
    fn model(&self) -> String {
        "gateway-managed-model".to_string()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        panic!("unsupported saved route must not send inference")
    }
}

fn old_local_session() -> Session {
    let mut session = Session::create(None, None);
    session.runtime = Some("local".to_string());
    session.model = Some("openai:gpt-local-model".to_string());
    session.provider_key = Some("openai-oauth@work".to_string());
    session.route_api_method = Some("openai-oauth@work".to_string());
    session.provider_session_id = Some("old-local-provider-token".to_string());
    session
}

fn assert_pins_unchanged(agent: &Agent) {
    assert_eq!(agent.session.runtime.as_deref(), Some("local"));
    assert_eq!(
        agent.session.provider_key.as_deref(),
        Some("openai-oauth@work")
    );
    assert_eq!(
        agent.session.route_api_method.as_deref(),
        Some("openai-oauth@work")
    );
    assert_eq!(
        agent.session.model.as_deref(),
        Some("openai:gpt-local-model")
    );
    assert_eq!(
        agent.session.provider_session_id.as_deref(),
        Some("old-local-provider-token")
    );
}

#[tokio::test]
async fn serverless_attach_and_headless_resume_preserve_pins_and_block_inference() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    crate::env::set_var("JCODE_RUNTIME_PROVIDER", "openai-api-key");
    let fresh = Agent::new(Arc::new(GatewayOnlyProvider), Registry::empty());
    assert_eq!(fresh.session.provider_key.as_deref(), Some("serverless"));
    assert!(fresh.ensure_session_lease().is_ok());
    let local = old_local_session();
    let mut agent = Agent::new_with_session(
        Arc::new(GatewayOnlyProvider),
        Registry::empty(),
        local,
        None,
    );
    assert_pins_unchanged(&agent);
    let error = agent.run_turn(false).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("model and account pins were kept unchanged")
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(agent.run_turn_streaming_mpsc(tx).await.is_err());
    assert_pins_unchanged(&agent);
    let mut headless = old_local_session();
    headless.save_prepared().unwrap();
    agent.restore_session(&headless.id).unwrap();
    assert_pins_unchanged(&agent);
    assert!(agent.ensure_session_lease().is_err());
    let saved = Session::load(&headless.id).unwrap();
    assert_eq!(saved.model, headless.model);
    assert_eq!(saved.provider_key, headless.provider_key);
    assert_eq!(saved.route_api_method, headless.route_api_method);
}
