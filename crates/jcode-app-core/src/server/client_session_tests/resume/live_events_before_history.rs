#[tokio::test]
async fn handle_resume_session_registers_live_events_before_history_replay() -> Result<()> {
    restored_resume_with_history_backpressure(false).await
}

#[tokio::test]
async fn restored_resume_finishes_when_recovery_turn_owns_agent() -> Result<()> {
    restored_resume_with_history_backpressure(true).await
}

async fn restored_resume_with_history_backpressure(recovery_turn: bool) -> Result<()> {
    let _guard = crate::storage::lock_test_env();
    let (_runtime, prev_runtime) = setup_runtime_dir()?;

    let target_session_id = "session_restore_target";
    let temp_session_id = "session_restore_temp";

    let mut persisted = crate::session::Session::create_with_id(
        target_session_id.to_string(),
        None,
        Some("Resume Registration Ordering".to_string()),
    );
    persisted.save()?;

    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let registry = Registry::new(provider.clone()).await;
    let agent = Arc::new(Mutex::new(build_test_agent_with_id(
        provider.clone(),
        registry.clone(),
        temp_session_id,
        Vec::new(),
    )));

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(temp_session_id.to_string(), Arc::clone(&agent))]),
    ));
    let shutdown_signals = Arc::new(RwLock::new(HashMap::<String, InterruptSignal>::new()));
    let soft_interrupt_queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let now = Instant::now();
    let client_connections = Arc::new(RwLock::new(HashMap::from([(
        "conn_restore".to_string(),
        ClientConnectionInfo {
            client_id: "conn_restore".to_string(),
            session_id: temp_session_id.to_string(),
            client_instance_id: None,
            debug_client_id: Some("debug_restore".to_string()),
            connected_at: now,
            last_seen: now,
            is_processing: false,
            current_tool_name: None,
            terminal_env: Vec::new(),
            disconnect_tx: mpsc::unbounded_channel().0,
        },
    )])));
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
    let (placeholder_event_tx, _placeholder_event_rx) = mpsc::unbounded_channel::<ServerEvent>();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([(
        temp_session_id.to_string(),
        SwarmMember {
            session_id: temp_session_id.to_string(),
            event_tx: placeholder_event_tx,
            event_txs: HashMap::new(),
            working_dir: None,
            swarm_id: None,
            swarm_enabled: false,
            status: "ready".to_string(),
            detail: None,
            task_label: None,
            friendly_name: Some("restore".to_string()),
            report_back_to_session_id: None,
            latest_completion_report: None,
            role: "agent".to_string(),
            joined_at: now,
            last_status_change: now,
            is_headless: false,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: crate::protocol::SwarmMemberRuntime::default(),
        },
    )])));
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
    let client_count = Arc::new(RwLock::new(1usize));
    let (writer, peer_stream) = test_writer()?;
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel::<ServerEvent>();
    let event_history = Arc::new(RwLock::new(VecDeque::<SwarmEvent>::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel::<SwarmEvent>(8);
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());

    let mut client_selfdev = false;
    let mut client_session_id = temp_session_id.to_string();
    let writer_guard = writer.lock().await;

    let resume_task = tokio::spawn({
        let agent = Arc::clone(&agent);
        let provider = Arc::clone(&provider);
        let registry = registry.clone();
        let sessions = Arc::clone(&sessions);
        let shutdown_signals = Arc::clone(&shutdown_signals);
        let soft_interrupt_queues = Arc::clone(&soft_interrupt_queues);
        let client_connections = Arc::clone(&client_connections);
        let client_debug_state = Arc::clone(&client_debug_state);
        let swarm_members = Arc::clone(&swarm_members);
        let swarms_by_id = Arc::clone(&swarms_by_id);
        let file_touch = file_touch.clone();
        let channel_subscriptions = Arc::clone(&channel_subscriptions);
        let channel_subscriptions_by_session = Arc::clone(&channel_subscriptions_by_session);
        let swarm_plans = Arc::clone(&swarm_plans);
        let swarm_coordinators = Arc::clone(&swarm_coordinators);
        let client_count = Arc::clone(&client_count);
        let writer = Arc::clone(&writer);
        let client_event_tx = client_event_tx.clone();
        let mcp_pool = Arc::clone(&mcp_pool);
        let event_history = Arc::clone(&event_history);
        let event_counter = Arc::clone(&event_counter);
        let swarm_event_tx = swarm_event_tx.clone();
        async move {
            handle_resume_session(
                46,
                target_session_id.to_string(),
                ResumeTarget::Normal,
                None,
                None,
                false,
                None,
                false,
                &mut client_selfdev,
                &mut client_session_id,
                "conn_restore",
                &agent,
                &provider,
                &registry,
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
            .await
        }
    });

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let registered = {
                let members = swarm_members.read().await;
                members
                    .get(target_session_id)
                    .map(|member| member.event_txs.contains_key("conn_restore"))
                    .unwrap_or(false)
            };
            if registered {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(|_| anyhow!("live event sender should register before history replay completes"))?;

    assert!(
        !resume_task.is_finished(),
        "resume should still be blocked on history replay while writer is locked"
    );

    // Deliver through the actual phone/headless host after target registration,
    // while History is still blocked on the connection writer.
    let early_peer = if !recovery_turn {
        use crate::mobile_runner::LocalSessionHost;
        let host = crate::server::mobile_local::DaemonSessions {
            provider: provider.clone(),
            mcp_pool: Arc::new(tokio::sync::OnceCell::new_with(Some(mcp_pool.clone()))),
            sessions: Arc::clone(&sessions),
            soft_interrupt_queues: Arc::clone(&soft_interrupt_queues),
            swarm: crate::server::live_turn::LiveTurnSwarmContext::new(
                &swarm_members,
                &swarms_by_id,
                &event_history,
                &event_counter,
                &swarm_event_tx,
            ),
        };
        host.deliver(target_session_id, "peer-B").await?;
        Some(
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let event = client_event_rx.recv().await.expect("registered stream");
                    if matches!(event, ServerEvent::PeerUserMessage { .. }) {
                        break event;
                    }
                }
            })
            .await?,
        )
    } else {
        None
    };
    assert!(
        !resume_task.is_finished(),
        "peer was delivered before History"
    );

    // Simulate a recovered/background turn taking the published agent while
    // History is held by outbound backpressure. The inbound subscribe handler
    // must still finish so the same connection can read Escape/messages.
    let recovery_guard = if recovery_turn {
        Some(
            tokio::time::timeout(std::time::Duration::from_secs(5), agent.lock())
                .await
                .map_err(|_| anyhow!("history preparation must release the agent"))?,
        )
    } else {
        None
    };
    drop(writer_guard);

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), resume_task).await;
    assert!(
        result.is_ok(),
        "restored subscribe must finish without waiting for the recovery turn"
    );
    result
        .unwrap()
        .map_err(|e| anyhow!("resume task join: {e}"))??;
    drop(recovery_guard);

    let events = collect_events_until_done(&mut client_event_rx, 46).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ServerEvent::Done { id } if *id == 46)),
        "expected Done event for restore resume, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ServerEvent::Error { .. })),
        "restore resume should not emit error events: {events:?}"
    );

    if let Some(peer) = early_peer {
        assert!(
            matches!(&peer, ServerEvent::PeerUserMessage { session_id:Some(owner), content }
            if owner == target_session_id && content == "peer-B")
        );
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(peer_stream);
        let history = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.expect("history wire");
                let value: serde_json::Value = serde_json::from_str(&line).expect("wire JSON");
                if value["type"] == "history" {
                    break value;
                }
            }
        })
        .await?;
        assert_eq!(history["session_id"], target_session_id);
        if let Some(path) = jcode_env::var_os("JCODE_TEST_PEER_OWNER_TRACE") {
            std::fs::write(
                path,
                serde_json::to_vec(&serde_json::json!({
                    "peer": peer, "history": history,
                }))?,
            )?;
        }
    }

    restore_runtime_dir(prev_runtime);
    Ok(())
}
