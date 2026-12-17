use super::*;
use crate::provider::{EventStream, Provider};

struct GatewayApi;

#[async_trait::async_trait]
impl Provider for GatewayApi {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        unreachable!("consent tests never send inference requests")
    }

    fn name(&self) -> &str {
        "serverless"
    }

    fn model(&self) -> String {
        "gpt-future".into()
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::ApiKey)
    }

    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        assert_ne!(model, "auto-account", "consent is not a model selection");
        Ok(())
    }

    fn on_auth_changed(&self) {
        panic!("denied consent must not trigger a credential upload");
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

#[test]
fn serverless_denied_auto_account_never_refreshes_auth_or_changes_model() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut agent = Agent::new(Arc::new(GatewayApi), crate::tool::Registry::empty());
    let (tx, mut rx) = mpsc::unbounded_channel();
    apply_set_model(23, "auto-account".into(), false, &mut agent, &tx);
    assert!(matches!(rx.try_recv().unwrap(), ServerEvent::ModelChanged {
        id: 23, error: Some(_), model, ..
    } if model == "gpt-future"));
    assert!(!agent.session_for_split().allow_account_failover);
}

#[test]
fn gateway_api_source_requires_exact_route_and_explicit_pool_membership() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut session = crate::session::Session::create(None, None);
    session.model = Some("gpt-future".into());
    session.route_api_method = Some("openai-api".into());
    let agent = Agent::new_with_session(
        Arc::new(GatewayApi),
        crate::tool::Registry::empty(),
        session.clone(),
        None,
    );
    assert!(!automatic_failover_source_is_pool_member(&agent));
    let mut pool = crate::auth::account_pool::AccountPool::default();
    pool.members.push("openai-api".into());
    pool.save().unwrap();
    assert!(automatic_failover_source_is_pool_member(&agent));
    // A pool member can still be explicitly pinned in this session.
    assert!(!super::super::turn_failover::relay_target_allowed(
        &agent,
        "openai-oauth@b:gpt-future"
    ));
    assert!(super::super::turn_failover::relay_target_allowed(
        &agent,
        "claude-oauth@c:claude-opus-5-5"
    ));
    pool.excluded.push("openai-api".into());
    pool.save().unwrap();
    assert!(!automatic_failover_source_is_pool_member(&agent));
    session.route_api_method = None;
    let unqualified = Agent::new_with_session(
        Arc::new(GatewayApi),
        crate::tool::Registry::empty(),
        session,
        None,
    );
    assert!(!automatic_failover_source_is_pool_member(&unqualified));
}
