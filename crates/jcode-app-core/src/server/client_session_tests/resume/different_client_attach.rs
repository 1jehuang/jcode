#[tokio::test]
async fn handle_resume_session_allows_attach_from_different_client_instance() -> Result<()> {
    let _guard = crate::storage::lock_test_env();
    #[cfg(unix)]
    let fixture = session_mcp::Fixture::new();
    #[cfg(unix)]
    fixture.disk_server();
    let (_runtime, prev_runtime) = setup_runtime_dir()?;

    let target_session_id = "session_existing_live_local_history_rejected";
    let temp_session_id = "session_temp_connecting_local_history_rejected";

    let mut persisted = crate::session::Session::create_with_id(
        target_session_id.to_string(),
        None,
        Some("Reconnect Local History Rejected".to_string()),
    );
    persisted.save()?;

    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let existing_registry = Registry::new(provider.clone()).await;
    #[cfg(unix)]
    {
        fixture.snapshot(target_session_id, Some("server_a"));
        fixture
            .register(&existing_registry, target_session_id)
            .await;
        session_mcp::Fixture::call(&existing_registry, target_session_id, "server_a").await;
    }
    let existing_agent = Arc::new(Mutex::new(build_test_agent_with_id(
        provider.clone(),
        existing_registry.clone(),
        target_session_id,
        Vec::new(),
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
    let (disconnect_tx, mut disconnect_rx) = mpsc::unbounded_channel();
    let client_connections = Arc::new(RwLock::new(HashMap::from([
        (
            "conn_existing".to_string(),
            ClientConnectionInfo {
                client_id: "conn_existing".to_string(),
                session_id: target_session_id.to_string(),
                client_instance_id: Some("client_instance_existing".to_string()),
                debug_client_id: Some("debug_existing".to_string()),
                connected_at: now,
                last_seen: now,
                is_processing: false,
                current_tool_name: None,
                terminal_env: Vec::new(),
                disconnect_tx,
            },
        ),
        (
            "conn_new".to_string(),
            ClientConnectionInfo {
                client_id: "conn_new".to_string(),
                session_id: temp_session_id.to_string(),
                client_instance_id: Some("client_instance_new".to_string()),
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
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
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
    let (writer, _peer_stream) = test_writer()?;
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel::<ServerEvent>();
    let event_history = Arc::new(RwLock::new(VecDeque::<SwarmEvent>::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel::<SwarmEvent>(8);
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());

    let mut client_selfdev = false;
    let mut client_session_id = temp_session_id.to_string();

    for (_index, _snapshot) in [Some("server_b"), Some("server_b"), Some("server_b"), None]
        .into_iter()
        .enumerate()
    {
        #[cfg(unix)]
        {
            if _index == 2 {
                fixture.reconfigure(target_session_id, "server_b");
            } else {
                fixture.snapshot(target_session_id, _snapshot);
            }
        }
        handle_resume_session(
            45,
            target_session_id.to_string(),
            ResumeTarget::Normal,
            None,
            Some("client_instance_new"),
            true,
            None,
            true,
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
            &client_debug_state,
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

        // A subsequent turn sees the prepared authoritative tool surface.
        drop(existing_agent.lock().await);
        #[cfg(unix)]
        {
            if let Some(server) = _snapshot {
                session_mcp::Fixture::call(&existing_registry, target_session_id, server).await;
            }
            let names = existing_registry.tool_names().await;
            assert!(!names.iter().any(|name| name.starts_with("mcp__server_a__")));
            if _snapshot.is_none() {
                assert!(!names.iter().any(|name| name.starts_with("mcp__server_b__")));
            }
            session_mcp::Fixture::call(&existing_registry, target_session_id, "disk").await;
            assert_eq!(
                fixture.starts("disk"),
                1,
                "unchanged disk server must keep its process"
            );
            if _snapshot.is_some() {
                assert_eq!(
                    fixture.starts("server_b"),
                    if _index == 2 { 2 } else { 1 },
                    "only changed client servers may restart"
                );
            }
        }
    }

    let events = collect_events_until_done(&mut client_event_rx, 45).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ServerEvent::Done { id } if *id == 45)),
        "expected Done event for live attach, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ServerEvent::Error { .. })),
        "attach should not emit error events: {events:?}"
    );

    assert_eq!(client_session_id, target_session_id);
    assert!(
        disconnect_rx.try_recv().is_err(),
        "existing live client must not be kicked"
    );
    let connections = client_connections.read().await;
    assert!(connections.contains_key("conn_existing"));
    assert_eq!(
        connections
            .get("conn_new")
            .map(|info| (info.session_id.as_str(), info.client_instance_id.as_deref())),
        Some((target_session_id, Some("client_instance_new")))
    );
    drop(connections);
    let sessions_guard = sessions.read().await;
    assert!(Arc::ptr_eq(
        sessions_guard
            .get(target_session_id)
            .ok_or_else(|| anyhow!("existing live session should remain mapped"))?,
        &existing_agent
    ));
    assert!(!sessions_guard.contains_key(temp_session_id));

    crate::session_env::remove_session_env(target_session_id);
    restore_runtime_dir(prev_runtime);
    Ok(())
}
