#[tokio::test]
async fn handle_resume_session_registers_live_events_before_history_replay() -> Result<()> {
    restored_resume_with_history_backpressure(false, false).await
}

#[tokio::test]
async fn restored_resume_finishes_when_recovery_turn_owns_agent() -> Result<()> {
    restored_resume_with_history_backpressure(true, false).await
}

#[tokio::test]
async fn restored_resume_drains_completion_after_its_persistence_lock_releases() -> Result<()> {
    restored_resume_with_history_backpressure(true, true).await
}

#[tokio::test]
async fn completion_during_restored_history_keeps_receiving_client_identity() -> Result<()> {
    restored_resume_with_history_backpressure(false, true).await
}

fn resume_client_env() -> Vec<(String, String)> {
    vec![
        ("TMUX".into(), "receiving-client-pane".into()),
        ("DISPLAY".into(), "receiving-client-display".into()),
        ("YARAN_SESSION_ID".into(), "receiving-client-session".into()),
    ]
}

#[derive(Clone, Default)]
struct ResumeCompletionProvider {
    identities: Arc<std::sync::Mutex<Vec<HashMap<String, String>>>>,
}

#[async_trait]
impl Provider for ResumeCompletionProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let mut command = std::process::Command::new("unused-test-command");
        crate::hooks::apply_current_client_terminal_env(&mut command);
        self.identities.lock().unwrap().push(
            command
                .get_envs()
                .filter_map(|(key, value)| {
                    let key = key.to_str()?;
                    if !["TMUX", "DISPLAY", "YARAN_SESSION_ID"].contains(&key) {
                        return None;
                    }
                    Some((key.to_owned(), value?.to_string_lossy().into_owned()))
                })
                .collect(),
        );
        Ok(Box::pin(tokio_stream::iter([
            Ok(crate::message::StreamEvent::TextDelta(
                "completion handled".into(),
            )),
            Ok(crate::message::StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }
    fn name(&self) -> &str {
        "resume-completion-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

async fn restored_resume_with_history_backpressure(
    recovery_turn: bool,
    queued_completion: bool,
) -> Result<()> {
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

    let completion_provider = ResumeCompletionProvider::default();
    let early_completion = queued_completion && !recovery_turn;
    let provider: Arc<dyn Provider> = if queued_completion {
        Arc::new(completion_provider.clone())
    } else {
        Arc::new(MockProvider)
    };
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
            supports_user_response: false,
            client_id: "conn_restore".to_string(),
            session_id: temp_session_id.to_string(),
            client_instance_id: None,
            debug_client_id: Some("debug_restore".to_string()),
            connected_at: now,
            last_seen: now,
            is_processing: false,
            current_tool_name: None,
            terminal_env: resume_client_env(),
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
    let (writer, _peer_stream) = test_writer()?;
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
        let mut registry = registry.clone();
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
            crate::hooks::with_client_terminal_env(
                resume_client_env(),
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
                    &mut registry,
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
                ),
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
    let restored_agent = sessions
        .read()
        .await
        .get(target_session_id)
        .cloned()
        .unwrap();
    assert!(
        !Arc::ptr_eq(&agent, &restored_agent),
        "resume must use the destination runtime"
    );

    // Simulate a recovered/background turn taking the published agent while
    // History is held by outbound backpressure. The inbound subscribe handler
    // must still finish so the same connection can read Escape/messages.
    let recovery_guard = if recovery_turn {
        Some(
            tokio::time::timeout(std::time::Duration::from_secs(5), restored_agent.lock())
                .await
                .map_err(|_| anyhow!("history preparation must release the agent"))?,
        )
    } else {
        None
    };
    let queued = if queued_completion {
        let queue = if let Some(guard) = recovery_guard.as_ref() {
            guard.soft_interrupt_queue()
        } else {
            restored_agent.lock().await.soft_interrupt_queue()
        };
        if early_completion {
            crate::server::background_tasks::dispatch_background_task_completion(
                &crate::bus::BackgroundTaskCompleted {
                    task_id: "early-history-completion".into(),
                    tool_name: "bash".into(),
                    display_name: None,
                    session_id: target_session_id.into(),
                    status: crate::bus::BackgroundTaskStatus::Completed,
                    exit_code: Some(0),
                    output_preview: "completion during restored history replay".into(),
                    output_file: "unused.output".into(),
                    duration_secs: 1.0,
                    notify: false,
                    wake: true,
                },
                &sessions,
                &soft_interrupt_queues,
                &swarm_members,
                &swarms_by_id,
                &event_history,
                &event_counter,
                &swarm_event_tx,
            )
            .await;
            wait_for_completion(&mut client_event_rx).await;
            assert!(
                !resume_task.is_finished(),
                "completion must run before History releases"
            );
            assert_eq!(
                *completion_provider.identities.lock().unwrap(),
                vec![resume_client_env().into_iter().collect()],
                "the early wake must use the receiving client's saved snapshot"
            );
        } else {
            queue
                .lock()
                .unwrap()
                .push(jcode_agent_runtime::SoftInterruptMessage {
                    content: "completion during restored history replay".into(),
                    images: Vec::new(),
                    urgent: false,
                    source: jcode_agent_runtime::SoftInterruptSource::BackgroundTask,
                    client_id: None,
                });
        }
        Some(queue)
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
    if let Some(queue) = queued {
        if !early_completion {
            wait_for_completion(&mut client_event_rx).await;
        }
        let agent = restored_agent.lock().await;
        assert_eq!(agent.messages().iter().flat_map(|message| message.content.iter())
            .filter(|block| matches!(block, ContentBlock::Text { text, .. } if text.contains("completion during restored history replay"))).count(), 1);
        assert!(queue.lock().unwrap().is_empty());
    }

    restore_runtime_dir(prev_runtime);
    Ok(())
}

async fn wait_for_completion(client_event_rx: &mut mpsc::UnboundedReceiver<ServerEvent>) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match client_event_rx.recv().await.unwrap() {
                ServerEvent::Done { id: 0 } => break,
                ServerEvent::TurnEvent { event, .. }
                    if matches!(*event, ServerEvent::Done { id: 0 }) =>
                {
                    break;
                }
                ServerEvent::Error { message, .. } => {
                    panic!("completion wake failed: {message}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("completion must drain without another client request");
}
