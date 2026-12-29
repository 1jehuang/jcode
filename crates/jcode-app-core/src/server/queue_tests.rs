#![cfg_attr(test, allow(clippy::await_holding_lock))]

use super::client_actions::{NotifySessionContext, handle_notify_session};
use super::{
    ClientConnectionInfo, SessionInterruptQueues, SwarmMember, queue_soft_interrupt_for_session,
    register_session_interrupt_queue,
};
use crate::agent::Agent;
use crate::message::{Message, ToolDefinition};
use crate::protocol::ServerEvent;
use crate::provider::{EventStream, Provider};
use crate::tool::Registry;
use anyhow::Result;
use async_trait::async_trait;
use jcode_agent_runtime::SoftInterruptSource;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, mpsc};

fn unwrap_test_turn_event(mut event: ServerEvent) -> ServerEvent {
    while let ServerEvent::TurnEvent { event: inner, .. } = event {
        event = *inner;
    }
    event
}

#[allow(clippy::type_complexity)]
fn empty_swarm_status_state() -> (
    Arc<RwLock<HashMap<String, std::collections::HashSet<String>>>>,
    Arc<RwLock<std::collections::VecDeque<crate::server::SwarmEvent>>>,
    Arc<std::sync::atomic::AtomicU64>,
    tokio::sync::broadcast::Sender<crate::server::SwarmEvent>,
) {
    let (swarm_event_tx, _) = tokio::sync::broadcast::channel(16);
    (
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(std::collections::VecDeque::new())),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        swarm_event_tx,
    )
}

struct TestProvider;

#[async_trait]
impl Provider for TestProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        Err(anyhow::anyhow!(
            "test provider complete should not be called in queue tests"
        ))
    }

    fn name(&self) -> &str {
        "test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(TestProvider)
    }
}

async fn test_agent() -> Arc<Mutex<Agent>> {
    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let registry = Registry::new(provider.clone()).await;
    Arc::new(Mutex::new(Agent::new(provider, registry)))
}

#[tokio::test]
async fn queue_soft_interrupt_for_session_uses_registered_queue_when_agent_busy() {
    let agent = test_agent().await;
    let session_id = {
        let guard = agent.lock().await;
        guard.session_id().to_string()
    };
    let queue = {
        let guard = agent.lock().await;
        guard.soft_interrupt_queue()
    };
    let queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    register_session_interrupt_queue(&queues, &session_id, queue.clone()).await;
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.clone(), agent.clone())]),
    ));

    let _busy_guard = agent.lock().await;
    let queued = queue_soft_interrupt_for_session(
        &session_id,
        "queued while busy".to_string(),
        false,
        SoftInterruptSource::User,
        &queues,
        &sessions,
    )
    .await;

    assert!(
        queued,
        "interrupt should queue even while agent lock is held"
    );
    let pending = queue.lock().expect("queue lock");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].content, "queued while busy");
    assert!(!pending[0].urgent);
    assert_eq!(pending[0].source, SoftInterruptSource::User);
}

#[tokio::test]
async fn queue_soft_interrupt_for_session_registers_queue_on_fallback_lookup() {
    let agent = test_agent().await;
    let session_id = {
        let guard = agent.lock().await;
        guard.session_id().to_string()
    };
    let queue = {
        let guard = agent.lock().await;
        guard.soft_interrupt_queue()
    };
    let queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.clone(), agent.clone())]),
    ));

    let queued = queue_soft_interrupt_for_session(
        &session_id,
        "fallback lookup".to_string(),
        true,
        SoftInterruptSource::System,
        &queues,
        &sessions,
    )
    .await;

    assert!(queued, "interrupt should queue via session fallback");
    assert!(
        queues.read().await.contains_key(&session_id),
        "fallback should cache the session queue for later busy sends"
    );
    let pending = queue.lock().expect("queue lock");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].content, "fallback lookup");
    assert!(pending[0].urgent);
    assert_eq!(pending[0].source, SoftInterruptSource::System);
}

#[tokio::test]
async fn queue_soft_interrupt_for_session_persists_when_live_queue_is_unavailable() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let agent = test_agent().await;
    let session_id = {
        let guard = agent.lock().await;
        guard.session_id().to_string()
    };
    crate::session::Session::create_with_id(session_id.clone(), None, None)
        .save_prepared()
        .expect("save session snapshot");

    let queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));

    let queued = queue_soft_interrupt_for_session(
        &session_id,
        "persist while reloading".to_string(),
        false,
        SoftInterruptSource::BackgroundTask,
        &queues,
        &sessions,
    )
    .await;

    assert!(
        queued,
        "interrupt should persist when live queue is unavailable"
    );

    let persisted =
        crate::soft_interrupt_store::load(&session_id).expect("load persisted interrupts");
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].content, "persist while reloading");
    assert_eq!(persisted[0].source, SoftInterruptSource::BackgroundTask);

    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let registry = Registry::new(provider.clone()).await;
    let mut restored = Agent::new(provider, registry);
    restored
        .restore_session(&session_id)
        .expect("restore session should rehydrate interrupts");
    assert_eq!(restored.soft_interrupt_count(), 1);
    assert!(
        crate::soft_interrupt_store::load(&session_id)
            .expect("load persisted interrupts after restore")
            .is_empty()
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[tokio::test]
async fn file_activity_notices_fold_into_the_pending_one_until_delivered() {
    use crate::server::file_activity::{FileActivityEntry, deliver_file_activity_notice};

    let agent = test_agent().await;
    let (session_id, queue) = {
        let guard = agent.lock().await;
        (guard.session_id().to_string(), guard.soft_interrupt_queue())
    };
    let queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    register_session_interrupt_queue(&queues, &session_id, queue.clone()).await;
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.clone(), agent.clone())]),
    ));
    let entry = |agent: &str, path: &str| FileActivityEntry {
        agent: agent.to_string(),
        operation: "edited".to_string(),
        previously: false,
        path: path.to_string(),
        added: 2,
        removed: 1,
        edits: 1,
        lines: None,
        overlap: false,
        intent: None,
    };
    let mut pending = HashMap::new();
    for (agent, path) in [("moss", "a.rs"), ("moss", "a.rs"), ("fox", "b.rs")] {
        deliver_file_activity_notice(
            &session_id,
            entry(agent, path),
            &mut pending,
            &queues,
            &sessions,
        )
        .await;
    }
    {
        let queued = queue.lock().expect("queue lock");
        assert_eq!(queued.len(), 1, "a burst of edits is one model message");
        assert_eq!(
            queued[0].content,
            "moss edited a.rs +4-2 x2\n\
             fox edited b.rs +2-1"
        );
        assert_eq!(queued[0].source, SoftInterruptSource::FileActivity);
    }

    // Once the agent has taken the notice, the next edit starts a new one.
    queue.lock().expect("queue lock").clear();
    deliver_file_activity_notice(
        &session_id,
        entry("moss", "a.rs"),
        &mut pending,
        &queues,
        &sessions,
    )
    .await;
    {
        let queued = queue.lock().expect("queue lock");
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].content, "moss edited a.rs +2-1");
    }
    assert_eq!(pending.len(), 1);

    // A session that went away no longer holds an entry in the pending map.
    queues.write().await.clear();
    deliver_file_activity_notice(
        "session_gone",
        entry("moss", "a.rs"),
        &mut pending,
        &queues,
        &sessions,
    )
    .await;
    assert!(pending.is_empty(), "stale pending notices are pruned");
}

#[tokio::test]
async fn poisoned_queue_falls_back_to_disk_and_reports_persisted_only() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let session_id = "poisoned-queue-test".to_string();
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::<String, Arc<Mutex<Agent>>>::new(),
    ));
    let queue: jcode_agent_runtime::SoftInterruptQueue =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::from([(
        session_id.clone(),
        queue.clone(),
    )])));

    // Poison the queue lock: a panic under the lock must not make a dropped
    // message report as Delivered.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = queue.lock().expect("queue lock");
        panic!("poison the queue lock");
    }));
    assert!(queue.is_poisoned());

    crate::session::Session::create_with_id(
        session_id.clone(),
        None,
        Some("Poisoned queue".to_string()),
    )
    .save_prepared()
    .expect("save session snapshot");

    let outcome = super::state::queue_soft_interrupt_with_images_for_session(
        &session_id,
        "poison-test message".to_string(),
        Vec::new(),
        false,
        jcode_agent_runtime::SoftInterruptSource::System,
        &queues,
        &sessions,
    )
    .await;

    assert!(matches!(outcome, super::state::QueueOutcome::PersistedOnly));
    let persisted =
        crate::soft_interrupt_store::load(&session_id).expect("load persisted interrupts");
    assert_eq!(persisted.len(), 1);
    assert!(persisted[0].content.contains("poison-test message"));

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[tokio::test]
async fn notify_session_persists_but_reports_error_for_dead_session() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    // A session that exists on disk but has no live agent, client, or swarm
    // attachment: exactly what a dead coordinator session looks like.
    let session_id = "dead-session-notify-test".to_string();
    crate::session::Session::create_with_id(
        session_id.clone(),
        None,
        Some("Dead session".to_string()),
    )
    .save_prepared()
    .expect("save session snapshot");

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::<String, Arc<Mutex<Agent>>>::new(),
    ));
    let soft_interrupt_queues = Arc::new(RwLock::new(HashMap::new()));
    let client_connections = Arc::new(RwLock::new(HashMap::<String, ClientConnectionInfo>::new()));
    let swarm_members = Arc::new(RwLock::new(HashMap::<String, SwarmMember>::new()));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let (swarms_by_id, event_history, event_counter, swarm_event_tx) = empty_swarm_status_state();
    handle_notify_session(
        89,
        session_id.clone(),
        "[Scheduled task]\nTask: Recover dropped watch".to_string(),
        NotifySessionContext {
            sessions: &sessions,
            soft_interrupt_queues: &soft_interrupt_queues,
            client_connections: &client_connections,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            event_history: &event_history,
            event_counter: &event_counter,
            swarm_event_tx: &swarm_event_tx,
            client_event_tx: &client_event_tx,
        },
    )
    .await;

    // Not delivered: the runner needs the Error so it falls back to a
    // headless resume instead of believing the task reached a live session.
    let client_events: Vec<_> = std::iter::from_fn(|| client_event_rx.try_recv().ok())
        .map(unwrap_test_turn_event)
        .collect();
    let error = client_events
        .iter()
        .find_map(|event| match event {
            ServerEvent::Error { id, message, .. } if *id == 89 => Some(message.clone()),
            _ => None,
        })
        .expect("dead session should answer Error so the runner resumes headlessly");
    assert!(error.contains("is not currently live"));
    assert!(
        error.contains("saved for when it reconnects or resumes"),
        "persisted-only must not claim the save failed: {error}"
    );
    assert!(!error.contains("could not be persisted"));

    // The persisted copy remains on disk as the reconnect backstop.
    let persisted =
        crate::soft_interrupt_store::load(&session_id).expect("load persisted interrupts");
    assert_eq!(persisted.len(), 1);
    assert!(persisted[0].content.contains("Task: Recover dropped watch"));
    assert_eq!(persisted[0].source, SoftInterruptSource::System);

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}
