//! Channel notifications retain their session owner across startup and wakeup.
use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{EventStream, Provider};
use crate::tool::Registry;
use async_trait::async_trait;
use std::time::Instant;
use tokio::sync::mpsc;

#[derive(Clone)]
struct UnusedProvider;
#[async_trait]
impl Provider for UnusedProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        Ok(Box::pin(tokio_stream::iter([
            Ok(StreamEvent::TextDelta("resumed worker".into())),
            Ok(StreamEvent::MessageEnd { stop_reason: None }),
        ])))
    }
    fn name(&self) -> &str {
        "test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

async fn fixture(
    headless: bool,
    status: &str,
    attached: bool,
) -> (
    String,
    SessionAgents,
    Arc<RwLock<HashMap<String, SwarmMember>>>,
    Option<mpsc::UnboundedReceiver<ServerEvent>>,
) {
    fixture_with_provider(headless, status, attached, Arc::new(UnusedProvider)).await
}

async fn fixture_with_provider(
    headless: bool,
    status: &str,
    attached: bool,
    provider: Arc<dyn Provider>,
) -> (
    String,
    SessionAgents,
    Arc<RwLock<HashMap<String, SwarmMember>>>,
    Option<mpsc::UnboundedReceiver<ServerEvent>>,
) {
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    agent.set_memory_enabled(false);
    let agent = Arc::new(Mutex::new(agent));
    let id = agent.lock().await.session_id().to_string();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let receiver = if attached {
        Some(event_rx)
    } else {
        drop(event_rx);
        None
    };
    let member = SwarmMember {
        session_id: id.clone(),
        event_tx,
        event_txs: HashMap::new(),
        working_dir: None,
        swarm_id: None,
        swarm_enabled: false,
        status: status.into(),
        detail: None,
        task_label: None,
        friendly_name: None,
        report_back_to_session_id: None,
        latest_completion_report: None,
        role: "agent".into(),
        joined_at: Instant::now(),
        last_status_change: Instant::now(),
        is_headless: headless,
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: Default::default(),
    };
    (
        id.clone(),
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([(id.clone(), agent)]),
        )),
        Arc::new(RwLock::new(HashMap::from([(id, member)]))),
        receiver,
    )
}

#[cfg(unix)]
#[derive(Clone)]
struct IdentityProvider {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    log: std::path::PathBuf,
    final_started: Arc<tokio::sync::Notify>,
    finish: Arc<tokio::sync::Notify>,
}

#[cfg(unix)]
#[async_trait]
impl Provider for IdentityProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let events = if call.is_multiple_of(2) {
            vec![
                StreamEvent::ToolUseStart { id: format!("identity-{call}"), name: "bash".into() },
                StreamEvent::ToolInputDelta(serde_json::json!({"command":format!("printf '%s\\n' \"$YARAN_SESSION_ID\" >> {}", crate::terminal_launch::sh_escape(&self.log.to_string_lossy()))}).to_string()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd { stop_reason: Some("tool_use".into()) },
            ]
        } else {
            if call == 1 {
                self.final_started.notify_one();
                self.finish.notified().await;
            }
            vec![
                StreamEvent::TextDelta("peer handled".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))))
    }
    fn name(&self) -> &str {
        "identity-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn peer_bus_and_completion_wakes_run_tools_as_the_receiving_client() {
    let root = tempfile::tempdir().unwrap();
    let provider = IdentityProvider {
        calls: Arc::default(),
        log: root.path().join("identities"),
        final_started: Arc::default(),
        finish: Arc::default(),
    };
    let (id, sessions, members, mut receiver) =
        fixture_with_provider(true, "ready", true, Arc::new(provider.clone())).await;
    members.write().await.get_mut(&id).unwrap().swarm_id = Some("identity-swarm".into());
    let agent = sessions.read().await[&id].clone();
    let registry = agent.lock().await.registry();
    crate::hooks::with_client_terminal_env(
        vec![("YARAN_SESSION_ID".into(), "receiving-b".into())],
        registry.register_mcp_tools_for_dir(
            None,
            None,
            Some(id.clone()),
            Some(root.path().to_owned()),
        ),
    )
    .await;
    let queue = agent.lock().await.soft_interrupt_queue();
    let queues = Arc::new(RwLock::new(HashMap::from([(id.clone(), queue.clone())])));
    let history = Arc::new(RwLock::new(VecDeque::new()));
    let (tx, _) = broadcast::channel(16);
    let monitor = tokio::spawn(crate::hooks::with_client_terminal_env(
        vec![("YARAN_SESSION_ID".into(), "wrong-bus-a".into())],
        crate::server::Server::monitor_bus(
            crate::bus::Bus::global().subscribe_runtime(),
            crate::server::FileTouchService::new(),
            members.clone(),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(RwLock::new(HashMap::new())),
            sessions.clone(),
            queues,
            history.clone(),
            Arc::new(AtomicU64::new(0)),
            tx,
        ),
    ));
    crate::bus::Bus::global().publish(crate::bus::BusEvent::PeerMessageReceived(
        crate::bus::PeerMessageReceived {
            session_id: id.clone(),
            notification: "<channel source=\"peers\">first</channel>".into(),
        },
    ));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        provider.final_started.notified(),
    )
    .await
    .unwrap();
    // The final status changes before its history write, after the last Agent drain.
    let barrier = history.write().await;
    provider.finish.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while members.read().await[&id].status != "ready" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    registry.set_client_terminal_env(vec![("YARAN_SESSION_ID".into(), "receiving-c".into())]);
    queue
        .lock()
        .unwrap()
        .push(jcode_agent_runtime::SoftInterruptMessage {
            content: "<channel source=\"peers\">second</channel>".into(),
            images: vec![],
            urgent: false,
            source: jcode_agent_runtime::SoftInterruptSource::PeerMessage,
            client_id: None,
        });
    drop(barrier);
    let receiver = receiver.as_mut().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut done = 0;
        while done < 2 {
            let event = receiver.recv().await.unwrap();
            let event = match event {
                ServerEvent::TurnEvent { event, .. } => *event,
                event => event,
            };
            match event {
                ServerEvent::Done { .. } => done += 1,
                ServerEvent::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&provider.log).unwrap(),
        "receiving-b\nreceiving-c\n"
    );
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 4);
    monitor.abort();
    assert!(monitor.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn peer_message_queued_as_a_turn_ends_resumes_with_reply_routing() {
    use jcode_agent_runtime::SoftInterruptSource;
    for busy in [false, true] {
        let (id, sessions, members, mut receiver) = fixture(true, "ready", true).await;
        let agent = sessions.read().await.get(&id).unwrap().clone();
        let queue = agent.lock().await.soft_interrupt_queue();
        let queues = Arc::new(RwLock::new(HashMap::from([(id.clone(), queue.clone())])));
        let (swarm_tx, _) = broadcast::channel(16);
        let swarm = LiveTurnSwarmContext::new(
            &members,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(VecDeque::new())),
            &Arc::new(AtomicU64::new(0)),
            &swarm_tx,
        );
        let busy_guard = if busy { Some(agent.lock().await) } else { None };
        let notification = "<channel source=\"claude-peers\" from_id=\"peer-123\">\nPlease check the build.\n</channel>";
        super::super::background_tasks::dispatch_peer_message(
            &crate::bus::PeerMessageReceived {
                session_id: id.clone(),
                notification: notification.into(),
            },
            &sessions,
            &queues,
            swarm.clone(),
        )
        .await;
        if busy {
            super::super::background_tasks::dispatch_peer_message(
                &crate::bus::PeerMessageReceived {
                    session_id: id.clone(),
                    notification: notification.replace("peer-123", "peer-456"),
                },
                &sessions,
                &queues,
                swarm.clone(),
            )
            .await;
            let pending = queue.lock().unwrap();
            assert_eq!(pending.len(), 2);
            assert_eq!(pending[0].source, SoftInterruptSource::PeerMessage);
            assert!(pending[0].content.contains("using the sender's from_id"));
        }
        drop(busy_guard);
        // Simulate the turn's completion after its last interrupt drain.
        super::super::background_tasks::run_pending_runtime_messages(&id, agent.clone(), swarm)
            .await;
        let receiver = receiver.as_mut().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let event = receiver.recv().await.expect("turn event");
                let event = match event {
                    ServerEvent::TurnEvent { event, .. } => *event,
                    event => event,
                };
                match event {
                    ServerEvent::Done { .. } => break,
                    ServerEvent::Error { message, .. } => panic!("peer wake failed: {message}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("peer message wakes the session without user input");
        let agent = agent.lock().await;
        let deliveries: Vec<_> = agent
            .messages()
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                crate::message::ContentBlock::Text { text, .. } if text.contains(notification) => {
                    Some(text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(deliveries.len(), 1, "peer message delivered once");
        assert!(deliveries[0].contains("using the sender's from_id"));
        assert!(
            !deliveries[0].contains("peer-456"),
            "separate peers keep separate context entries"
        );
        if busy {
            assert_eq!(agent.messages().iter().flat_map(|message| message.content.iter())
                .filter(|block| matches!(block, crate::message::ContentBlock::Text { text, .. } if text.contains("peer-456"))).count(), 1);
        }
        assert!(queue.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn cancelling_peer_dispatch_after_acceptance_keeps_the_owned_turn() {
    let (id, sessions, members, mut receiver) = fixture(true, "ready", true).await;
    let agent = sessions.read().await.get(&id).unwrap().clone();
    let queue = agent.lock().await.soft_interrupt_queue();
    queue
        .lock()
        .unwrap()
        .push(jcode_agent_runtime::SoftInterruptMessage {
            content: "keep this peer payload".into(),
            images: vec![],
            urgent: false,
            source: jcode_agent_runtime::SoftInterruptSource::PeerMessage,
            client_id: None,
        });
    let (swarm_tx, _) = broadcast::channel(16);
    let swarm = LiveTurnSwarmContext::new(
        &members,
        &Arc::new(RwLock::new(HashMap::new())),
        &Arc::new(RwLock::new(VecDeque::new())),
        &Arc::new(AtomicU64::new(0)),
        &swarm_tx,
    );
    // Readers let reservation proceed but block the subsequent running-status write.
    let barrier = members.read().await;
    let id_for_task = id.clone();
    let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        super::super::background_tasks::run_pending_runtime_messages(&id_for_task, agent, swarm)
            .await;
        accepted_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), accepted_rx)
        .await
        .expect("queue admission must finish before the blocked running-status write")
        .unwrap();
    assert!(queue.lock().unwrap().is_empty());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(barrier);
    let receiver = receiver.as_mut().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match receiver.recv().await.unwrap() {
                ServerEvent::TurnEvent { event, .. }
                    if matches!(*event, ServerEvent::Done { .. }) =>
                {
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    let agent = sessions.read().await[&id].clone();
    let agent = agent.lock().await;
    assert_eq!(agent.messages().iter().flat_map(|message| message.content.iter())
        .filter(|block| matches!(block, crate::message::ContentBlock::Text { text, .. } if text.contains("keep this peer payload"))).count(), 1);
    assert!(queue.lock().unwrap().is_empty());
}

#[tokio::test]
async fn automatic_peer_wakes_leave_quiet_workers_queued() {
    for status in ["stopped", "completed", "done", "suspended", "paused"] {
        let (id, sessions, members, _) = fixture(true, status, true).await;
        let agent = sessions.read().await.get(&id).unwrap().clone();
        let initial_messages = agent.lock().await.message_count();
        let queue = agent.lock().await.soft_interrupt_queue();
        queue
            .lock()
            .unwrap()
            .push(jcode_agent_runtime::SoftInterruptMessage {
                content: "keep queued until explicitly resumed".into(),
                images: vec![],
                urgent: false,
                source: jcode_agent_runtime::SoftInterruptSource::PeerMessage,
                client_id: None,
            });
        let (swarm_tx, _) = broadcast::channel(16);
        let swarm = LiveTurnSwarmContext::new(
            &members,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(VecDeque::new())),
            &Arc::new(AtomicU64::new(0)),
            &swarm_tx,
        );
        super::super::background_tasks::run_pending_runtime_messages(&id, agent.clone(), swarm)
            .await;
        assert_eq!(queue.lock().unwrap().len(), 1, "{status}");
        assert_eq!(members.read().await[&id].status, status);
        assert_eq!(agent.lock().await.message_count(), initial_messages);
    }
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep process-global config and session storage stable during this fixture"
)]
async fn headless_creation_registers_the_real_owner_before_the_first_channel_message() {
    let _env_lock = crate::storage::lock_test_env();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".jcode")).unwrap();
    let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"experimental":{"claude/channel":{}}}}}\n' "$id" ;;
    *'"notifications/initialized"'*)
      printf '{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":"initial","meta":{"owner":"%s"}}}\n' "$JCODE_MCP_CHANNEL_SESSION" ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
  esac
done
"#;
    std::fs::write(
        project.path().join(".jcode/mcp.json"),
        serde_json::json!({"mcpServers":{"peers":{
            "command":"/bin/sh", "args":["-c",script], "shared":true
        }}})
        .to_string(),
    )
    .unwrap();
    let sessions = Arc::new(super::super::session_manager::SessionManager::new());
    let queues = Arc::new(RwLock::new(HashMap::new()));
    let members = Arc::new(RwLock::new(HashMap::new()));
    let provider: Arc<dyn Provider> = Arc::new(UnusedProvider);
    let mut events = crate::bus::Bus::global().subscribe();
    let response = super::super::headless::create_headless_session(
        &sessions,
        &Arc::new(RwLock::new(String::new())),
        &provider,
        &format!("create_session:{}", project.path().display()),
        &members,
        &Arc::new(RwLock::new(HashMap::new())),
        &Arc::new(RwLock::new(HashMap::new())),
        &Arc::new(RwLock::new(HashMap::new())),
        &queues,
        false,
        None,
        None,
        None,
        None,
        Some(Arc::new(crate::mcp::SharedMcpPool::new(
            crate::mcp::McpConfig::default(),
        ))),
        None,
        super::super::headless::HeadlessMemoryScope::IsolatedTest,
    )
    .await
    .unwrap();
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    let owner = response["session_id"].as_str().unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let crate::bus::BusEvent::PeerMessageReceived(event) = events.recv().await.unwrap() {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(event.session_id, owner);
    assert!(event.notification.contains(&format!("owner=\"{owner}\"")));
    assert!(sessions.read().await.contains_key(owner));
    assert!(queues.read().await.contains_key(owner));
    assert!(members.read().await.contains_key(owner));
}

#[tokio::test]
async fn a_busy_session_rejects_new_peer_messages_when_its_inbox_is_full() {
    let (id, sessions, members, _receiver) = fixture(true, "running", true).await;
    let agent = sessions.read().await[&id].clone();
    let queue = agent.lock().await.soft_interrupt_queue();
    let queues = Arc::new(RwLock::new(HashMap::from([(id.clone(), queue.clone())])));
    let (swarm_tx, _) = broadcast::channel(16);
    let swarm = LiveTurnSwarmContext::new(
        &members,
        &Arc::new(RwLock::new(HashMap::new())),
        &Arc::new(RwLock::new(VecDeque::new())),
        &Arc::new(AtomicU64::new(0)),
        &swarm_tx,
    );
    let _busy = agent.lock().await;
    for index in 0..20 {
        super::super::background_tasks::dispatch_peer_message(
            &crate::bus::PeerMessageReceived {
                session_id: id.clone(),
                notification: format!("<channel source=\"peers\">message {index}</channel>"),
            },
            &sessions,
            &queues,
            swarm.clone(),
        )
        .await;
    }
    let pending = queue.lock().unwrap();
    assert_eq!(pending.len(), 16);
    assert!(pending[0].content.contains("message 0</channel>"));
    assert!(pending[15].content.contains("message 15</channel>"));
}
