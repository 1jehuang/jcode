//! End-to-end continuation coverage through the ordinary daemon socket protocol.
use super::*;
use serde_json::json;
use std::sync::atomic::AtomicUsize;

#[path = "client_lifecycle_tests/hosted_reopen.rs"]
mod hosted_reopen;

#[path = "client_lifecycle_tests/mobile_close.rs"]
mod mobile_close;

#[path = "client_lifecycle_tests/video_delivery.rs"]
mod video_delivery;

#[derive(Clone, Default)]
struct ContinuationProvider {
    calls: Arc<AtomicUsize>,
    productive: bool,
    failures: &'static [&'static str],
    recovery_input: Arc<std::sync::OnceLock<String>>,
    session: Arc<std::sync::OnceLock<String>>,
    continuation_started: Arc<tokio::sync::Notify>,
    release_continuation: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Provider for ContinuationProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 12 {
            crate::todo::save_todos(self.session.get().unwrap(), &[])?;
        }
        if call == 1 && self.failures.is_empty() {
            self.continuation_started.notify_one();
            self.release_continuation.notified().await;
        } else if call == 1 {
            let text = messages
                .iter()
                .flat_map(|message| message.content.iter())
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            self.recovery_input.set(text).unwrap();
        }
        if let Some(&message) = self.failures.get(call) {
            return Ok(Box::pin(stream::iter([Ok(StreamEvent::Error {
                message: message.into(),
                retry_after_secs: None,
            })])));
        }
        let mut events = Vec::new();
        if self.productive && call > 0 && call.is_multiple_of(2) {
            let id = format!("read-{call}");
            events.extend([
                Ok(StreamEvent::ToolUseStart {
                    id: id.clone(),
                    name: "read".into(),
                }),
                Ok(StreamEvent::ToolInputDelta("{}".into())),
                Ok(StreamEvent::ToolUseEnd),
                Ok(StreamEvent::ToolResult {
                    tool_use_id: id,
                    content: "ok".into(),
                    is_error: false,
                }),
            ]);
        }
        events.extend([
            Ok(StreamEvent::TextDelta(format!("model turn {}", call + 1))),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ]);
        Ok(Box::pin(stream::iter(events)))
    }

    fn name(&self) -> &str {
        "daemon-continuation-socket-test"
    }

    fn supports_compaction(&self) -> bool {
        false
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
    writer
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
}

async fn receive(reader: &mut BufReader<crate::transport::ReadHalf>) -> ServerEvent {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        serde_json::from_str(&line).unwrap()
    })
    .await
    .expect("daemon socket event timeout")
}

#[tokio::test]
async fn ordinary_socket_auto_poke_exceeds_ten_and_has_one_final_done() {
    continuation_socket_workflow(false, true).await;
}

#[tokio::test]
async fn ordinary_socket_stops_before_a_third_tool_free_poke_and_has_one_final_done() {
    continuation_socket_workflow(false, false).await;
}

#[tokio::test]
async fn second_socket_can_disable_auto_poke_during_a_continuation() {
    continuation_socket_workflow(true, false).await;
}

const POLICY_ERROR: &str = "invalid_request (cyber_policy): first request flagged";

#[tokio::test]
async fn cyber_policy_continues_once_without_todos_in_the_same_history() {
    policy_socket_workflow(&[POLICY_ERROR], false, 2).await;
}

#[tokio::test]
async fn repeated_cyber_policy_returns_only_the_second_error() {
    const REPEAT: &str = "invalid_request (cyber_policy): continuation flagged";
    policy_socket_workflow(&[POLICY_ERROR, REPEAT], false, 2).await;
}

#[tokio::test]
async fn poke_off_leaves_cyber_policy_terminal() {
    policy_socket_workflow(&[POLICY_ERROR], true, 1).await;
}

#[tokio::test]
async fn unrelated_invalid_request_does_not_trigger_a_policy_poke() {
    const INVALID: &str = "invalid_request (invalid_parameter): unknown parameter";
    policy_socket_workflow(&[INVALID], false, 1).await;
}

type TestConnection = (
    tokio::task::JoinHandle<Result<()>>,
    BufReader<crate::transport::ReadHalf>,
    crate::transport::WriteHalf,
);

fn daemon_connections(
    provider: ContinuationProvider,
    sessions: SessionAgents,
) -> impl Fn() -> TestConnection {
    daemon_connections_with_state(provider, sessions, Default::default(), Default::default())
}

fn daemon_connections_with_state(
    provider: impl Provider + Clone + 'static,
    sessions: SessionAgents,
    client_connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> impl Fn() -> TestConnection {
    let global_session_id = Arc::new(RwLock::new(String::new()));
    let client_count = Arc::new(RwLock::new(0usize));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let shared_context = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let file_touch = FileTouchService::new();
    let channel_subscriptions = Arc::new(RwLock::new(HashMap::new()));
    let channel_subscriptions_by_session = Arc::new(RwLock::new(HashMap::new()));
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
    let (debug_response_tx, _) = broadcast::channel(8);
    let event_history = Arc::new(RwLock::new(std::collections::VecDeque::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _) = broadcast::channel(8);
    let global_is_processing = Arc::new(RwLock::new(false));
    let shutdown_signals = Arc::new(RwLock::new(HashMap::new()));
    let soft_interrupt_queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());
    move || {
        let (server, client) = crate::transport::Stream::pair().unwrap();
        let task = tokio::spawn(handle_client(
            server,
            sessions.clone(),
            Arc::new(provider.clone()),
            global_is_processing.clone(),
            global_session_id.clone(),
            client_count.clone(),
            client_connections.clone(),
            swarm_members.clone(),
            swarms_by_id.clone(),
            shared_context.clone(),
            swarm_plans.clone(),
            swarm_coordinators.clone(),
            file_touch.clone(),
            channel_subscriptions.clone(),
            channel_subscriptions_by_session.clone(),
            client_debug_state.clone(),
            debug_response_tx.clone(),
            event_history.clone(),
            event_counter.clone(),
            swarm_event_tx.clone(),
            "jcode-test".into(),
            "test".into(),
            mcp_pool.clone(),
            shutdown_signals.clone(),
            soft_interrupt_queues.clone(),
            AwaitMembersRuntime::default(),
            SwarmMutationRuntime::default(),
        ));
        let (reader, writer) = client.into_split();
        (task, BufReader::new(reader), writer)
    }
}

fn connect_fresh() -> TestConnection {
    let sessions = Arc::new(crate::server::SessionManager::new());
    daemon_connections(Default::default(), sessions)()
}

async fn receive_session_id(reader: &mut BufReader<crate::transport::ReadHalf>) -> String {
    loop {
        match receive(reader).await {
            ServerEvent::SessionId { session_id } => return session_id,
            ServerEvent::Error { message, .. } => panic!("unexpected error: {message}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn require_live_subscribe_rejects_saved_and_missing_targets_without_a_fallback() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let root = home._home.path();
    let mut saved = crate::session::Session::create(None, Some("disk only".into()));
    saved.working_dir = Some(root.display().to_string());
    saved.save().unwrap();
    assert!(crate::session::session_exists(&saved.id));
    let sessions = SessionAgents::default();
    let connect = daemon_connections(Default::default(), sessions.clone());
    for (target, cwd) in [
        (Some(saved.id.as_str()), None),
        (Some(saved.id.as_str()), Some(root)),
        (Some("session_missing"), Some(root)),
        (None, Some(root)),
    ] {
        let (task, mut reader, mut writer) = connect();
        send(
            &mut writer,
            json!({"type":"subscribe", "id":1, "require_live":true,
                "target_session_id":target, "working_dir":cwd}),
        )
        .await;
        // Rejection precedes even the Ack sent by a provisional connection.
        let event = receive(&mut reader).await;
        assert!(
            matches!(event, ServerEvent::Error { id: 1, ref message, .. }
            if message.starts_with("Unknown session")),
            "{event:?}"
        );
        drop((reader, writer));
        task.await.unwrap().unwrap();
        assert!(sessions.read().await.is_empty());
    }

    // Ordinary Subscribe still restores the same transcript. A live-only
    // subscriber on the same daemon must then share exactly that agent.
    let (owner, mut reader, mut writer) = connect();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":2, "target_session_id":saved.id}),
    )
    .await;
    assert_eq!(receive_session_id(&mut reader).await, saved.id);
    let agent = sessions.read().await[&saved.id].clone();
    let (viewer, mut rx, mut tx) = connect();
    send(&mut tx, json!({"type":"ping", "id":3})).await;
    assert!(
        matches!(receive(&mut rx).await, ServerEvent::Pong { capabilities, .. }
        if capabilities.iter().any(|cap| cap == "live_attach"))
    );
    send(
        &mut tx,
        json!({"type":"subscribe", "id":4, "target_session_id":saved.id, "require_live":true}),
    )
    .await;
    assert_eq!(receive_session_id(&mut rx).await, saved.id);
    assert!(Arc::ptr_eq(&agent, &sessions.read().await[&saved.id]));
    drop((rx, tx));
    viewer.await.unwrap().unwrap();
    drop((reader, writer));
    owner.await.unwrap().unwrap();
}

#[tokio::test]
async fn require_live_subscribe_cannot_restore_after_the_target_disappears() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let mut saved = crate::session::Session::create(None, Some("live then gone".into()));
    saved.working_dir = Some(home._home.path().display().to_string());
    saved.save().unwrap();
    let id = saved.id.clone();
    let agent = Agent::new_with_session(
        Arc::new(ContinuationProvider::default()),
        Registry::empty(),
        saved,
        None,
    );
    let sessions = SessionAgents::default();
    sessions
        .register_new(id.clone(), Arc::new(Mutex::new(agent)))
        .await
        .unwrap();
    // Ack proves initial cwd resolution saw the live agent. Hold its resume
    // gate until the agent is gone, leaving a valid transcript on disk.
    let gate = sessions.reserve(&id).await;
    let (task, mut reader, mut writer) = daemon_connections(Default::default(), sessions.clone())();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "target_session_id":id,
            "require_live":true, "continue_on_disconnect":true}),
    )
    .await;
    assert!(matches!(
        receive(&mut reader).await,
        ServerEvent::Ack { id: 1 }
    ));
    assert!(sessions.remove(&id).await.is_some());
    assert!(crate::session::session_exists(&id));
    drop(gate);
    assert!(
        matches!(receive(&mut reader).await, ServerEvent::Error { id: 1, message, .. }
        if message == format!("Unknown session '{id}': not live on this server"))
    );
    drop((reader, writer));
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("an unclaimed placeholder must not enter reconnect grace")
        .unwrap()
        .unwrap();
    assert!(sessions.read().await.is_empty());
}

#[tokio::test]
async fn last_turn_failure_survives_idle_eof_and_reattach_without_replay() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = jcode_env::EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", home._runtime.path());
    let provider = ContinuationProvider {
        failures: &["invalid_request (invalid_parameter): sensitive-provider-body"],
        ..Default::default()
    };
    let sessions = SessionAgents::default();
    let clients = Arc::new(RwLock::new(HashMap::new()));
    let members = Arc::new(RwLock::new(HashMap::new()));
    let connect = daemon_connections_with_state(
        provider.clone(),
        sessions.clone(),
        clients.clone(),
        members.clone(),
    );
    let (task, mut reader, mut writer) = connect();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "working_dir":home._home.path()}),
    )
    .await;
    let sid = receive_session_id(&mut reader).await;
    send(
        &mut writer,
        json!({"type":"message", "id":2, "content":"private-original-prompt"}),
    )
    .await;
    loop {
        match receive(&mut reader).await {
            ServerEvent::Error { id: 2, message, .. } => {
                assert!(message.contains("sensitive-provider-body"));
                break;
            }
            ServerEvent::Done { id: 2 } => panic!("expected a terminal failure"),
            _ => {}
        }
    }
    history_after_terminal(&mut reader, &mut writer).await;
    assert_eq!(members.read().await[&sid].status, "failed");
    drop((reader, writer));
    task.await.unwrap().unwrap();
    assert!(sessions.read().await.is_empty());
    assert!(members.read().await.is_empty());

    let (task, mut reader, mut writer) = connect();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":4, "target_session_id":sid}),
    )
    .await;
    assert_eq!(receive_session_id(&mut reader).await, sid);
    while !matches!(receive(&mut reader).await, ServerEvent::Done { id: 4 }) {}
    let debug_session = || async {
        let output = crate::server::debug_server_state::maybe_handle_server_state_command(
            "sessions",
            &sessions,
            &clients,
            &members,
            &Default::default(),
            &crate::server::ServerIdentity {
                id: "fixture".into(),
                name: "fixture".into(),
                icon: "test".into(),
                git_hash: "test".into(),
                version: "test".into(),
            },
            Instant::now(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &FileTouchService::new(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.contains("sensitive-provider-body"));
        assert!(!output.contains("private-original-prompt"));
        let rows: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["session_id"], sid);
        rows.into_iter().next().unwrap()
    };
    let row = debug_session().await;
    assert_eq!(row["status"], "ready");
    assert_eq!(row["is_processing"], false);
    assert_eq!(row["last_turn_failure"]["category"], "stream_error");
    assert!(row["last_turn_failure"]["age_secs"].is_u64());
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "no implicit replay"
    );

    let owner = sessions.read().await[&sid].clone();
    let busy = owner.lock().await;
    let row = tokio::time::timeout(Duration::from_secs(1), debug_session())
        .await
        .unwrap();
    assert!(row.get("last_turn_failure").is_none(), "tail unavailable");
    drop(busy);
    drop(owner);
    send(
        &mut writer,
        json!({
            "type":"message", "id":5, "content":"rejected", "active_skill":"missing-test-skill"
        }),
    )
    .await;
    loop {
        match receive(&mut reader).await {
            ServerEvent::Error { id: 5, message, .. } => {
                assert!(message.contains("missing-test-skill"));
                break;
            }
            ServerEvent::Done { id: 5 } => panic!("skill should have been rejected"),
            _ => {}
        }
    }
    assert_eq!(
        debug_session().await["last_turn_failure"]["category"],
        "stream_error"
    );

    send(
        &mut writer,
        json!({"type":"message", "id":2, "content":"next prompt"}),
    )
    .await;
    while !matches!(receive(&mut reader).await, ServerEvent::Done { id: 2 }) {}
    history_after_terminal(&mut reader, &mut writer).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(debug_session().await.get("last_turn_failure").is_none());
    drop((reader, writer));
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn only_mobile_execution_persists_blank_sessions_for_cold_attach() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let root = home._home.path();
    for mode in ["0", "1"] {
        let _mode = jcode_env::EnvVarGuard::set("JCODE_MOBILE_EXECUTION", mode);
        let (task, mut reader, mut writer) = connect_fresh();
        send(
            &mut writer,
            json!({"type":"subscribe", "id":1, "working_dir":root, "continue_on_disconnect":true}),
        )
        .await;
        let id = receive_session_id(&mut reader).await;
        assert_eq!(crate::session::session_exists(&id), mode == "1");
        drop((reader, writer));
        task.await.unwrap().unwrap();
        if mode == "0" {
            assert!(!crate::session::session_exists(&id));
            continue;
        }

        // A replacement container shares only storage, not live agents or cwd.
        let (task, mut reader, mut writer) = connect_fresh();
        send(
            &mut writer,
            json!({"type":"subscribe", "id":2, "target_session_id":id, "continue_on_disconnect":true}),
        )
        .await;
        assert_eq!(receive_session_id(&mut reader).await, id);
        send(&mut writer, json!({"type":"split", "id":3})).await;
        let child = loop {
            match receive(&mut reader).await {
                ServerEvent::SplitResponse { new_session_id, .. } => break new_session_id,
                ServerEvent::Error { message, .. } => panic!("split failed: {message}"),
                _ => {}
            }
        };
        send(&mut writer, json!({"type":"clear", "id":4})).await;
        let cleared = receive_session_id(&mut reader).await;
        assert_ne!(cleared, id);
        for session_id in [&id, &child, &cleared] {
            let saved = crate::session::Session::load(session_id).unwrap();
            assert_eq!(saved.working_dir.as_deref(), root.to_str());
            assert_eq!(saved.visible_conversation_message_count(), 0);
        }
        drop((reader, writer));
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn mobile_execution_rejects_creation_before_handoff_if_snapshot_fails() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _mode = jcode_env::EnvVarGuard::set("JCODE_MOBILE_EXECUTION", "1");
    std::fs::write(home._home.path().join("sessions"), b"not a directory").unwrap();
    let (task, mut reader, mut writer) = connect_fresh();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":5, "working_dir":home._home.path(), "continue_on_disconnect":true}),
    )
    .await;
    loop {
        match receive(&mut reader).await {
            ServerEvent::Error { id: 5, message, .. } => {
                assert!(
                    message.contains("persist new execution session"),
                    "{message}"
                );
                break;
            }
            ServerEvent::SessionId { .. } | ServerEvent::Done { id: 5 } => {
                panic!("acknowledged an unsaved session")
            }
            _ => {}
        }
    }
    drop((reader, writer));
    task.await.unwrap().unwrap();
}

async fn policy_socket_workflow(
    failures: &'static [&'static str],
    disable_poke: bool,
    expected_calls: usize,
) {
    const PROMPT: &str = "Summarize the release notes";
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let provider = ContinuationProvider {
        failures,
        ..Default::default()
    };
    let sessions = Arc::new(crate::server::SessionManager::new());
    let (task, mut reader, mut writer) = daemon_connections(provider.clone(), sessions)();
    send(
        &mut writer,
        json!({"type":"subscribe","id":1,"working_dir":home._home.path()}),
    )
    .await;
    let session_id = receive_session_id(&mut reader).await;
    if disable_poke {
        disable_auto_poke(&mut reader, &mut writer).await;
    }
    send(
        &mut writer,
        json!({"type":"message","id":2,"content":PROMPT}),
    )
    .await;

    let mut reminder = None;
    let mut reply = String::new();
    let error = loop {
        match receive(&mut reader).await {
            ServerEvent::SoftInterruptInjected {
                content,
                display_role,
                ..
            } if content.starts_with("[auto]") => {
                assert_eq!(display_role.as_deref(), Some("system"));
                assert!(content.contains("cyber_policy"));
                assert!(content.contains("Keep going only with permitted work"));
                assert!(reminder.replace(content).is_none(), "duplicate reminder");
            }
            ServerEvent::TextDelta { text } => reply.push_str(&text),
            ServerEvent::Done { id: 2 } => break None,
            ServerEvent::Error { id: 2, message, .. } => break Some(message),
            ServerEvent::Error { message, .. } => panic!("unexpected error: {message}"),
            _ => {}
        }
    };
    match failures.get(expected_calls - 1) {
        Some(&expected) => assert!(
            error.as_deref().is_some_and(|e| e.contains(expected)),
            "{error:?}"
        ),
        None => {
            assert_eq!(error, None);
            assert_eq!(reply, "model turn 2");
        }
    }

    let history = history_after_terminal(&mut reader, &mut writer).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), expected_calls);
    assert_eq!(reminder.is_some(), expected_calls == 2);
    let mut expected = vec![("user", PROMPT)];
    if let Some(reminder) = reminder.as_deref() {
        let input = provider.recovery_input.get().unwrap();
        assert_eq!(input.matches(PROMPT).count(), 1);
        assert_eq!(input.matches(reminder).count(), 1);
        assert!(input.find(PROMPT) < input.find(reminder));
        expected.push(("system", reminder));
    }
    let inputs = history
        .iter()
        .filter(|m| m.role == "user" || m.content.starts_with("[auto]"))
        .map(|m| (m.role.as_str(), m.content.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(inputs, expected);
    let saved = crate::session::Session::load(&session_id).unwrap();
    let persisted = crate::session::render_messages(&saved);
    let inputs = persisted
        .iter()
        .filter(|m| m.role == "user" || m.content.starts_with("[auto]"))
        .map(|m| (m.role.as_str(), m.content.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(inputs, expected);
    drop((reader, writer));
    task.await.unwrap().unwrap();
}

async fn continuation_socket_workflow(disable_from_observer: bool, productive: bool) {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let provider = ContinuationProvider {
        productive,
        ..Default::default()
    };
    let sessions: SessionAgents = Arc::new(crate::server::SessionManager::new());
    let connect = daemon_connections(provider.clone(), sessions.clone());
    let (task, mut reader, mut writer) = connect();
    // Deliberately omit supports_runtime_continuation and all special capabilities.
    send(
        &mut writer,
        json!({"type":"subscribe","id":1,"working_dir":home._home.path()}),
    )
    .await;
    while !matches!(receive(&mut reader).await, ServerEvent::Done { id: 1 }) {}
    let session_id = sessions.read().await.keys().next().unwrap().clone();
    provider.session.set(session_id.clone()).unwrap();
    let mut observer = if disable_from_observer {
        let (task, mut reader, mut writer) = connect();
        send(&mut writer, json!({"type":"subscribe","id":10,"target_session_id":session_id,"working_dir":home._home.path()})).await;
        while !matches!(receive(&mut reader).await, ServerEvent::Done { id: 10 }) {}
        Some((task, reader, writer))
    } else {
        None
    };
    crate::todo::save_todos(
        &session_id,
        &[crate::todo::TodoItem {
            id: "unfinished".into(),
            content: "Finish the ordinary client task".into(),
            status: "pending".into(),
            priority: "high".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    send(
        &mut writer,
        json!({"type":"message","id":2,"content":"work on the pending task"}),
    )
    .await;
    tokio::time::timeout(
        Duration::from_secs(10),
        provider.continuation_started.notified(),
    )
    .await
    .expect("ordinary client did not get daemon-owned continuation");
    // Drain the real wire while the second model request is held open. A Done
    // from the initial turn would be a premature terminal, even if more follows.
    let mut saw_notice = false;
    let before_release = tokio::time::timeout(Duration::from_millis(150), async {
        loop {
            let event = receive(&mut reader).await;
            if let ServerEvent::Notification { message, .. } = &event {
                saw_notice |= message.contains("/poke off") && !message.contains("left");
            }
            assert!(
                !matches!(event, ServerEvent::Done { id: 2 }),
                "premature Done: {event:?}"
            );
            assert!(
                !matches!(event, ServerEvent::Error { .. }),
                "unexpected error: {event:?}"
            );
        }
    })
    .await;
    assert!(before_release.is_err());
    assert!(saw_notice, "missing continuation notice on the socket");

    // A real runtime command must bypass the Agent mutex held by this request.
    let manager = crate::background::global();
    let background = manager
        .spawn("bash", &session_id, |_| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(crate::background::TaskResult {
                exit_code: Some(0),
                error: None,
                status: None,
            })
        })
        .await;
    send(
        &mut writer,
        json!({"type":"runtime_command", "id":51,
        "command":"background_cancel", "args":[background.task_id]}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = receive(&mut reader).await;
            assert!(
                !matches!(event, ServerEvent::Error { id: 51, .. }),
                "cancel rejected while busy: {event:?}"
            );
            if let ServerEvent::RuntimeCommandResult { id: 51, data, .. } = event {
                assert_eq!(data["cancelled"], true);
                break;
            }
        }
    })
    .await
    .expect("background cancel waited for the running Agent");
    for path in [background.status_file, background.output_file] {
        let _ = tokio::fs::remove_file(path).await;
    }

    if let Some((_, observer_reader, observer_writer)) = observer.as_mut() {
        disable_auto_poke(observer_reader, observer_writer).await;
    }
    provider.release_continuation.notify_one();
    let mut saw_off_notice = false;
    let mut stops = 0;
    loop {
        let event = receive(&mut reader).await;
        assert!(
            !matches!(event, ServerEvent::Error { .. }),
            "unexpected error: {event:?}"
        );
        if let ServerEvent::Notification { message, .. } = &event {
            saw_off_notice |= message.contains("Auto-poke skipped: auto-poke is off");
            stops += usize::from(message == crate::todo::TOOL_FREE_POKE_NOTICE);
        }
        if matches!(event, ServerEvent::Done { id: 2 }) {
            break;
        }
    }
    assert_eq!(saw_off_notice, disable_from_observer);
    assert_eq!(stops, usize::from(!disable_from_observer && !productive));
    let expected = if disable_from_observer {
        2
    } else if productive {
        1 + 12
    } else {
        1 + 2
    };
    assert_eq!(provider.calls.load(Ordering::SeqCst), expected);
    history_after_terminal(&mut reader, &mut writer).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), expected);
    task.abort();
    let _ = task.await;
    if let Some((task, _, _)) = observer {
        task.abort();
        let _ = task.await;
    }
}

async fn disable_auto_poke(
    reader: &mut BufReader<crate::transport::ReadHalf>,
    writer: &mut crate::transport::WriteHalf,
) {
    send(
        writer,
        json!({"type":"runtime_command","id":11,"command":"poke","args":["off"]}),
    )
    .await;
    loop {
        match receive(reader).await {
            ServerEvent::RuntimeCommandResult { id: 11, data, .. } => {
                assert_eq!(data["poke_enabled"], false);
                return;
            }
            ServerEvent::Error { message, .. } => panic!("/poke off rejected: {message}"),
            _ => {}
        }
    }
}

async fn history_after_terminal(
    reader: &mut BufReader<crate::transport::ReadHalf>,
    writer: &mut crate::transport::WriteHalf,
) -> Vec<crate::protocol::HistoryMessage> {
    // An ordered protocol barrier detects queued duplicate terminals without
    // relying on a sleep or racing the daemon's final event publication.
    send(writer, json!({"type":"get_history","id":3})).await;
    loop {
        let event = receive(reader).await;
        match event {
            ServerEvent::History {
                id: 3, messages, ..
            } => return messages,
            ServerEvent::Done { id: 2 }
            | ServerEvent::Error { .. }
            | ServerEvent::SoftInterruptInjected { .. }
            | ServerEvent::TextDelta { .. } => panic!("unexpected event after terminal: {event:?}"),
            _ => {}
        }
    }
}
