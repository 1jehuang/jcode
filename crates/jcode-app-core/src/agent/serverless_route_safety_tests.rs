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

#[tokio::test]
async fn unanswered_onboarding_cannot_spawn_a_memory_turn_on_close() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut relay = Agent::new(Arc::new(GatewayOnlyProvider), Registry::empty());
    let text = |text: String| {
        vec![ContentBlock::Text {
            text,
            cache_control: None,
        }]
    };
    relay.add_message(
        Role::User,
        text(format!(
            "<system-reminder>\n# Session Context\n{}\n</system-reminder>",
            "machine".repeat(50)
        )),
    );
    for _ in 0..3 {
        relay.add_message(Role::User, text("first prompt".repeat(24)));
    }
    assert!(relay.build_transcript_for_extraction().is_empty());
    relay.add_message(Role::Assistant, text("First real reply".into()));
    let transcript = relay.build_transcript_for_extraction();
    assert!(transcript.contains("First real reply") && transcript.contains("first prompt"));
    assert!(!transcript.contains("Session Context"));
}

#[tokio::test]
async fn serverless_late_exit_preserves_a_newer_snapshot_or_journal() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for checkpoint in [false, true] {
        let mut relay = Agent::new(Arc::new(GatewayOnlyProvider), Registry::empty());
        let text = |s: &str| {
            vec![ContentBlock::Text {
                text: s.into(),
                cache_control: None,
            }]
        };
        relay.add_message(Role::User, text("first request"));
        relay.persist_session_now().unwrap();
        assert!(!relay.session.relay_storage_changed());
        let id = relay.session_id().to_owned();
        let mut successor = Session::load(&id).unwrap();
        if checkpoint {
            successor.runtime = None;
            successor.provider_key = Some("openai-oauth".into());
            successor.route_api_method = Some("openai-oauth@work".into());
        }
        successor.add_message(Role::User, text("second request"));
        successor.save().unwrap();
        assert_eq!(
            crate::session::session_journal_path(&id).unwrap().exists(),
            !checkpoint
        );
        assert!(relay.session.relay_storage_changed());
        if checkpoint {
            relay.mark_closed();
        } else {
            relay.mark_crashed(None);
        }
        let saved = Session::load(&id).unwrap();
        assert_eq!(saved.status, SessionStatus::Active);
        assert_eq!(saved.updated_at, successor.updated_at);
        assert_eq!(saved.provider_key, successor.provider_key);
        assert_eq!(saved.route_api_method, successor.route_api_method);
        assert_eq!(saved.runtime, successor.runtime);
        assert_eq!(
            crate::session::last_user_prompt(&saved.messages),
            Some("second request")
        );
    }
}

#[tokio::test]
async fn serverless_close_respects_a_new_daemon_even_before_its_first_save() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut relay = Agent::new(Arc::new(GatewayOnlyProvider), Registry::empty());
    relay.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "finish".into(),
            cache_control: None,
        }],
    );
    relay.persist_session_now().unwrap();
    let id = relay.session_id().to_owned();
    let successor = std::process::id() + 1;
    crate::storage::register_active_pid(&id, successor);
    relay.mark_closed();
    assert_eq!(Session::load(&id).unwrap().status, SessionStatus::Active);
    assert!(crate::server::another_daemon_owns_session(&id));
    crate::storage::register_active_pid(&id, std::process::id());
    relay.mark_closed();
    assert_eq!(Session::load(&id).unwrap().status, SessionStatus::Closed);
    assert!(!crate::storage::active_session_ids().contains(&id));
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
