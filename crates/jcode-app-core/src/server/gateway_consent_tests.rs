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
    apply_set_model(23, "auto-account".into(), Ok(None), &mut agent, &tx);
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

#[tokio::test]
async fn gateway_unnamed_oauth_rotates_without_pinning_the_sibling() -> anyhow::Result<()> {
    use super::super::turn_failover::{pick_failover_target, relay_target_allowed};
    use crate::serverless_client::{
        SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV,
        SERVERLESS_VAULT_KEYS_ENV, ServerlessGatewayProvider,
    };
    use jcode_env::EnvVarGuard;

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let label = crate::auth::codex::upsert_account_from_tokens(
        "openai-backup",
        "fixture-oauth",
        "fixture-refresh",
        None,
        Some(9_999_999_999_999),
    )?;
    let key = format!("openai:{label}");
    let method = format!("openai-oauth@{label}");
    let model = "gpt-6.3-astra";
    crate::provider::populate_account_models_for_scope(&label, vec![model.into()]);
    let _env = [
        EnvVarGuard::set(SERVERLESS_URL_ENV, "http://127.0.0.1:1"),
        EnvVarGuard::set(SERVERLESS_TENANT_ENV, "test-relay"),
        EnvVarGuard::set(SERVERLESS_GRANT_ENV, "test-grant"),
        EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "openai"),
        EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, format!("openai,{key}")),
        EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "true"),
    ];
    let mut pool = crate::auth::account_pool::AccountPool::default();
    pool.members.push(key.clone());
    pool.save()?;
    let relay = Arc::new(ServerlessGatewayProvider::from_env()?);
    let mut agent = Agent::new(relay.clone(), crate::tool::Registry::empty());
    agent.set_model(&format!("openai-oauth:{model}"))?;
    // The daemon has already persisted the user message by the time a
    // quota failure returns. Empty, unprepared sessions skip normal saves.
    agent.add_message(
        crate::message::Role::User,
        crate::message::Message::user("hello").content,
    );
    agent.persist_session_now()?;
    let before = crate::session::Session::load(agent.session_id())?;
    assert!(!relay.automatic_account_failover());
    assert!(automatic_failover_source_is_pool_member(&agent));
    assert!(!relay_target_allowed(&agent, "openai-api:gpt-6.3-astra"));
    let error = "turn failed (429 Too Many Requests): turn execution or persistence failed: selected serverless account has exhausted its usage quota";
    let target = pick_failover_target(&agent, error, &mut Default::default())
        .expect("healthy OAuth sibling");
    assert_eq!(target.spec, format!("{method}:{model}"));
    let selection = target.selection.unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    {
        let _off = EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "false");
        routes::apply_set_route(1, selection.clone(), true, None, Ok(None), &mut agent, &tx);
        assert!(matches!(
            rx.try_recv()?,
            ServerEvent::ModelChanged {
                id: 1,
                error: Some(_),
                ..
            }
        ));
        assert_eq!(relay.oauth_account_label(), None);
    }
    routes::apply_set_route(2, selection.clone(), true, None, Ok(None), &mut agent, &tx);
    assert!(matches!(rx.try_recv()?, ServerEvent::ModelChanged {
        id: 2, error: None, provider_name: Some(provider), provider_oauth_account_label: Some(account),
        resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth), model: selected, ..
    } if provider == "serverless" && account == label && selected == model));
    assert!(relay.automatic_account_failover());
    assert!(!relay_target_allowed(&agent, &target.spec));
    let saved = crate::session::Session::load(agent.session_id())?;
    assert!(saved.allow_account_failover);
    assert_eq!(saved.route_api_method.as_deref(), Some(method.as_str()));
    assert!(
        saved
            .messages
            .iter()
            .map(|m| &m.id)
            .eq(before.messages.iter().map(|m| &m.id))
    );
    // Choosing the same route manually is still a pin, even when pooled.
    routes::apply_set_route(3, selection, false, None, Ok(None), &mut agent, &tx);
    assert!(!relay.automatic_account_failover());
    assert!(!relay_target_allowed(
        &agent,
        "openai-oauth@another:gpt-6.3-astra"
    ));

    // A named vault-only source is not the unnamed default. Its exact
    // exclusion must win even when a sibling is explicitly pooled.
    agent.set_model(&format!("openai-oauth@vault-only:{model}"))?;
    assert!(automatic_failover_source_is_pool_member(&agent));
    pool.excluded.push("openai:vault-only".into());
    pool.save()?;
    assert!(!automatic_failover_source_is_pool_member(&agent));
    agent.set_model(&format!("openai-oauth:{model}"))?;
    assert!(!automatic_failover_source_is_pool_member(&agent));
    Ok(())
}
