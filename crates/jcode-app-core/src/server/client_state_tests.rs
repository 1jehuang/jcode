use super::{handle_get_history, handle_get_model_catalog, session_activity_snapshot};
use crate::agent::Agent;
use crate::message::{Message, ToolDefinition};
use crate::provider::{EventStream, Provider};
use crate::server::ClientConnectionInfo;
use crate::tool::Registry;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use std::io::BufRead as _;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, RwLock, mpsc};

struct MockProvider(Option<&'static str>);

#[tokio::test]
async fn resume_todos_arrive_before_backpressured_large_history() {
    let _env = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().unwrap();
    let previous_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());
    let session_id = "session_early_todo_backpressure";
    let item: crate::todo::TodoItem = serde_json::from_value(serde_json::json!({
        "id": "resume", "content": "Authoritative remote plan", "status": "in_progress", "priority": "high"
    })).unwrap();
    crate::todo::save_todos(session_id, &[item]).unwrap();
    let (stream, peer) = crate::transport::stream_pair().unwrap();
    let (_, write) = stream.into_split();
    let writer = Arc::new(Mutex::new(write));
    let started = Instant::now();
    let transfer = tokio::spawn(async move {
        super::send_resume_todos(session_id, &writer).await.unwrap();
        // An unread transcript cannot fit in the socket, reproducing the
        // original head-of-line blocking without any model or cloud traffic.
        tokio::io::AsyncWriteExt::write_all(&mut *writer.lock().await, &vec![b'x'; 14_000_000])
            .await
    });
    let mut reader = tokio::io::BufReader::new(peer);
    let mut line = String::new();
    tokio::time::timeout(
        Duration::from_secs(1),
        tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line),
    )
    .await
    .expect("todos must not wait for history transfer")
    .unwrap();
    let elapsed = started.elapsed();
    let event: crate::protocol::ServerEvent = serde_json::from_str(&line).unwrap();
    assert!(
        matches!(event, crate::protocol::ServerEvent::Todos { session_id: id, payload, .. }
        if id == session_id && payload.contains("Authoritative remote plan"))
    );
    assert!(
        !transfer.is_finished(),
        "large transcript should still be blocked while todos are usable"
    );
    eprintln!("authoritative todo arrival with 14 MB History blocked: {elapsed:?}");
    transfer.abort();
    let _ = transfer.await;
    match previous_home {
        Some(home) => crate::env::set_var("JCODE_HOME", home),
        None => crate::env::remove_var("JCODE_HOME"),
    }
}

#[derive(Clone)]
struct StaticDiscoveryProvider(Arc<std::sync::atomic::AtomicBool>);

#[async_trait]
impl Provider for StaticDiscoveryProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("not used")
    }
    fn name(&self) -> &str {
        "static-discovery-regression"
    }
    fn model(&self) -> String {
        "static-fallback".into()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn available_models_display(&self) -> Vec<String> {
        let mut models = vec![self.model()];
        if self.0.load(std::sync::atomic::Ordering::SeqCst) {
            models.push("newly-published-model".into());
        }
        models
    }
    async fn prefetch_models(&self) -> Result<()> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn model_prefetch_discovers_new_models_despite_static_fallback_names() {
    let _guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let provider: Arc<dyn Provider> = Arc::new(StaticDiscoveryProvider(Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            )));
            let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), Registry::empty())));
            assert!(!provider.model_capabilities_need_refresh());
            assert_eq!(provider.available_models_display(), vec!["static-fallback"]);
            let mut events = crate::bus::Bus::global().subscribe();
            super::spawn_model_prefetch_update(provider.clone(), agent.clone());
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if matches!(
                        events.recv().await.unwrap(),
                        crate::bus::BusEvent::ModelsUpdated
                    ) && provider.available_models_display().len() == 2
                    {
                        break;
                    }
                }
            })
            .await
            .expect("static fallback names must not suppress discovery or publication");
            let event =
                crate::server::provider_control::available_models_updated_event(&agent).await;
            let crate::protocol::ServerEvent::AvailableModelsUpdated {
                available_models, ..
            } = event
            else {
                panic!("expected picker catalog update")
            };
            assert!(
                available_models
                    .iter()
                    .any(|model| model == "newly-published-model")
            );
        });
}

#[derive(Clone)]
struct CapabilityRefreshProvider {
    refreshed: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl Provider for CapabilityRefreshProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("not used")
    }

    fn name(&self) -> &str {
        "capability-refresh-regression"
    }
    fn model(&self) -> String {
        "known-model".into()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn available_models_display(&self) -> Vec<String> {
        vec![self.model()]
    }
    fn model_capabilities_need_refresh(&self) -> bool {
        !self.refreshed.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn prefetch_models(&self) -> Result<()> {
        self.refreshed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn available_service_tiers(&self) -> Vec<&'static str> {
        if self.model_capabilities_need_refresh() {
            Vec::new()
        } else {
            vec!["priority", "flex"]
        }
    }
}

#[test]
fn model_prefetch_hydrates_capabilities_with_existing_model_names() {
    let _guard = crate::storage::lock_test_env();
    // Serialize process-wide environment outside the asynchronous runtime.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(async {
            let temp_home = tempfile::TempDir::new().unwrap();
            let prev_home = jcode_env::var_os("JCODE_HOME");
            crate::env::set_var("JCODE_HOME", temp_home.path());
            let provider: Arc<dyn Provider> = Arc::new(CapabilityRefreshProvider {
                refreshed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            });
            let session_id = "capability-refresh-session";
            let session = crate::session::Session::create_with_id(session_id.into(), None, None);
            let agent = Arc::new(Mutex::new(Agent::new_with_session(
                provider.clone(),
                Registry::empty(),
                session,
                None,
            )));
            assert!(!provider.available_models_display().is_empty());
            assert!(provider.available_service_tiers().is_empty());
            let mut events = crate::bus::Bus::global().subscribe();
            super::spawn_model_prefetch_update(provider.clone(), agent.clone());
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if matches!(
                        events.recv().await.unwrap(),
                        crate::bus::BusEvent::ModelsUpdated
                    ) && !provider.model_capabilities_need_refresh()
                    {
                        break;
                    }
                }
            })
            .await
            .expect("capability-only hydration must publish a catalog update");
            assert_eq!(provider.available_models_display(), vec!["known-model"]);
            assert_eq!(provider.available_service_tiers(), vec!["priority", "flex"]);

            let (stream, mut peer) = crate::transport::stream_pair().unwrap();
            let (_, writer) = stream.into_split();
            let writer = Arc::new(Mutex::new(writer));
            handle_get_model_catalog(44, session_id, &agent, &provider, &writer)
                .await
                .unwrap();
            drop(writer);
            let mut bytes = Vec::new();
            peer.read_to_end(&mut bytes).await.unwrap();
            let event: crate::protocol::ServerEvent = serde_json::from_slice(&bytes).unwrap();
            let crate::protocol::ServerEvent::History {
                available_service_tiers,
                ..
            } = event
            else {
                panic!("expected history")
            };
            assert_eq!(
                available_service_tiers,
                Some(vec!["priority".into(), "flex".into()])
            );
            if let Some(home) = prev_home {
                crate::env::set_var("JCODE_HOME", home);
            } else {
                crate::env::remove_var("JCODE_HOME");
            }
        });
}

#[async_trait]
impl Provider for MockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        Err(anyhow::anyhow!(
            "mock provider complete should not be called in client_state tests"
        ))
    }

    fn name(&self) -> &str {
        "mock"
    }

    /// Deliberately different from `name()`: the provider class id and the
    /// profile label must not be interchangeable, or a fallback that reaches
    /// for `name()` where a display label belongs goes unnoticed (#1286).
    fn display_name(&self) -> String {
        "Mock Profile".to_string()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self(self.0))
    }

    fn model(&self) -> String {
        "mock-model".to_string()
    }

    fn available_service_tiers(&self) -> Vec<&'static str> {
        if self.0.is_some() {
            vec!["priority", "flex"]
        } else {
            Vec::new()
        }
    }

    fn service_tier(&self) -> Option<String> {
        self.0.map(str::to_string)
    }

    fn reasoning_effort(&self) -> Option<String> {
        Some("high".to_string())
    }

    fn oauth_account_label(&self) -> Option<String> {
        self.0.map(|_| "daemon-work".to_string())
    }
}

#[tokio::test]
async fn session_activity_snapshot_prefers_live_tool_name_for_target_session() {
    let now = Instant::now();
    let client_connections = Arc::new(RwLock::new(HashMap::from([
        (
            "conn-idle".to_string(),
            ClientConnectionInfo {
                client_id: "conn-idle".to_string(),
                session_id: "other-session".to_string(),
                client_instance_id: None,
                debug_client_id: None,
                connected_at: now,
                last_seen: now,
                is_processing: true,
                current_tool_name: Some("bash".to_string()),
                terminal_env: Vec::new(),
                disconnect_tx: mpsc::unbounded_channel().0,
            },
        ),
        (
            "conn-target".to_string(),
            ClientConnectionInfo {
                client_id: "conn-target".to_string(),
                session_id: "target-session".to_string(),
                client_instance_id: None,
                debug_client_id: None,
                connected_at: now,
                last_seen: now,
                is_processing: true,
                current_tool_name: Some("batch".to_string()),
                terminal_env: Vec::new(),
                disconnect_tx: mpsc::unbounded_channel().0,
            },
        ),
    ])));

    let snapshot = session_activity_snapshot(&client_connections, "target-session", false)
        .await
        .expect("activity snapshot");

    assert!(snapshot.is_processing);
    assert_eq!(snapshot.current_tool_name.as_deref(), Some("batch"));
}

#[tokio::test]
async fn session_activity_snapshot_uses_fallback_when_no_live_connection_is_marked_busy() {
    let client_connections = Arc::new(RwLock::new(HashMap::<String, ClientConnectionInfo>::new()));

    let snapshot = session_activity_snapshot(&client_connections, "target-session", true)
        .await
        .expect("fallback snapshot");

    assert!(snapshot.is_processing);
    assert_eq!(snapshot.current_tool_name, None);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "serialize test storage and intentionally keep Agent busy"
)]
async fn turn_identity_busy_history_bootstraps_active_turn_and_idle_watermark() {
    let _env_guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().unwrap();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());
    let session_id = "session_identity_busy_history";
    let provider: Arc<dyn Provider> = Arc::new(MockProvider(None));
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider.clone(),
        Registry::empty(),
        crate::session::Session::create_with_id(session_id.into(), None, None),
        None,
    )));
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.to_string(), agent.clone())]),
    ));
    let connections = Arc::new(RwLock::new(HashMap::new()));
    let count = Arc::new(RwLock::new(1));
    let (stream, mut peer) = crate::transport::stream_pair().unwrap();
    let (_, write_half) = stream.into_split();
    let writer = Arc::new(Mutex::new(write_half));
    let busy = agent.lock().await;
    let lease = busy.claim_server_turn().unwrap();
    let expected = lease.identity().clone();
    let request = || {
        handle_get_history(
            1,
            session_id,
            true,
            &agent,
            &provider,
            &sessions,
            &connections,
            &count,
            &writer,
            "test",
            "test",
            None,
            super::HistoryPayloadMode::Full,
            false,
            true,
            None,
        )
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), request())
        .await
        .unwrap()
        .unwrap();
    drop(lease);
    tokio::time::timeout(std::time::Duration::from_secs(2), request())
        .await
        .unwrap()
        .unwrap();
    drop(busy);
    drop(writer);
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    let events: Vec<crate::protocol::ServerEvent> = std::io::Cursor::new(bytes)
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(events.len(), 4);
    assert!(
        matches!(&events[0], crate::protocol::ServerEvent::TurnState { runtime_generation, turn_id: Some(id), latest_turn_id, .. }
        if runtime_generation == &expected.runtime_generation && *id == expected.turn_id && *latest_turn_id == expected.turn_id)
    );
    assert!(matches!(
        &events[1],
        crate::protocol::ServerEvent::History { .. }
    ));
    assert!(
        matches!(&events[2], crate::protocol::ServerEvent::TurnState { runtime_generation, turn_id: None, latest_turn_id, .. }
        if runtime_generation == &expected.runtime_generation && *latest_turn_id == expected.turn_id)
    );
    assert!(matches!(
        &events[3],
        crate::protocol::ServerEvent::History { .. }
    ));
    if let Some(home) = prev_home {
        crate::env::set_var("JCODE_HOME", home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[tokio::test]
async fn handle_get_history_falls_back_to_persisted_snapshot_when_agent_is_busy() {
    for tier in [Some("priority"), Some("flex"), None] {
        assert_history_service_tier_and_pdf_capability(tier, true, false, false).await;
    }
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "test serializes storage environment and deliberately holds the busy agent"
)]
async fn handle_get_history_busy_fresh_session_returns_empty_without_waiting() {
    let _env_guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().unwrap();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_fresh_busy_history";
    let session = crate::session::Session::create_with_id(session_id.into(), None, None);
    let provider: Arc<dyn Provider> = Arc::new(MockProvider(Some("priority")));
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider.clone(),
        Registry::empty(),
        session,
        None,
    )));
    let snapshot_path = crate::session::session_path(session_id).unwrap();
    assert!(
        !snapshot_path.exists(),
        "fresh empty sessions are not persisted"
    );
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.to_string(), agent.clone())]),
    ));
    let connections = Arc::new(RwLock::new(HashMap::new()));
    let count = Arc::new(RwLock::new(1));
    let (stream, mut peer) = crate::transport::stream_pair().unwrap();
    let (_reader, write_half) = stream.into_split();
    let writer = Arc::new(Mutex::new(write_half));
    let busy_guard = agent.lock().await;

    // Keep the mutex held throughout, representing either idle prefetch or a
    // real turn. Concurrent requests must not queue behind either lock owner.
    let request = |id, processing| {
        handle_get_history(
            id,
            session_id,
            processing,
            &agent,
            &provider,
            &sessions,
            &connections,
            &count,
            &writer,
            "test-server",
            "test",
            None,
            super::HistoryPayloadMode::Full,
            false,
            false,
            None,
        )
    };
    for processing in [false, true] {
        let results = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                request(1, processing),
                request(2, processing),
                request(3, processing)
            )
        })
        .await
        .expect("fresh history must not wait for busy agent");
        results.0.unwrap();
        results.1.unwrap();
        results.2.unwrap();
    }
    assert!(
        !snapshot_path.exists(),
        "fallback must not persist synthetic state"
    );

    // A nonexistent session is not the same as a registered, unsaved one.
    sessions.clear_for_test().await;
    assert!(request(4, false).await.is_err());
    // Publication captures the runtime observer from an idle Agent. Preserve
    // that invariant, then hold the Agent busy again for the corruption check.
    drop(busy_guard);
    sessions
        .register_new(session_id.into(), agent.clone())
        .await
        .unwrap();
    let busy_guard = agent.lock().await;
    // Corrupt snapshots must not silently become empty history either.
    std::fs::create_dir_all(snapshot_path.parent().unwrap()).unwrap();
    std::fs::write(&snapshot_path, b"not valid session json").unwrap();
    assert!(request(5, false).await.is_err());

    drop(busy_guard);
    drop(writer);
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    let events: Vec<crate::protocol::ServerEvent> = std::io::Cursor::new(bytes)
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(events.len(), 6);
    for (index, event) in events.into_iter().enumerate() {
        match event {
            crate::protocol::ServerEvent::History {
                session_id: returned_id,
                messages,
                images,
                provider_name,
                provider_model,
                provider_oauth_account_label,
                reasoning_effort,
                service_tier,
                available_service_tiers,
                activity,
                all_sessions,
                client_count,
                ..
            } => {
                assert_eq!(returned_id, session_id);
                assert!(messages.is_empty());
                assert!(images.is_empty());
                assert_eq!(provider_name.as_deref(), Some("Mock Profile"));
                assert_eq!(provider_model.as_deref(), Some("mock-model"));
                assert_eq!(provider_oauth_account_label.as_deref(), Some("daemon-work"));
                assert_eq!(reasoning_effort.as_deref(), Some("high"));
                assert_eq!(service_tier.as_deref(), Some("priority"));
                assert_eq!(
                    available_service_tiers,
                    Some(vec!["priority".to_string(), "flex".to_string()])
                );
                assert_eq!(
                    activity.is_some_and(|activity| activity.is_processing),
                    index >= 3
                );
                assert_eq!(all_sessions, vec![session_id.to_string()]);
                assert_eq!(client_count, Some(1));
            }
            other => panic!("expected history, got {other:?}"),
        }
    }
    if let Some(home) = prev_home {
        crate::env::set_var("JCODE_HOME", home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[tokio::test]
async fn pdf_panels_history_capability_covers_live_and_persisted_paths() {
    for busy in [false, true] {
        for supports_pdf_panels in [false, true] {
            assert_history_service_tier_and_pdf_capability(None, busy, supports_pdf_panels, false)
                .await;
        }
    }
}

#[tokio::test]
async fn handle_get_history_uses_live_snapshot_when_agent_is_available() {
    assert_history_service_tier_and_pdf_capability(None, false, false, false).await;
}

#[tokio::test]
async fn history_guard_survives_racing_turn_and_is_released_before_write() {
    assert_history_service_tier_and_pdf_capability(None, false, false, true).await;
}

#[expect(
    clippy::await_holding_lock,
    reason = "test intentionally keeps the agent busy lock held to exercise persisted-history fallback"
)]
async fn assert_history_service_tier_and_pdf_capability(
    tier: Option<&'static str>,
    busy: bool,
    supports_pdf_panels: bool,
    racing_turn: bool,
) {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_busy_history_fallback";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("busy fallback".to_string()),
    );
    session.model = Some("mock-model".to_string());
    session.append_stored_message(crate::session::StoredMessage {
        id: "msg-busy-fallback".to_string(),
        role: crate::message::Role::User,
        content: vec![crate::message::ContentBlock::Text {
            text: "persisted fallback history".to_string(),
            cache_control: None,
        }]
        .into(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    });
    session.save().expect("save session");

    let pdf_path = temp_home.path().join("report.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\n%%EOF").unwrap();
    let original_panel =
        crate::side_panel::load_file(session_id, "report", Some("Report"), &pdf_path, true)
            .unwrap();

    let provider: Arc<dyn Provider> = Arc::new(MockProvider(tier));
    let registry = Registry::empty();
    let mut live_session = session.clone();
    live_session.title = Some("live agent".to_string());
    live_session.messages[0].content = vec![crate::message::ContentBlock::Text {
        text: "live unsaved history".to_string(),
        cache_control: None,
    }]
    .into();
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider.clone(),
        registry,
        live_session,
        None,
    )));
    // Agent construction persists its session. Force a full snapshot of the
    // older transcript rather than a metadata-only journal update.
    session.replace_messages(session.messages.clone());
    session.save().expect("restore persisted history snapshot");
    let busy_guard = if busy { Some(agent.lock().await) } else { None };

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.to_string(), Arc::clone(&agent))]),
    ));
    let client_connections = Arc::new(RwLock::new(HashMap::<String, ClientConnectionInfo>::new()));
    let client_count = Arc::new(RwLock::new(1usize));

    let (stream_a, mut stream_b) = crate::transport::stream_pair().expect("stream pair");
    let (_reader_a, writer_a) = stream_a.into_split();
    let writer = Arc::new(Mutex::new(writer_a));

    if racing_turn {
        // Reproduce the exact decision/preparation boundary without scheduler
        // timing: a turn queues after the successful nonblocking acquisition.
        let history_guard = agent.try_lock().expect("idle agent fast path");
        let turn = agent.lock();
        tokio::pin!(turn);
        assert!(futures::poll!(&mut turn).is_pending());

        // Socket backpressure lets us inspect the lock lifetime after snapshot
        // preparation, while the history request is still in flight.
        let writer_guard = writer.lock().await;
        let history = super::send_history_with_guard(
            42,
            session_id,
            history_guard,
            &sessions,
            &client_count,
            &writer,
            "server-name",
            "🔥",
            None,
            None,
            super::HistoryPayloadMode::Full,
            true,
            supports_pdf_panels,
            false,
            None,
        );
        tokio::pin!(history);
        assert!(futures::poll!(&mut history).is_pending());
        let turn_guard = match futures::poll!(&mut turn) {
            std::task::Poll::Ready(guard) => guard,
            std::task::Poll::Pending => panic!("snapshot must release agent before socket write"),
        };
        drop(writer_guard);
        tokio::time::timeout(std::time::Duration::from_secs(2), &mut history)
            .await
            .expect("history must not reacquire the racing turn's lock")
            .expect("write live history");
        drop(turn_guard);
    } else {
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            handle_get_history(
                42,
                session_id,
                busy,
                &agent,
                &provider,
                &sessions,
                &client_connections,
                &client_count,
                &writer,
                "server-name",
                "🔥",
                None,
                super::HistoryPayloadMode::Full,
                supports_pdf_panels,
                false,
                None,
            ),
        )
        .await
        .expect("history must complete without waiting for the held turn lock")
        .expect("history should be written");
    }

    drop(busy_guard);
    drop(writer);

    let mut bytes = Vec::new();
    stream_b
        .read_to_end(&mut bytes)
        .await
        .expect("read history event bytes");
    let mut cursor = std::io::Cursor::new(bytes);
    let mut line = String::new();
    cursor.read_line(&mut line).expect("read first line");
    let event: crate::protocol::ServerEvent =
        serde_json::from_str(line.trim()).expect("decode history event");

    if !supports_pdf_panels {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum LegacyFormat {
            Markdown,
        }
        #[derive(serde::Deserialize)]
        struct LegacyPage {
            format: LegacyFormat,
        }
        #[derive(serde::Deserialize)]
        struct LegacySnapshot {
            pages: Vec<LegacyPage>,
        }
        #[derive(serde::Deserialize)]
        struct LegacyHistory {
            messages: Vec<serde_json::Value>,
            side_panel: LegacySnapshot,
        }
        let legacy: LegacyHistory = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(legacy.messages.len(), 1);
        assert!(matches!(
            legacy.side_panel.pages[0].format,
            LegacyFormat::Markdown
        ));
        assert!(!line.contains("pdf_data"));
    }

    match event {
        crate::protocol::ServerEvent::History {
            id,
            session_id: returned_session_id,
            messages,
            activity,
            service_tier,
            available_service_tiers,
            side_panel,
            provider_oauth_account_label,
            ..
        } => {
            assert_eq!(id, 42);
            assert_eq!(
                provider_oauth_account_label.as_deref(),
                tier.map(|_| "daemon-work")
            );
            assert_eq!(returned_session_id, session_id);
            assert_eq!(messages.len(), 1);
            assert_eq!(
                messages[0].content,
                if busy {
                    "persisted fallback history"
                } else {
                    "live unsaved history"
                }
            );
            assert_eq!(service_tier.as_deref(), tier);
            assert_eq!(
                available_service_tiers,
                Some(if tier.is_some() {
                    vec!["priority".to_string(), "flex".to_string()]
                } else {
                    Vec::new()
                })
            );
            assert_eq!(
                side_panel,
                super::super::client_writer::side_panel_for_client(
                    original_panel.clone(),
                    supports_pdf_panels,
                )
            );
            // Wire projection must not alter shared persisted PDF state.
            assert_eq!(
                crate::side_panel::snapshot_for_session(session_id).unwrap(),
                original_panel
            );
            if busy {
                let activity = activity.expect("fallback activity snapshot");
                assert!(activity.is_processing);
            }
        }
        other => panic!("expected history event, got {:?}", other),
    }

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[path = "client_state_tests/model_catalog.rs"]
mod model_catalog;

#[path = "client_state_tests/hosted_identity.rs"]
mod hosted_identity;

struct ReloadHistoryEnvGuard {
    prev_home: Option<std::ffi::OsString>,
    prev_runtime: Option<std::ffi::OsString>,
}

impl ReloadHistoryEnvGuard {
    fn new(home: &std::path::Path, runtime: &std::path::Path) -> Self {
        let prev_home = jcode_env::var_os("JCODE_HOME");
        let prev_runtime = jcode_env::var_os("JCODE_RUNTIME_DIR");
        crate::env::set_var("JCODE_HOME", home);
        crate::env::set_var("JCODE_RUNTIME_DIR", runtime);
        Self {
            prev_home,
            prev_runtime,
        }
    }
}

impl Drop for ReloadHistoryEnvGuard {
    fn drop(&mut self) {
        crate::server::clear_reload_marker();
        if let Some(prev_home) = self.prev_home.take() {
            crate::env::set_var("JCODE_HOME", prev_home);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
        if let Some(prev_runtime) = self.prev_runtime.take() {
            crate::env::set_var("JCODE_RUNTIME_DIR", prev_runtime);
        } else {
            crate::env::remove_var("JCODE_RUNTIME_DIR");
        }
    }
}

fn write_pending_user_session(
    session_id: &str,
    status: crate::session::SessionStatus,
) -> Result<()> {
    let mut session = crate::session::Session::create_with_id(session_id.to_string(), None, None);
    session.status = status;
    session.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "continue this after reload".to_string(),
            cache_control: None,
        }],
    );
    session.save()
}

#[test]
fn history_reload_does_not_resubmit_a_quota_rejected_prompt() -> Result<()> {
    use crate::session::{Session, SessionStatus};
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _guard = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let id = "session_quota_rejected";
    write_pending_user_session(id, SessionStatus::Active)?;
    crate::server::write_reload_state(
        "reload-after-quota",
        "test-hash",
        crate::server::ReloadPhase::SocketReady,
        Some(id.into()),
    );
    let mut session = Session::load(id)?;
    session.record_replay_display_message(
        "error",
        None,
        "selected serverless account has exhausted its usage quota",
    );
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(id, None).is_none());
    session.record_replay_display_message("system", None, crate::mobile_sync::AUTO_ACCOUNT_ENABLED);
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(id, None).is_none());
    session.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "A new, explicitly requested turn".into(),
            cache_control: None,
        }],
    );
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(id, None).is_some());
    Ok(())
}

#[test]
fn history_reload_respects_committed_quota_stop_after_tool_results() -> Result<()> {
    use crate::message::{ContentBlock, Message, Role};
    use crate::session::{Session, SessionStatus};
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _guard = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let id = "session_quota_after_tool";
    write_pending_user_session(id, SessionStatus::Active)?;
    crate::server::write_reload_state(
        "reload-after-tool",
        "test-hash",
        crate::server::ReloadPhase::SocketReady,
        Some(id.into()),
    );
    let mut session = Session::load(id)?;
    session.add_message(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "clock".into(),
            content: "08:14".into(),
            is_error: None,
        }],
    );
    session.record_replay_display_message("error", None, "unrelated diagnostic");
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(id, None).is_some());
    session.record_replay_display_message(
        "error",
        None,
        concat!(
            "turn failed (409 Conflict): turn execution or persistence failed: ",
            "hosted turn not replayable: selected serverless account has exhausted its usage quota"
        ),
    );
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(id, None).is_none());
    session.add_message(Role::User, Message::user("Keep going.").content);
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(id, None).is_some());
    Ok(())
}

#[test]
fn history_reload_recovery_infers_pending_active_user_turn_during_reload() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _guard = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let session_id = "session_history_reload_fallback";
    write_pending_user_session(session_id, crate::session::SessionStatus::Active)?;
    crate::server::write_reload_state(
        "reload-history-fallback",
        "test-hash",
        crate::server::ReloadPhase::SocketReady,
        Some(session_id.to_string()),
    );

    let snapshot = super::history_reload_recovery_snapshot(session_id, None);
    assert!(
        snapshot.is_some(),
        "pending user turn during reload should get recovery directive"
    );
    let Some(snapshot) = snapshot else {
        return Ok(());
    };

    assert!(
        snapshot
            .continuation_message
            .contains("interrupted by a server reload")
    );
    Ok(())
}

#[test]
fn history_reload_recovery_does_not_infer_pending_user_turn_without_reload_marker() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _guard = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let session_id = "session_history_no_reload_fallback";
    write_pending_user_session(session_id, crate::session::SessionStatus::Active)?;

    assert!(super::history_reload_recovery_snapshot(session_id, None).is_none());
    Ok(())
}

#[test]
fn history_reload_recovery_infers_pending_assistant_tool_during_reload() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _guard = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let session_id = "session_history_pending_bg";
    let mut session = crate::session::Session::create_with_id(session_id.into(), None, None);
    session.status = crate::session::SessionStatus::Active;
    session.add_message(
        crate::message::Role::Assistant,
        vec![crate::message::ContentBlock::ToolUse {
            id: "wait_1".into(),
            name: "bg".into(),
            input: serde_json::json!({"action": "wait", "max_wait_seconds": 400}),
            thought_signature: None,
        }],
    );
    session.save()?;
    assert!(super::history_reload_recovery_snapshot(session_id, None).is_none());
    crate::server::write_reload_state(
        "reload-pending-bg",
        "test-hash",
        crate::server::ReloadPhase::SocketReady,
        None,
    );
    assert!(super::history_reload_recovery_snapshot(session_id, None).is_some());
    Ok(())
}

#[test]
fn history_reload_recovery_does_not_mark_delivered_until_continuation_is_accepted() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _guard = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let session_id = "session_history_store_owned";
    super::super::reload_recovery::persist_intent(
        "reload-store-owned",
        session_id,
        super::super::reload_recovery::ReloadRecoveryRole::InterruptedPeer,
        crate::tool::selfdev::ReloadRecoveryDirective {
            reconnect_notice: Some("stored notice".to_string()),
            continuation_message: "stored continuation".to_string(),
        },
        "test store intent",
    )?;

    let Some(snapshot) = super::history_reload_recovery_snapshot(session_id, None) else {
        anyhow::bail!("server-owned recovery intent should be used");
    };
    assert_eq!(snapshot.continuation_message, "stored continuation");
    assert!(
        super::super::reload_recovery::has_pending_for_session(session_id),
        "building a History payload must not consume the intent; the client may disconnect before queuing it"
    );

    let Some(snapshot_again) = super::history_reload_recovery_snapshot(session_id, None) else {
        anyhow::bail!("pending server-owned recovery intent should be re-emitted until accepted");
    };
    assert_eq!(snapshot_again.continuation_message, "stored continuation");

    assert!(
        !super::super::reload_recovery::mark_delivered_if_matching_continuation(
            session_id,
            "different continuation",
            "unit_test_mismatch",
        )?,
        "mismatched reminders must not consume a pending reload recovery intent"
    );
    assert!(super::super::reload_recovery::has_pending_for_session(
        session_id
    ));

    assert!(
        super::super::reload_recovery::mark_delivered_if_matching_continuation(
            session_id,
            "stored continuation",
            "unit_test_accept",
        )?,
        "matching accepted continuation should mark the recovery intent delivered"
    );
    assert!(
        !super::super::reload_recovery::has_pending_for_session(session_id),
        "accepted continuation should consume the durable pending intent"
    );
    // Leftover initiating context and interrupted-session evidence must not
    // recreate a continuation that the durable store says was consumed.
    crate::tool::selfdev::ReloadContext {
        task_context: Some("finish reload task".to_string()),
        version_before: "before".to_string(),
        version_after: "after".to_string(),
        session_id: session_id.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    }
    .save()?;
    assert!(
        super::history_reload_recovery_snapshot(session_id, Some(true)).is_none(),
        "delivered intent must override leftover context and interruption evidence"
    );
    assert!(
        super::history_reload_recovery_snapshot(session_id, None).is_none(),
        "delivered server-owned recovery intent should no longer be emitted"
    );
    super::super::reload_recovery::persist_intent(
        "reload-next",
        session_id,
        super::super::reload_recovery::ReloadRecoveryRole::Initiator,
        crate::tool::selfdev::ReloadRecoveryDirective {
            reconnect_notice: None,
            continuation_message: "new reload continuation".to_string(),
        },
        "next reload",
    )?;
    assert_eq!(
        super::history_reload_recovery_snapshot(session_id, None)
            .unwrap()
            .continuation_message,
        "new reload continuation"
    );
    Ok(())
}

#[path = "client_state_tests/history_delta.rs"]
mod history_delta;

/// Mirrors an OpenAI-compatible provider where switching is off but
/// `extra_body` injects a fixed effort: `reasoning_effort()` is None while
/// `effective_reasoning_effort()` reports the injected value.
struct ExtraBodyEffortMockProvider;

#[async_trait]
impl Provider for ExtraBodyEffortMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        Err(anyhow::anyhow!("complete must not be called here"))
    }

    fn name(&self) -> &str {
        "mock-extra-body"
    }

    fn display_name(&self) -> String {
        "Mock Extra Body".to_string()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }

    fn model(&self) -> String {
        "glm-5-2-nvfp4".to_string()
    }

    fn reasoning_effort(&self) -> Option<String> {
        None
    }

    fn effective_reasoning_effort(&self) -> Option<String> {
        Some("high".to_string())
    }
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "test serializes storage environment across awaits"
)]
async fn history_and_model_catalog_surface_extra_body_effort() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_extra_body_effort";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("extra body effort".to_string()),
    );
    session.save().expect("save session");

    let provider: Arc<dyn Provider> = Arc::new(ExtraBodyEffortMockProvider);
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider.clone(),
        Registry::empty(),
        session.clone(),
        None,
    )));

    let (stream_a, mut stream_b) = crate::transport::stream_pair().expect("stream pair");
    let (_reader_a, writer_a) = stream_a.into_split();
    let writer = Arc::new(Mutex::new(writer_a));

    handle_get_model_catalog(7, session_id, &agent, &provider, &writer)
        .await
        .expect("model catalog should write history event");

    drop(writer);

    let mut bytes = Vec::new();
    stream_b
        .read_to_end(&mut bytes)
        .await
        .expect("read model catalog event bytes");
    let mut cursor = std::io::Cursor::new(bytes);
    let mut line = String::new();
    cursor.read_line(&mut line).expect("read first line");
    let event: crate::protocol::ServerEvent =
        serde_json::from_str(line.trim()).expect("decode model catalog event");

    match event {
        crate::protocol::ServerEvent::History {
            reasoning_effort, ..
        } => {
            // Remote clients must see the effort actually being sent, not
            // the switchable-state None.
            assert_eq!(
                reasoning_effort.as_deref(),
                Some("high"),
                "History event must surface extra_body-injected effort"
            );
        }
        other => panic!("expected history event, got {:?}", other),
    }

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "test serializes storage environment across awaits"
)]
async fn history_guarded_path_surfaces_extra_body_effort() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_extra_body_effort_guarded";
    let session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("extra body effort guarded".to_string()),
    );

    let provider: Arc<dyn Provider> = Arc::new(ExtraBodyEffortMockProvider);
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider.clone(),
        Registry::empty(),
        session.clone(),
        None,
    )));

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.to_string(), agent.clone())]),
    ));
    let client_count = Arc::new(RwLock::new(1usize));

    let (stream_a, mut stream_b) = crate::transport::stream_pair().expect("stream pair");
    let (_reader_a, writer_a) = stream_a.into_split();
    let writer = Arc::new(Mutex::new(writer_a));

    let agent_guard = agent.lock().await;
    super::send_history_with_guard(
        11,
        session_id,
        agent_guard,
        &sessions,
        &client_count,
        &writer,
        "server-name",
        "🔥",
        None,
        None,
        super::HistoryPayloadMode::Full,
        true,
        false,
        false,
        None,
    )
    .await
    .expect("guarded history should write event");

    drop(writer);

    let mut bytes = Vec::new();
    stream_b
        .read_to_end(&mut bytes)
        .await
        .expect("read history event bytes");
    let mut cursor = std::io::Cursor::new(bytes);
    let mut line = String::new();
    cursor.read_line(&mut line).expect("read first line");
    let event: crate::protocol::ServerEvent =
        serde_json::from_str(line.trim()).expect("decode history event");
    match event {
        crate::protocol::ServerEvent::History {
            reasoning_effort, ..
        } => {
            assert_eq!(
                reasoning_effort.as_deref(),
                Some("high"),
                "guarded history path must surface the extra_body effort"
            );
        }
        other => panic!("expected history event, got {:?}", other),
    }

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "test serializes storage environment across awaits"
)]
async fn history_persisted_path_prefers_session_effort_then_falls_back_to_extra_body() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    // Session has an explicitly persisted (switchable) effort: it wins.
    let session_id = "session_persisted_effort_wins";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("persisted effort wins".to_string()),
    );
    session.reasoning_effort = Some("low".to_string());
    session.save().expect("save session");

    let provider: Arc<dyn Provider> = Arc::new(ExtraBodyEffortMockProvider);
    let sessions = crate::server::SessionAgents::default();
    let client_count = Arc::new(RwLock::new(1usize));

    let (stream_a, mut stream_b) = crate::transport::stream_pair().expect("stream pair");
    let (_reader_a, writer_a) = stream_a.into_split();
    let writer = Arc::new(Mutex::new(writer_a));

    super::send_history_from_persisted_session(
        12,
        session_id,
        &provider,
        &sessions,
        &client_count,
        &writer,
        "server-name",
        "🔥",
        None,
        None,
        super::HistoryPayloadMode::Full,
        false,
        false,
        None,
    )
    .await
    .expect("persisted history should write event");

    // Drop the write half so read_to_end sees EOF.
    drop(writer);

    let mut bytes = Vec::new();
    stream_b
        .read_to_end(&mut bytes)
        .await
        .expect("read history event bytes");
    let mut cursor = std::io::Cursor::new(bytes);
    let mut line = String::new();
    cursor.read_line(&mut line).expect("read first line");
    let event: crate::protocol::ServerEvent =
        serde_json::from_str(line.trim()).expect("decode history event");
    match event {
        crate::protocol::ServerEvent::History {
            reasoning_effort, ..
        } => {
            assert_eq!(
                reasoning_effort.as_deref(),
                Some("low"),
                "persisted session effort must win over the provider fallback"
            );
        }
        other => panic!("expected history event, got {:?}", other),
    }

    // No persisted effort: the extra_body fallback surfaces instead.
    let session_id = "session_persisted_effort_falls_back";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("persisted effort fallback".to_string()),
    );
    session.reasoning_effort = None;
    session.save().expect("save session");

    let (stream_a, mut stream_b) = crate::transport::stream_pair().expect("stream pair");
    let (_reader_a, writer_a) = stream_a.into_split();
    let writer = Arc::new(Mutex::new(writer_a));

    super::send_history_from_persisted_session(
        13,
        session_id,
        &provider,
        &sessions,
        &client_count,
        &writer,
        "server-name",
        "🔥",
        None,
        None,
        super::HistoryPayloadMode::Full,
        false,
        false,
        None,
    )
    .await
    .expect("persisted history should write event");

    // Drop the write half so read_to_end sees EOF.
    drop(writer);

    let mut bytes = Vec::new();
    stream_b
        .read_to_end(&mut bytes)
        .await
        .expect("read history event bytes");
    let mut cursor = std::io::Cursor::new(bytes);
    let mut line = String::new();
    cursor.read_line(&mut line).expect("read first line");
    let event: crate::protocol::ServerEvent =
        serde_json::from_str(line.trim()).expect("decode history event");
    match event {
        crate::protocol::ServerEvent::History {
            reasoning_effort, ..
        } => {
            assert_eq!(
                reasoning_effort.as_deref(),
                Some("high"),
                "without a persisted effort the extra_body fallback must surface"
            );
        }
        other => panic!("expected history event, got {:?}", other),
    }

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}
