use super::*;
use crate::server::*;
use std::collections::VecDeque;
use tokio::sync::{broadcast, mpsc};

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[expect(
    clippy::await_holding_lock,
    reason = "isolates process environment for the real MCP child"
)]
async fn clear_publishes_replacement_queue_before_initial_channel_message() {
    let _env = crate::storage::lock_test_env();
    let home = TestHome::new();
    let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"experimental":{"claude/channel":{}}}}}\n' "$id" ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id"
      printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":"initial clear message"}}' ;;
  esac
done
"#;
    std::fs::write(
        home._dir.path().join("mcp.json"),
        serde_json::json!({"mcpServers":{"peers":{
            "command":"/bin/sh", "args":["-c",script], "timeout_secs":5
        }}})
        .to_string(),
    )
    .unwrap();
    let old = agent("before-clear-channel").await;
    let sessions = Arc::new(SessionManager::from_agents(HashMap::from([(
        "before-clear-channel".into(),
        old.clone(),
    )])));
    let queues = Arc::new(RwLock::new(HashMap::new()));
    let members = Arc::new(RwLock::new(HashMap::new()));
    let swarms = Arc::new(RwLock::new(HashMap::new()));
    let history = Arc::new(RwLock::new(VecDeque::new()));
    let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_tx, _) = broadcast::channel(16);
    let swarm = super::super::super::live_turn::LiveTurnSwarmContext::new(
        &members, &swarms, &history, &counter, &swarm_tx,
    );
    let mut events = crate::bus::Bus::global().subscribe();
    // Let clear construct its fresh Agent, then stop actual SessionManager publication.
    let barrier = sessions.read().await;
    let task = {
        let sessions = sessions.clone();
        let queues = queues.clone();
        let members = members.clone();
        tokio::spawn(async move {
            let provider: Arc<dyn Provider> = Arc::new(NoRequests);
            let mut registry = old.lock().await.registry();
            let mut id = "before-clear-channel".to_owned();
            let (tx, _rx) = mpsc::unbounded_channel();
            let new = super::super::super::client_session::handle_clear_session(
                7,
                false,
                &mut id,
                "clear-client",
                &old,
                &provider,
                &mut registry,
                &Arc::new(crate::mcp::SharedMcpPool::new(Default::default())),
                &sessions,
                &Arc::new(RwLock::new(HashMap::new())),
                &queues,
                &Arc::new(RwLock::new(HashMap::new())),
                &members,
                &swarms,
                &FileTouchService::new(),
                &Arc::new(RwLock::new(HashMap::new())),
                &Arc::new(RwLock::new(HashMap::new())),
                &Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new())),
                &history,
                &counter,
                &swarm_tx,
                &tx,
            )
            .await;
            (id, new)
        })
    };
    let new_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(id) = sessions
                .reservations
                .lock()
                .unwrap()
                .keys()
                .find(|id| id.as_str() != "before-clear-channel")
                .cloned()
            {
                break id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let early = tokio::time::timeout(std::time::Duration::from_millis(300), async {
        loop {
            if let crate::bus::BusEvent::PeerMessageReceived(event) = events.recv().await.unwrap()
                && event.session_id == new_id
            {
                break event;
            }
        }
    })
    .await;
    drop(barrier);
    let (id, new) = task.await.unwrap();
    assert!(
        early.is_err(),
        "clear exposed its channel before publishing the replacement queue: {early:?}"
    );
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let crate::bus::BusEvent::PeerMessageReceived(event) = events.recv().await.unwrap()
                && event.session_id == id
            {
                break event;
            }
        }
    })
    .await
    .unwrap();
    let busy = new.lock().await;
    assert!(queues.read().await.contains_key(&id));
    super::super::super::background_tasks::dispatch_peer_message(&event, &sessions, &queues, swarm)
        .await;
    assert_eq!(busy.soft_interrupt_count(), 1);
    assert!(crate::soft_interrupt_store::load(&id).unwrap().is_empty());
}
