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

    fn set_model(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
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
