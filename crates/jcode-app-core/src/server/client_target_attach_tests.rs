#![allow(clippy::await_holding_lock)]
use super::*;
use crate::message::{Message, ToolDefinition};
use crate::provider::EventStream;
use async_trait::async_trait;

struct NoRequests;
#[async_trait]
impl Provider for NoRequests {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("target attachment must not invoke a provider")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

struct Home {
    _temp: tempfile::TempDir,
    old: Option<std::ffi::OsString>,
}
impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let old = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", temp.path());
        Self { _temp: temp, old }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        if let Some(old) = self.old.take() {
            crate::env::set_var("JCODE_HOME", old);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }
}

fn subscribe(target: &str) -> Request {
    Request::Subscribe {
        system_prompt: None,
        tool_allowlist: None,
        supports_pdf_panels: false,
        supports_user_response: false,
        supports_server_failover: false,
        supports_turn_identity: false,
        supports_session_identity: false,
        id: 71,
        working_dir: None,
        target_session_id: Some(target.into()),
        require_live: false,
        relay_handoff: None,
        selfdev: None,
        client_instance_id: None,
        client_has_local_history: false,
        history_base: None,
        allow_session_takeover: false,
        crash_on_disconnect: false,
        continue_on_disconnect: false,
        terminal_env: vec![],
        client_name: None,
    }
}

async fn live_agent(id: &str, root: &str) -> Arc<Mutex<Agent>> {
    let provider: Arc<dyn Provider> = Arc::new(NoRequests);
    let registry = Registry::new(provider.clone()).await;
    let mut session = crate::session::Session::create_with_id(id.into(), None, None);
    session.working_dir = Some(root.into());
    Arc::new(Mutex::new(Agent::new_with_session(
        provider, registry, session, None,
    )))
}

#[tokio::test]
async fn target_subscribe_uses_live_unsaved_root_without_changing_it() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let id = "session_live_empty_attach";
    let agent = live_agent(id, "/workspace/live-original").await;
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(id.into(), agent.clone())]),
    ));
    let members = Arc::new(RwLock::new(HashMap::new()));
    let mut request = subscribe(id);
    resolve_target_subscribe_working_dir(&mut request, &sessions, &members)
        .await
        .unwrap();
    assert_eq!(
        initial_subscribe_working_dir(&request).unwrap(),
        "/workspace/live-original"
    );
    assert_eq!(
        agent.lock().await.working_dir(),
        Some("/workspace/live-original")
    );
    assert!(!crate::session::session_exists(id));
}

#[tokio::test]
async fn target_subscribe_uses_persisted_root_when_no_live_agent_exists() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut session = crate::session::Session::create(None, Some("persisted".into()));
    session.working_dir = Some("/workspace/persisted-original".into());
    session.save().unwrap();
    let mut request = subscribe(&session.id);
    resolve_target_subscribe_working_dir(
        &mut request,
        &Arc::new(crate::server::session_manager::SessionManager::new()),
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .unwrap();
    assert_eq!(
        initial_subscribe_working_dir(&request).unwrap(),
        "/workspace/persisted-original"
    );
}

#[tokio::test]
async fn target_subscribe_live_root_wins_over_stale_persisted_root() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut session = crate::session::Session::create(None, Some("persisted".into()));
    session.working_dir = Some("/workspace/stale".into());
    session.save().unwrap();
    let agent = live_agent(&session.id, "/workspace/live").await;
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session.id.clone(), agent)]),
    ));
    let mut request = subscribe(&session.id);
    resolve_target_subscribe_working_dir(
        &mut request,
        &sessions,
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .unwrap();
    assert_eq!(
        initial_subscribe_working_dir(&request).unwrap(),
        "/workspace/live"
    );
}

#[tokio::test]
async fn target_subscribe_busy_live_agent_uses_member_root_without_waiting() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let id = "session_busy_empty_attach";
    let agent = live_agent(id, "/workspace/busy-original").await;
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(id.into(), agent.clone())]),
    ));
    let (event_tx, _) = mpsc::unbounded_channel();
    let now = std::time::Instant::now();
    let members = Arc::new(RwLock::new(HashMap::from([(
        id.into(),
        SwarmMember {
            session_id: id.into(),
            event_tx,
            event_txs: HashMap::new(),
            working_dir: Some("/workspace/busy-original".into()),
            swarm_id: None,
            swarm_enabled: false,
            status: "running".into(),
            detail: None,
            task_label: None,
            friendly_name: None,
            report_back_to_session_id: None,
            latest_completion_report: None,
            role: "agent".into(),
            joined_at: now,
            last_status_change: now,
            is_headless: false,
            output_tail: None,
            todo_progress: None,
            todo_items: vec![],
            runtime: Default::default(),
        },
    )])));
    let _busy = agent.lock().await;
    let mut request = subscribe(id);
    tokio::time::timeout(
        Duration::from_millis(100),
        resolve_target_subscribe_working_dir(&mut request, &sessions, &members),
    )
    .await
    .expect("must not wait on busy Agent")
    .unwrap();
    assert_eq!(
        initial_subscribe_working_dir(&request).unwrap(),
        "/workspace/busy-original"
    );
}

#[tokio::test]
async fn target_subscribe_unknown_target_never_uses_process_working_dir() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut request = subscribe("session_missing");
    let error = resolve_target_subscribe_working_dir(
        &mut request,
        &Arc::new(crate::server::session_manager::SessionManager::new()),
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .unwrap_err();
    assert!(error.contains("Unknown session"));
    assert!(error.contains("session_missing"));
    let load_error = crate::session::Session::load_startup_stub("session_missing").unwrap_err();
    assert!(
        error.contains(&load_error.to_string()),
        "load cause must survive: {error}"
    );
    assert!(initial_subscribe_working_dir(&request).is_err());
}

#[tokio::test]
async fn target_subscribe_reports_corrupt_persisted_state_without_using_process_cwd() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let session = crate::session::Session::create(None, None);
    let path = crate::session::session_path(&session.id).unwrap();
    // Empty sessions are lazily persisted. Seed an actual broken snapshot.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"{broken session json").unwrap();
    let cause = crate::session::Session::load_startup_stub(&session.id).unwrap_err();
    let mut request = subscribe(&session.id);
    let error = resolve_target_subscribe_working_dir(
        &mut request,
        &Arc::new(crate::server::session_manager::SessionManager::new()),
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .unwrap_err();
    assert!(error.contains(&session.id), "{error}");
    assert!(error.contains(&cause.to_string()), "{error}");
    assert!(initial_subscribe_working_dir(&request).is_err());
}

#[tokio::test]
async fn target_subscribe_preserves_explicit_directory_and_its_validation() {
    let mut request = subscribe("session_explicit");
    if let Request::Subscribe { working_dir, .. } = &mut request {
        *working_dir = Some("/workspace/explicit".into());
    }
    resolve_target_subscribe_working_dir(
        &mut request,
        &Arc::new(crate::server::session_manager::SessionManager::new()),
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .unwrap();
    assert_eq!(
        initial_subscribe_working_dir(&request).unwrap(),
        "/workspace/explicit"
    );
    if let Request::Subscribe { working_dir, .. } = &mut request {
        *working_dir = Some("relative".into());
    }
    resolve_target_subscribe_working_dir(
        &mut request,
        &Arc::new(crate::server::session_manager::SessionManager::new()),
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .unwrap();
    assert!(initial_subscribe_working_dir(&request).is_err());
}

#[tokio::test]
async fn target_subscribe_reattaches_unpersisted_empty_session_after_server_reload() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();

    let mut agent = Agent::new(Arc::new(NoRequests), Registry::empty());
    let session_id = agent.session_id().to_string();
    agent.set_working_dir("/workspace/jcode-desktop");
    assert!(!crate::session::session_exists(&session_id));
    assert!(!has_saved_target(&session_id));

    let pre_reload_sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    pre_reload_sessions
        .write_for_test()
        .await
        .insert(session_id.clone(), Arc::new(Mutex::new(agent)));

    let saved = super::super::reload::persist_unpersisted_live_sessions(
        "reload-empty-session-test",
        &pre_reload_sessions,
    )
    .await;
    assert_eq!(saved, 1);
    assert!(
        !crate::session::session_exists(&session_id),
        "reload handoff must not pollute sessions/ with empty files"
    );
    assert!(crate::session::has_reload_handoff(&session_id));
    assert!(
        has_saved_target(&session_id),
        "Subscribe must restore this target"
    );

    // Simulate the fresh daemon process after exec: sessions map is empty.
    let post_reload_sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let mut request = subscribe(&session_id);
    resolve_target_subscribe_working_dir(
        &mut request,
        &post_reload_sessions,
        &Arc::new(RwLock::new(HashMap::new())),
    )
    .await
    .expect("reattaching empty session after reload must succeed");
    assert_eq!(
        initial_subscribe_working_dir(&request).unwrap(),
        "/workspace/jcode-desktop"
    );

    let mut restored = Agent::new(Arc::new(NoRequests), Registry::empty());
    let previous_status = restored
        .restore_session_deferring_save(&session_id, Some("/workspace/jcode-desktop"))
        .expect("restore from reload handoff");
    assert_eq!(restored.session_id(), session_id);
    assert_eq!(restored.working_dir(), Some("/workspace/jcode-desktop"));
    assert!(
        !super::super::client_session::restored_session_was_interrupted(
            &session_id,
            &previous_status,
            &restored,
        ),
        "empty session with only hidden session context must not be marked interrupted"
    );
    restored.persist_restored_session();
    assert!(
        !crate::session::session_exists(&session_id),
        "reattaching empty session must stay memory-only until a real message is added"
    );
}
