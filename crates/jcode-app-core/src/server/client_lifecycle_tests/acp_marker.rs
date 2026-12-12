use super::*;

#[derive(Clone)]
struct MarkerCaptureProvider(Arc<std::sync::Mutex<Vec<String>>>);

#[async_trait]
impl Provider for MarkerCaptureProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        self.0.lock().unwrap().push("done".into());
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::TextDelta("ok".into())),
            Ok(StreamEvent::MessageEnd { stop_reason: None }),
        ])))
    }
    fn name(&self) -> &str {
        "marker-capture"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn acp_subscribe_marks_new_session_but_not_attach_or_non_acp() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider_template: Arc<dyn Provider> = Arc::new(MarkerCaptureProvider(captured));

    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let global_session_id = Arc::new(RwLock::new(String::new()));
    let client_count = Arc::new(RwLock::new(0usize));
    let client_connections = Arc::new(RwLock::new(HashMap::new()));
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let shared_context = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let file_touch = FileTouchService::new();
    let channel_subscriptions = Arc::new(RwLock::new(HashMap::new()));
    let channel_subscriptions_by_session = Arc::new(RwLock::new(HashMap::new()));
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
    let (_debug_response_tx, _) = broadcast::channel(8);
    let event_history = Arc::new(RwLock::new(std::collections::VecDeque::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _) = broadcast::channel(8);
    let (_global_event_tx, _) = broadcast::channel(8);
    let global_is_processing = Arc::new(RwLock::new(false));
    let shutdown_signals = Arc::new(RwLock::new(HashMap::new()));
    let soft_interrupt_queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());

    let connect = || {
        let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
        let server_task = tokio::spawn(handle_client(
            server_stream,
            Arc::clone(&sessions),
            _global_event_tx.clone(),
            provider_template.clone(),
            global_is_processing.clone(),
            global_session_id.clone(),
            client_count.clone(),
            Arc::clone(&client_connections),
            swarm_members.clone(),
            swarms_by_id.clone(),
            shared_context.clone(),
            swarm_plans.clone(),
            swarm_coordinators.clone(),
            file_touch.clone(),
            channel_subscriptions.clone(),
            channel_subscriptions_by_session.clone(),
            client_debug_state.clone(),
            _debug_response_tx.clone(),
            event_history.clone(),
            event_counter.clone(),
            swarm_event_tx.clone(),
            "jcode-test".to_string(),
            "🧪".to_string(),
            mcp_pool.clone(),
            shutdown_signals.clone(),
            soft_interrupt_queues.clone(),
            AwaitMembersRuntime::default(),
            SwarmMutationRuntime::default(),
        ));
        (server_task, client_stream)
    };

    let (acp_task, acp_stream) = connect();
    let (acp_reader, mut acp_writer) = acp_stream.into_split();
    let mut acp_reader = BufReader::new(acp_reader);

    async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn until(
        reader: &mut BufReader<crate::transport::ReadHalf>,
        predicate: impl Fn(&ServerEvent) -> bool,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                assert!(
                    !matches!(event, ServerEvent::Error { .. }),
                    "unexpected server error: {event:?}"
                );
                if predicate(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("daemon event timeout")
    }
    use serde_json::json;

    // A first Subscribe from the ACP adapter with no target marks the new
    // session, and the marker reaches the snapshot after a message turn.
    send(
        &mut acp_writer,
        json!({"type":"subscribe","id":201,
        "working_dir":home._home.path(),"client_instance_id":"acp"}),
    )
    .await;
    until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::Done { id: 201 })
    })
    .await;
    send(
        &mut acp_writer,
        serde_json::to_value(Request::GetState { id: 207 }).unwrap(),
    )
    .await;
    let ServerEvent::State {
        session_id: acp_session_id,
        ..
    } = until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::State { id: 207, .. })
    })
    .await
    else {
        unreachable!()
    };
    send(
        &mut acp_writer,
        json!({"type":"message","id":202,"content":"hello from the ide"}),
    )
    .await;
    until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::Done { id: 202 })
    })
    .await;
    let saved = crate::session::Session::load(&acp_session_id).unwrap();
    assert_eq!(saved.client_instance_id.as_deref(), Some("acp"));

    // A plain client subscribing without client_instance_id stays unmarked.
    let (plain_task, plain_stream) = connect();
    let (plain_reader, mut plain_writer) = plain_stream.into_split();
    let mut plain_reader = BufReader::new(plain_reader);
    send(
        &mut plain_writer,
        json!({"type":"subscribe","id":203,"working_dir":home._home.path()}),
    )
    .await;
    until(&mut plain_reader, |e| {
        matches!(e, ServerEvent::Done { id: 203 })
    })
    .await;
    send(
        &mut plain_writer,
        serde_json::to_value(Request::GetState { id: 208 }).unwrap(),
    )
    .await;
    let ServerEvent::State {
        session_id: plain_session_id,
        ..
    } = until(&mut plain_reader, |e| {
        matches!(e, ServerEvent::State { id: 208, .. })
    })
    .await
    else {
        unreachable!()
    };
    send(
        &mut plain_writer,
        json!({"type":"message","id":204,"content":"terminal hello"}),
    )
    .await;
    until(&mut plain_reader, |e| {
        matches!(e, ServerEvent::Done { id: 204 })
    })
    .await;
    let saved = crate::session::Session::load(&plain_session_id).unwrap();
    assert_eq!(saved.client_instance_id, None);

    // An ACP Subscribe that attaches to the existing unmarked session must
    // not stamp or overwrite its origin.
    send(
        &mut acp_writer,
        json!({"type":"subscribe","id":205,
        "target_session_id":plain_session_id,"client_instance_id":"acp"}),
    )
    .await;
    until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::Done { id: 205 })
    })
    .await;
    send(
        &mut acp_writer,
        json!({"type":"message","id":206,"content":"attach message"}),
    )
    .await;
    until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::Done { id: 206 })
    })
    .await;
    let saved = crate::session::Session::load(&plain_session_id).unwrap();
    assert_eq!(
        saved.client_instance_id, None,
        "attach must not stamp ACP origin on an existing session"
    );

    // A repeated ACP Subscribe on the same connection (no target) still
    // resolves to the attached existing session and must not stamp it either.
    send(
        &mut acp_writer,
        json!({"type":"subscribe","id":209,
        "working_dir":home._home.path(),"client_instance_id":"acp"}),
    )
    .await;
    until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::Done { id: 209 })
    })
    .await;
    send(
        &mut acp_writer,
        json!({"type":"message","id":210,"content":"repeat subscribe"}),
    )
    .await;
    until(&mut acp_reader, |e| {
        matches!(e, ServerEvent::Done { id: 210 })
    })
    .await;
    let saved = crate::session::Session::load(&plain_session_id).unwrap();
    assert_eq!(
        saved.client_instance_id, None,
        "repeated Subscribe must not stamp ACP origin on an existing session"
    );

    acp_task.abort();
    plain_task.abort();
}
