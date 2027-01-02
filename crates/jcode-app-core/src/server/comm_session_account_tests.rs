use super::*;
use crate::session::Session;
use jcode_provider_core::{
    AccountPin, AccountProviderKind as Kind, CredentialMode, ResolvedCredential,
};
use std::collections::BTreeMap;
use std::sync::{Mutex as StdMutex, atomic::AtomicUsize};

struct PinnedRuntime {
    pin: StdMutex<Option<AccountPin>>,
    model: StdMutex<String>,
    seen_sessions: Arc<StdMutex<Vec<String>>>,
    calls: Arc<AtomicUsize>,
}
impl PinnedRuntime {
    fn new() -> Self {
        Self {
            pin: StdMutex::new(None),
            model: StdMutex::new("gpt-spawn-fixture".into()),
            seen_sessions: Default::default(),
            calls: Default::default(),
        }
    }
}
#[async_trait]
impl Provider for PinnedRuntime {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        if let Some(pin) = self.oauth_account_pin() {
            crate::auth::account_pins::load_openai(&pin)?;
        }
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        anyhow::bail!("offline inline sentinel")
    }
    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }
    fn credential_mode(&self) -> CredentialMode {
        CredentialMode::OAuth
    }
    fn active_resolved_credential(&self) -> Option<ResolvedCredential> {
        Some(ResolvedCredential::Oauth)
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.pin.lock().unwrap().clone()
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.oauth_account_pin()
            .map(|pin| crate::auth::account_pins::resolve_openai(&pin).unwrap_or(pin.label))
    }
    fn set_oauth_account(&self, label: Option<&str>) -> Result<()> {
        *self.pin.lock().unwrap() = label
            .map(crate::auth::account_pins::openai_pin)
            .transpose()?;
        Ok(())
    }
    fn restore_account_pin(&self, kind: Kind, pin: &AccountPin) -> Result<()> {
        anyhow::ensure!(kind == Kind::OpenAi, "inactive runtime is not configured");
        *self.pin.lock().unwrap() = Some(pin.clone());
        Ok(())
    }
    fn set_oauth_account_pin(&self, pin: &AccountPin) -> Result<()> {
        *self.pin.lock().unwrap() = Some(crate::auth::account_pins::normalize_openai_pin(pin)?);
        Ok(())
    }
    fn set_model(&self, request: &str) -> Result<()> {
        if let Some((method, _)) = request.split_once(':')
            && let Some(label) = jcode_provider_core::oauth_account_label(method)
        {
            self.set_oauth_account(Some(label))?;
        }
        if let Some(pin) = self.oauth_account_pin() {
            crate::auth::account_pins::load_openai(&pin)?;
        }
        *self.model.lock().unwrap() = request
            .rsplit_once(':')
            .map_or(request, |(_, model)| model)
            .into();
        Ok(())
    }
    fn set_account_route(
        &self,
        route: &crate::provider::RouteSelection,
        pin: &AccountPin,
    ) -> Result<()> {
        let resolved = crate::auth::account_pins::normalize_openai_pin(pin)?;
        *self.pin.lock().unwrap() = Some(resolved);
        *self.model.lock().unwrap() = route.model.clone();
        Ok(())
    }
    fn set_session_id(&self, id: &str) {
        self.seen_sessions.lock().unwrap().push(id.into());
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            pin: StdMutex::new(self.oauth_account_pin()),
            model: StdMutex::new(self.model()),
            seen_sessions: self.seen_sessions.clone(),
            calls: self.calls.clone(),
        })
    }
}
fn save(label: &str, grant: &str) -> AccountPin {
    let label = crate::auth::codex::upsert_account_from_tokens(
        label,
        grant,
        &format!("{grant}-refresh"),
        None,
        Some(i64::MAX),
    )
    .unwrap();
    crate::auth::account_pins::openai_pin(&label).unwrap()
}
fn pins(pin: &AccountPin) -> BTreeMap<String, AccountPin> {
    BTreeMap::from([
        ("openai".into(), pin.clone()),
        (
            "claude".into(),
            AccountPin::new("inactive-history", Some("id:inactive-history".into())),
        ),
    ])
}
fn parent_session(pin: &AccountPin) -> Session {
    let mut session = Session::create(None, None);
    session.model = Some("gpt-spawn-fixture".into());
    session.provider_key = Some(format!("openai-oauth@{}", pin.label));
    session.route_api_method = session.provider_key.clone();
    session.account_pins = pins(pin);
    session.save_prepared().unwrap();
    session
}

#[test]
fn visible_spawn_persists_identity_before_launch_and_resume_rejects_reuse() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let original = save("visible-original", "visible-original-grant");
    let expected = pins(&original);
    crate::auth::codex::rename_account(&original.label, "visible-renamed").unwrap();
    let route = format!("openai-oauth@{}", original.label);
    let (id, launched) = prepare_visible_spawn_session(
        None,
        &crate::server::comm_session::SwarmSpawnSelection {
            model: Some("gpt-spawn-fixture".into()),
            provider_key: Some(route.clone()),
            route_api_method: Some(route.clone()),
            ..Default::default()
        },
        None,
        &expected,
        false,
        None,
        |id, _, _, _| {
            let child = Session::load_startup_stub(id).unwrap();
            assert_eq!(child.account_pins["openai"].record_id, original.record_id);
            assert_eq!(child.account_pins["claude"], expected["claude"]);
            assert_eq!(
                child.route_api_method.as_deref(),
                Some("openai-oauth@visible-renamed")
            );
            Ok(true)
        },
    )
    .unwrap();
    assert!(launched);
    let provider: Arc<dyn Provider> = Arc::new(PinnedRuntime::new());
    let mut agent = Agent::new_with_session(
        provider,
        Registry::empty(),
        Session::create(None, None),
        None,
    );
    agent.restore_session(&id).unwrap();
    agent.ensure_session_lease().unwrap();
    assert_eq!(
        agent.session_for_split().account_pins["openai"].record_id,
        original.record_id
    );
    crate::auth::codex::remove_account("visible-renamed").unwrap();
    let replacement = save("visible-renamed", "visible-other-grant");
    assert_ne!(replacement.record_id, original.record_id);
    agent.restore_session(&id).unwrap();
    assert!(agent.ensure_session_lease().is_err());
}

async fn spawn(
    sessions: &crate::server::SessionAgents,
    parent: &str,
    provider: &Arc<dyn Provider>,
    requested: Option<String>,
) -> Result<String> {
    let state = crate::server::SwarmState::new(
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let mcp = Arc::new(crate::mcp::SharedMcpPool::new(
        crate::mcp::McpConfig::default(),
    ));
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        super::super::spawn_swarm_agent(
            parent,
            "pin-fixture-swarm",
            None,
            None,
            None,
            Some(crate::config::SwarmSpawnMode::Headless),
            requested,
            None,
            None,
            sessions,
            &Arc::new(RwLock::new(String::new())),
            provider,
            &state.members,
            &state.swarms_by_id,
            &state.coordinators,
            &state.plans,
            &Arc::new(RwLock::new(VecDeque::new())),
            &Arc::new(AtomicU64::new(0)),
            &broadcast::channel(16).0,
            &mcp,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(HashMap::new())),
        ),
    )
    .await
    .expect("spawn must not await the held parent lock")
}

#[tokio::test]
async fn headless_spawn_keeps_busy_parent_identity_through_rename_and_rejects_same_model_reuse() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let original = save("worker-original", "worker-original-grant");
    let unrelated = save("worker-default", "worker-default-grant");
    crate::auth::codex::set_active_account(&unrelated.label).unwrap();
    let expected_override = crate::auth::codex::get_active_account_override();
    let session = parent_session(&original);
    let parent_id = session.id.clone();
    let parent = Arc::new(Mutex::new(Agent::new_with_session(
        Arc::new(PinnedRuntime::new()),
        Registry::empty(),
        session,
        None,
    )));
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(parent_id.clone(), parent.clone())]),
    ));
    let held = parent.lock().await;
    crate::auth::codex::rename_account(&original.label, "worker-renamed").unwrap();
    let template = Arc::new(PinnedRuntime::new());
    template.set_oauth_account(Some(&unrelated.label)).unwrap();
    let provider: Arc<dyn Provider> = template.clone();
    let child_id = spawn(&sessions, &parent_id, &provider, None).await.unwrap();
    let child = sessions.read().await.get(&child_id).cloned().unwrap();
    let child = child.lock().await;
    assert_eq!(
        child.session_for_split().account_pins["openai"].record_id,
        original.record_id
    );
    assert_eq!(
        child.session_for_split().account_pins["claude"],
        pins(&original)["claude"]
    );
    assert_eq!(
        child.session_route_api_method().as_deref(),
        Some("openai-oauth@worker-renamed")
    );
    child.ensure_session_lease().unwrap();
    drop(child);
    let saved = Session::load_startup_stub(&child_id).unwrap();
    assert_eq!(saved.account_pins["openai"].record_id, original.record_id);
    crate::auth::codex::remove_account("worker-renamed").unwrap();
    let replacement = save(&original.label, "worker-reused-grant");
    assert_ne!(replacement.record_id, original.record_id);
    assert!(
        spawn(&sessions, &parent_id, &provider, None).await.is_err(),
        "matching model name cannot authorize another saved identity"
    );
    let selected = format!("openai-oauth@{}:gpt-spawn-fixture", unrelated.label);
    assert!(
        spawn(&sessions, &parent_id, &provider, Some(selected.clone()))
            .await
            .is_err(),
        "account inheritance must not enable agent-selected models"
    );
    let mut config = crate::config::Config::load();
    config.agents.swarm_model = Some(selected);
    config.save().unwrap();
    let explicit = spawn(&sessions, &parent_id, &provider, None).await.unwrap();
    let child = sessions.read().await.get(&explicit).cloned().unwrap();
    let child = child.lock().await;
    assert_eq!(
        child.session_for_split().account_pins["openai"].record_id,
        unrelated.record_id
    );
    assert_eq!(
        child.session_for_split().account_pins["claude"],
        pins(&original)["claude"]
    );
    drop(child);
    config.agents.swarm_model = None;
    config.save().unwrap();
    let mut follower = Session::create(None, None);
    follower.model = Some("gpt-spawn-fixture".into());
    follower.route_api_method = Some("openai-oauth".into());
    follower.provider_key = Some("openai-oauth".into());
    follower.save_prepared().unwrap();
    let follower_id = follower.id.clone();
    sessions
        .register_new(
            follower_id.clone(),
            Arc::new(Mutex::new(Agent::new_with_session(
                Arc::new(PinnedRuntime::new()),
                Registry::empty(),
                follower,
                None,
            ))),
        )
        .await
        .unwrap();
    let follower_child = spawn(&sessions, &follower_id, &provider, None)
        .await
        .unwrap();
    let follower_child = sessions.read().await.get(&follower_child).cloned().unwrap();
    let follower_child = follower_child.lock().await;
    assert!(
        follower_child.session_for_split().account_pins.is_empty(),
        "default follower must not acquire the server template's pin"
    );
    assert!(
        follower_child
            .provider_handle()
            .oauth_account_pin()
            .is_none()
    );
    assert_eq!(
        follower_child.session_route_api_method().as_deref(),
        Some("openai-oauth")
    );
    assert_eq!(template.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        crate::auth::codex::get_active_account_override(),
        expected_override
    );
    assert_eq!(
        crate::auth::codex::default_account_label().unwrap(),
        Some(unrelated.label)
    );
    drop(held);
}

#[tokio::test]
async fn inline_worker_persists_inactive_pins_and_reuse_fails_before_provider_call() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let original = save("inline-original", "inline-original-grant");
    let session = parent_session(&original);
    let expected = session.account_pins.clone();
    let runtime = Arc::new(PinnedRuntime::new());
    runtime.set_oauth_account(Some(&original.label)).unwrap();
    let parent = Arc::new(Mutex::new(Agent::new_with_session(
        runtime.clone(),
        Registry::empty(),
        session,
        None,
    )));
    crate::auth::codex::rename_account(&original.label, "inline-renamed").unwrap();
    let error = crate::server::swarm::run_swarm_task(
        parent.clone(),
        "private fixture",
        "test",
        "fixture prompt",
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("offline inline sentinel"));
    assert_eq!(runtime.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let child_id = runtime
        .seen_sessions
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    let child = Session::load_startup_stub(&child_id).unwrap();
    assert_eq!(child.account_pins["openai"].record_id, original.record_id);
    assert_eq!(child.account_pins["claude"], expected["claude"]);
    crate::auth::codex::remove_account("inline-renamed").unwrap();
    let replacement = save(&original.label, "inline-reused-grant");
    assert_ne!(replacement.record_id, original.record_id);
    assert!(
        crate::server::swarm::run_swarm_task(parent, "private fixture", "test", "fixture prompt")
            .await
            .is_err()
    );
    assert_eq!(
        runtime.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a reused label must fail before inference"
    );
}
