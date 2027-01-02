use super::*;
use crate::protocol::ServerEvent;
use crate::server::{SessionControlHandle, session_manager::SessionManager};

#[derive(Clone, Copy, Debug)]
enum Request {
    History,
    Catalog,
}

/// Where the server can find the provider that runs the busy session.
#[derive(Clone, Copy, Debug)]
enum Owner {
    /// An interactive client registered its control handle.
    Control,
    /// Only published in the session map, like a headless worker.
    Published,
    Unknown,
}

/// Reconnect to a busy session through a connection whose placeholder provider
/// has the opposite compaction support, and return what the client is told.
#[expect(
    clippy::await_holding_lock,
    reason = "serialize temporary test storage and keep the agent busy during the request"
)]
async fn reconnect(request: Request, owner: Owner, running_supports: bool) -> Option<bool> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    let _env = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let session_id = "session_busy_compaction_reconnect";
    let provider = |supports: bool| -> Arc<dyn Provider> {
        Arc::new(MockProvider(supports.then_some("priority")))
    };
    let placeholder = provider(!running_supports);
    let mut session = crate::session::Session::create_with_id(session_id.into(), None, None);
    // Empty sessions are not written to disk.
    session.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "in progress".into(),
            cache_control: None,
        }],
    );
    session.save().unwrap();
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider(running_supports),
        Registry::empty(),
        session,
        None,
    )));
    let published = match owner {
        Owner::Published => HashMap::from([(session_id.to_string(), agent.clone())]),
        Owner::Control | Owner::Unknown => HashMap::new(),
    };
    let sessions = Arc::new(SessionManager::from_agents(published));
    let busy = agent.lock().await;
    if matches!(owner, Owner::Control) {
        let _ = SessionControlHandle::new(
            session_id,
            busy.soft_interrupt_queue(),
            busy.background_tool_signal(),
            busy.graceful_shutdown_signal(),
        )
        .with_provider(busy.provider_handle());
    }

    let (stream, mut peer) = crate::transport::stream_pair().unwrap();
    let (_, write) = stream.into_split();
    let writer = Arc::new(Mutex::new(write));
    let reply = tokio::time::timeout(Duration::from_secs(2), async {
        match request {
            Request::History => {
                handle_get_history(
                    42,
                    session_id,
                    true,
                    &agent,
                    &placeholder,
                    &sessions,
                    &Arc::new(RwLock::new(HashMap::new())),
                    &Arc::new(RwLock::new(1)),
                    &writer,
                    "test-server",
                    "test",
                    None,
                    super::super::HistoryPayloadMode::Full,
                    false,
                    false,
                    None,
                )
                .await
            }
            Request::Catalog => {
                handle_get_model_catalog(42, session_id, &agent, &placeholder, &writer).await
            }
        }
    })
    .await;
    crate::server::state::remove_background_tool_signal(session_id);
    reply
        .expect("reply must not wait behind the running turn")
        .unwrap();
    drop(writer);
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    match serde_json::from_slice(&bytes).unwrap() {
        ServerEvent::History {
            supports_compaction,
            ..
        } => supports_compaction,
        other => panic!("expected History, got {other:?}"),
    }
}

async fn assert_reconnect(request: Request, owner: Owner, expected: fn(bool) -> Option<bool>) {
    for running in [false, true] {
        assert_eq!(
            reconnect(request, owner, running).await,
            expected(running),
            "{request:?} with {owner:?} owner, running provider supports: {running}"
        );
    }
}

#[tokio::test]
async fn busy_reconnect_history_reports_running_provider_compaction() {
    assert_reconnect(Request::History, Owner::Control, Some).await;
}

#[tokio::test]
async fn busy_reconnect_history_reports_published_provider_compaction() {
    assert_reconnect(Request::History, Owner::Published, Some).await;
}

#[tokio::test]
async fn busy_reconnect_catalog_reports_running_provider_compaction() {
    assert_reconnect(Request::Catalog, Owner::Control, Some).await;
}

#[tokio::test]
async fn busy_reconnect_leaves_compaction_unknown_without_running_provider() {
    assert_reconnect(Request::History, Owner::Unknown, |_| None).await;
    assert_reconnect(Request::Catalog, Owner::Unknown, |_| None).await;
}
