use super::super::ChannelSubscriptions;
use super::*;
use crate::session::Session;
use std::sync::atomic::AtomicU64;

struct TestEnvironment {
    home: Option<std::ffi::OsString>,
    swarm: Option<std::ffi::OsString>,
    _directory: tempfile::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl TestEnvironment {
    fn new() -> Self {
        let lock = crate::storage::lock_test_env();
        let directory = tempfile::tempdir().expect("temporary home");
        let home = std::env::var_os("JCODE_HOME");
        let swarm = std::env::var_os("JCODE_SWARM_ID");
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::remove_var("JCODE_SWARM_ID");
        Self {
            home,
            swarm,
            _directory: directory,
            _lock: lock,
        }
    }
}

impl Drop for TestEnvironment {
    fn drop(&mut self) {
        for (key, previous) in [("JCODE_HOME", &self.home), ("JCODE_SWARM_ID", &self.swarm)] {
            match previous {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

struct Registration {
    session: Session,
    agent: Arc<Mutex<Agent>>,
    members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    channels: ChannelSubscriptions,
    channels_by_session: ChannelSubscriptions,
    history: Arc<RwLock<VecDeque<SwarmEvent>>>,
    counter: Arc<AtomicU64>,
    events: broadcast::Sender<SwarmEvent>,
    child_tx: mpsc::UnboundedSender<ServerEvent>,
    parent_rx: mpsc::UnboundedReceiver<ServerEvent>,
}

impl Registration {
    async fn new() -> Self {
        let provider: Arc<dyn Provider> = Arc::new(MockProvider);
        let registry = Registry::new(provider.clone()).await;
        let mut session = Session::create(Some("parent".to_string()), None);
        session.saved = true;
        session.save().expect("save generic fork");
        // The live agent deliberately retains generic, pre-role metadata.
        let agent = Arc::new(Mutex::new(Agent::new_with_session(
            provider,
            registry,
            session.clone(),
            None,
        )));
        let (parent_tx, parent_rx) = mpsc::unbounded_channel();
        let mut parent = test_swarm_member("parent", "ready");
        parent.event_tx = parent_tx;
        parent.report_back_to_session_id = None;
        let (child_tx, _) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(32);
        Self {
            session,
            agent,
            members: Arc::new(RwLock::new(HashMap::from([("parent".to_string(), parent)]))),
            swarms: Arc::new(RwLock::new(HashMap::from([(
                "swarm-test".to_string(),
                HashSet::from(["parent".to_string()]),
            )]))),
            channels: Arc::new(RwLock::new(HashMap::new())),
            channels_by_session: Arc::new(RwLock::new(HashMap::new())),
            history: Arc::new(RwLock::new(VecDeque::new())),
            counter: Arc::new(AtomicU64::new(0)),
            events,
            child_tx,
            parent_rx,
        }
    }

    fn prepare(&mut self, title: Option<&str>, parent: Option<&str>) {
        self.session.title = title.map(str::to_string);
        self.session.parent_id = parent.map(str::to_string);
        self.session.save().expect("save prepared role");
    }

    async fn existing(&self, swarm: &str, report_back: Option<&str>) {
        let mut child = test_swarm_member(&self.session.id, "ready");
        child.swarm_id = Some(swarm.to_string());
        child.report_back_to_session_id = report_back.map(str::to_string);
        self.members
            .write()
            .await
            .insert(self.session.id.clone(), child);
        self.swarms
            .write()
            .await
            .entry(swarm.to_string())
            .or_default()
            .insert(self.session.id.clone());
    }

    async fn register(&self, enabled: bool) -> bool {
        super::super::ensure_client_swarm_member(
            &self.session.id,
            "role-client",
            &None,
            &self.child_tx,
            &self.agent,
            enabled,
            &self.members,
            &self.swarms,
            &self.history,
            &self.counter,
            &self.events,
        )
        .await
    }

    async fn subscribe(&self) {
        self.subscribe_with_cwd(true).await;
    }

    async fn subscribe_with_cwd(&self, with_cwd: bool) {
        let registry = Registry::new(Arc::new(MockProvider)).await;
        let mut selfdev = false;
        handle_subscribe(
            2,
            with_cwd.then(|| std::env::var("JCODE_HOME").expect("test home")),
            None,
            false,
            &mut selfdev,
            &self.session.id,
            "role-client",
            &None,
            &self.agent,
            &registry,
            true,
            &self.members,
            &self.swarms,
            &self.channels,
            &self.channels_by_session,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &self.child_tx,
            &Arc::new(crate::mcp::SharedMcpPool::from_default_config()),
            &self.history,
            &self.counter,
            &self.events,
        )
        .await;
    }
}

#[tokio::test]
async fn feedback_role_migration_clears_old_channels_and_coordinator_role() {
    let _environment = TestEnvironment::new();
    for with_cwd in [false, true] {
        let mut case = Registration::new().await;
        let old_swarm = format!("session:{}", case.session.id);
        case.existing(&old_swarm, None).await;
        case.members
            .write()
            .await
            .get_mut(&case.session.id)
            .unwrap()
            .role = "coordinator".to_string();
        crate::server::swarm_channels::subscribe_session_to_channel(
            &case.session.id,
            &old_swarm,
            "old-channel",
            &case.channels,
            &case.channels_by_session,
        )
        .await;
        crate::server::swarm_channels::subscribe_session_to_channel(
            "parent",
            "swarm-test",
            "parent-channel",
            &case.channels,
            &case.channels_by_session,
        )
        .await;
        case.prepare(Some("judge"), Some("parent"));
        case.subscribe_with_cwd(with_cwd).await;
        assert!(!case.channels.read().await.contains_key(&old_swarm));
        assert!(
            !case
                .channels_by_session
                .read()
                .await
                .contains_key(&case.session.id)
        );
        assert!(case.channels_by_session.read().await.contains_key("parent"));
        assert_eq!(case.members.read().await[&case.session.id].role, "agent");

        crate::server::swarm_channels::subscribe_session_to_channel(
            &case.session.id,
            "swarm-test",
            "feedback",
            &case.channels,
            &case.channels_by_session,
        )
        .await;
        case.subscribe_with_cwd(with_cwd).await;
        assert!(case.channels.read().await["swarm-test"]["feedback"].contains(&case.session.id));
    }
}

#[tokio::test]
async fn feedback_roles_use_prepared_metadata_and_deliver_to_parent() {
    let _environment = TestEnvironment::new();
    for title in ["review", "autoreview", "judge", "autojudge"] {
        for existing_singleton in [false, true] {
            let mut case = Registration::new().await;
            let default_swarm = format!("session:{}", case.session.id);
            if existing_singleton {
                case.existing(&default_swarm, None).await;
            }
            case.prepare(Some(title), Some("parent"));
            case.subscribe().await;
            {
                let members = case.members.read().await;
                let child = &members[&case.session.id];
                assert_eq!(child.swarm_id.as_deref(), Some("swarm-test"), "{title}");
                assert_eq!(child.report_back_to_session_id.as_deref(), Some("parent"));
            }
            {
                let swarms = case.swarms.read().await;
                assert!(swarms["swarm-test"].contains(&case.session.id));
                assert!(!swarms.contains_key(&default_swarm));
            }
            assert!(!case.register(true).await, "reconnect is idempotent");
            case.subscribe().await;
            crate::server::client_comm_message::handle_comm_message(
                1,
                case.session.id.clone(),
                "Looks good".to_string(),
                Some("parent".to_string()),
                None,
                Some(crate::protocol::CommDeliveryMode::Notify),
                None,
                None,
                &case.child_tx,
                &Arc::new(RwLock::new(HashMap::new())),
                &Arc::new(RwLock::new(HashMap::new())),
                &case.members,
                &case.swarms,
                &Arc::new(RwLock::new(HashMap::new())),
                &case.history,
                &case.counter,
                &case.events,
                &Arc::new(RwLock::new(HashMap::new())),
            )
            .await;
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    let delivered = case.parent_rx.recv().await.expect("parent event");
                    if matches!(delivered, ServerEvent::Notification { from_session, message, .. }
                        if from_session == case.session.id && message.contains("Looks good"))
                    {
                        break;
                    }
                }
            })
            .await
            .expect("parent DM delivery");
        }
    }
}

#[tokio::test]
async fn feedback_role_registration_does_not_wait_for_busy_agent() {
    let _environment = TestEnvironment::new();
    let mut case = Registration::new().await;
    case.prepare(Some("judge"), Some("parent"));
    let _busy = case.agent.lock().await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), case.register(true))
            .await
            .expect("registration must not wait for the agent")
    );
    assert_eq!(
        case.members.read().await[&case.session.id]
            .swarm_id
            .as_deref(),
        Some("swarm-test")
    );
}

#[tokio::test]
async fn feedback_role_registration_preserves_isolation_and_explicit_membership() {
    let _environment = TestEnvironment::new();
    for boundary in [
        "generic",
        "root",
        "missing",
        "self",
        "cycle",
        "disabled",
        "parent-disabled",
        "explicit",
        "peers",
        "report-back",
    ] {
        let mut case = Registration::new().await;
        let id = case.session.id.clone();
        let default_swarm = format!("session:{id}");
        let mut expected_swarm = Some(default_swarm.as_str());
        let mut expected_parent = None;
        case.prepare(Some("judge"), Some("parent"));
        match boundary {
            "generic" => case.prepare(None, Some("parent")),
            "root" => case.prepare(Some("judge"), None),
            "missing" => case.prepare(Some("judge"), Some("absent-parent")),
            "self" => case.prepare(Some("judge"), Some(&id)),
            "cycle" => {
                case.members
                    .write()
                    .await
                    .get_mut("parent")
                    .unwrap()
                    .report_back_to_session_id = Some(id.clone())
            }
            "disabled" => expected_swarm = None,
            "parent-disabled" => {
                case.members
                    .write()
                    .await
                    .get_mut("parent")
                    .unwrap()
                    .swarm_enabled = false
            }
            "explicit" => {
                case.existing("explicit-swarm", None).await;
                expected_swarm = Some("explicit-swarm");
            }
            "peers" => {
                case.existing(&default_swarm, None).await;
                let mut peer = test_swarm_member("peer", "ready");
                peer.swarm_id = Some(default_swarm.clone());
                case.members.write().await.insert("peer".to_string(), peer);
                case.swarms
                    .write()
                    .await
                    .get_mut(&default_swarm)
                    .unwrap()
                    .insert("peer".to_string());
            }
            "report-back" => {
                case.existing(&default_swarm, Some("explicit-parent")).await;
                expected_parent = Some("explicit-parent");
            }
            _ => unreachable!(),
        }
        case.register(boundary != "disabled").await;
        let members = case.members.read().await;
        let child = &members[&id];
        assert_eq!(child.swarm_id.as_deref(), expected_swarm, "{boundary}");
        assert_eq!(
            child.report_back_to_session_id.as_deref(),
            expected_parent,
            "{boundary}"
        );
        assert!(
            !case.swarms.read().await["swarm-test"].contains(&id),
            "{boundary}"
        );
    }
}
