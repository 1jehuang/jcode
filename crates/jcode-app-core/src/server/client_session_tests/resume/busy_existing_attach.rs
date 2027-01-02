#[tokio::test]
async fn handle_resume_session_allows_live_attach_when_existing_agent_is_busy() -> Result<()> {
    let _guard = crate::storage::lock_test_env();
    #[cfg(unix)]
    let fixture = session_mcp::Fixture::new();
    let (_runtime, prev_runtime) = setup_runtime_dir()?;

    let target_session_id = "session_existing_live_busy";
    let temp_session_id = "session_temp_connecting_busy";

    let persisted_message = crate::session::StoredMessage {
        id: "msg-live-busy".to_string(),
        role: crate::message::Role::User,
        content: vec![crate::message::ContentBlock::Text {
            text: "persisted busy attach history".to_string(),
            cache_control: None,
        }]
        .into(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    };

    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let existing_registry = Registry::new(provider.clone()).await;
    #[cfg(unix)]
    {
        fixture.snapshot(target_session_id, Some("server_a"));
        fixture
            .register(&existing_registry, target_session_id)
            .await;
        session_mcp::Fixture::call(&existing_registry, target_session_id, "server_a").await;
        fixture.snapshot(target_session_id, Some("server_b"));
    }
    let existing_agent = Arc::new(Mutex::new(build_test_agent_with_id(
        provider.clone(),
        existing_registry.clone(),
        target_session_id,
        vec![persisted_message],
    )));

    #[cfg(unix)]
    existing_agent
        .lock()
        .await
        .set_working_dir(fixture.working_dir());

    let new_registry = Registry::new(provider.clone()).await;
    let new_agent = Arc::new(Mutex::new(build_test_agent_with_id(
        provider.clone(),
        new_registry.clone(),
        temp_session_id,
        Vec::new(),
    )));

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([
            (target_session_id.to_string(), Arc::clone(&existing_agent)),
            (temp_session_id.to_string(), Arc::clone(&new_agent)),
        ]),
    ));
    let shutdown_signals = Arc::new(RwLock::new(HashMap::<String, InterruptSignal>::new()));
    let soft_interrupt_queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let now = Instant::now();
    let client_connections = Arc::new(RwLock::new(HashMap::from([
        (
            "conn_existing".to_string(),
            ClientConnectionInfo {
                client_id: "conn_existing".to_string(),
                session_id: target_session_id.to_string(),
                client_instance_id: None,
                debug_client_id: Some("debug_existing".to_string()),
                connected_at: now,
                last_seen: now,
                is_processing: true,
                current_tool_name: Some("bash".to_string()),
                terminal_env: Vec::new(),
                disconnect_tx: mpsc::unbounded_channel().0,
            },
        ),
        (
            "conn_new".to_string(),
            ClientConnectionInfo {
                client_id: "conn_new".to_string(),
                session_id: temp_session_id.to_string(),
                client_instance_id: None,
                debug_client_id: Some("debug_new".to_string()),
                connected_at: now,
                last_seen: now,
                is_processing: false,
                current_tool_name: None,
                terminal_env: Vec::new(),
                disconnect_tx: mpsc::unbounded_channel().0,
            },
        ),
    ])));
    let swarm_members = Arc::new(RwLock::new(HashMap::<String, SwarmMember>::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::<String, HashSet<String>>::new()));
    let file_touch = FileTouchService::new();
    let channel_subscriptions = Arc::new(RwLock::new(HashMap::<
        String,
        HashMap<String, HashSet<String>>,
    >::new()));
    let channel_subscriptions_by_session = Arc::new(RwLock::new(HashMap::<
        String,
        HashMap<String, HashSet<String>>,
    >::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::<String, String>::new()));
    let client_count = Arc::new(RwLock::new(2usize));
    let (writer, peer_stream) = test_writer()?;
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel::<ServerEvent>();
    let event_history = Arc::new(RwLock::new(VecDeque::<SwarmEvent>::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel::<SwarmEvent>(8);
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());

    let mut client_selfdev = false;
    let mut client_session_id = temp_session_id.to_string();
    let _busy_guard = existing_agent.lock().await;

    handle_resume_session(
        77,
        target_session_id.to_string(),
        ResumeTarget::Normal,
        None,
        None,
        false,
        None,
        false,
        &mut client_selfdev,
        &mut client_session_id,
        "conn_new",
        &new_agent,
        &provider,
        &new_registry,
        &sessions,
        &shutdown_signals,
        &soft_interrupt_queues,
        &client_connections,
        &Arc::new(RwLock::new(ClientDebugState::default())),
        &swarm_members,
        &swarms_by_id,
        &file_touch,
        &channel_subscriptions,
        &channel_subscriptions_by_session,
        &swarm_plans,
        &swarm_coordinators,
        &client_count,
        &writer,
        "test-server",
        "🌿",
        &client_event_tx,
        &mcp_pool,
        &event_history,
        &event_counter,
        &swarm_event_tx,
        false,
        false,
    )
    .await?;

    // The desktop follows a target-aware resume with the normal subscribe
    // bookkeeping while the original client can still be processing. That
    // bookkeeping must never wait for the live agent lock, otherwise the
    // desktop's immediately following state request remains unread and times
    // out after ten seconds.
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        handle_subscribe(
            77,
            Some("/tmp/jcode-busy-desktop-attach".to_string()),
            Some(true),
            false,
            &mut client_selfdev,
            target_session_id,
            "conn_new",
            &None,
            &existing_agent,
            &new_registry,
            true,
            &swarm_members,
            &swarms_by_id,
            &channel_subscriptions,
            &channel_subscriptions_by_session,
            &swarm_plans,
            &swarm_coordinators,
            &client_event_tx,
            &mcp_pool,
            &event_history,
            &event_counter,
            &swarm_event_tx,
            &sessions,
            &soft_interrupt_queues,
        ),
    )
    .await
    .expect("subscribe bookkeeping must not wait for a busy live agent");

    // Resume and subscribe both answer request id 77, so each emits its own
    // Done. Collect both batches, otherwise the assertions below only ever see
    // resume's events and subscribe's are invisible.
    let mut events = collect_events_until_done(&mut client_event_rx, 77).await;
    events.extend(collect_events_until_done(&mut client_event_rx, 77).await);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ServerEvent::Done { id } if *id == 77)),
        "expected Done event for busy live attach, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ServerEvent::Error { .. })),
        "busy live attach should not emit error events: {events:?}"
    );
    // A remote (gateway) client has no other way to learn its session id, and
    // without it a dropped connection cannot reattach: the next Subscribe
    // carries no `target_session_id`, so the server hands it a fresh session
    // and the in-flight turn becomes unreachable.
    assert!(
        events.iter().any(|event| matches!(
            event,
            ServerEvent::SessionId { session_id } if session_id == target_session_id
        )),
        "subscribe must report the bound session id so clients can reattach: {events:?}"
    );

    let mut peer_reader = tokio::io::BufReader::new(peer_stream);
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::io::AsyncBufReadExt::read_line(&mut peer_reader, &mut line),
    )
    .await
    .expect("history should be written promptly")?;
    let event: ServerEvent = serde_json::from_str(line.trim())?;
    match event {
        ServerEvent::Todos {
            session_id,
            payload,
            ..
        } => {
            assert_eq!(session_id, target_session_id);
            let payload: serde_json::Value = serde_json::from_str(&payload)?;
            assert!(payload["todos"].is_array());
        }
        other => {
            panic!("authoritative todos must precede the potentially huge History, got {other:?}")
        }
    }
    line.clear();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::io::AsyncBufReadExt::read_line(&mut peer_reader, &mut line),
    )
    .await
    .expect("history follows the early todo snapshot")?;
    let event: ServerEvent = serde_json::from_str(line.trim())?;
    match event {
        ServerEvent::History {
            session_id,
            messages,
            ..
        } => {
            assert_eq!(session_id, target_session_id);
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].content, "persisted busy attach history");
        }
        other => panic!("expected history event, got {other:?}"),
    }

    let mut next_turn = Box::pin(existing_agent.lock());
    assert!(futures::poll!(&mut next_turn).is_pending());
    drop(_busy_guard);
    let next_guard = next_turn.await;
    #[cfg(unix)]
    assert!(
        !next_guard
            .registry()
            .tool_names()
            .await
            .iter()
            .any(|name| name.starts_with("mcp__server_a__"))
    );
    drop(next_guard);
    #[cfg(unix)]
    {
        session_mcp::Fixture::call(&existing_registry, target_session_id, "server_b").await;
        assert!(
            !existing_registry
                .tool_names()
                .await
                .iter()
                .any(|name| name.starts_with("mcp__server_a__"))
        );
    }
    crate::session_env::remove_session_env(target_session_id);
    restore_runtime_dir(prev_runtime);
    Ok(())
}
