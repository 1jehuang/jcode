use super::*;
use crate::mobile_runner::LocalSessionHost;
use crate::mobile_sync::{MobileSyncState, save_state};
use crate::server::{live_turn::LiveTurnSwarmContext, mobile_local::DaemonSessions};

async fn subscribe(socket: &mut TestConnection, name: &str, target: Option<&str>) -> String {
    let (_, rx, tx) = socket;
    send(
        tx,
        json!({"type":"subscribe", "id":1, "client_name":name, "target_session_id":target,
            "working_dir":crate::storage::jcode_dir().unwrap()}),
    )
    .await;
    let session = receive_session_id(rx).await;
    // Fence the end of Subscribe, not just the initial SessionId notification.
    send(tx, json!({"type":"ping","id":2})).await;
    loop {
        match receive(rx).await {
            ServerEvent::Pong { id: 2, .. } => break,
            ServerEvent::Error { message, .. } => panic!("{name}: {message}"),
            _ => {}
        }
    }
    session
}

async fn token(host: &DaemonSessions, id: &str) -> Option<String> {
    host.close_tokens(&host.live_sessions().await).remove(id)
}

#[tokio::test]
async fn mobile_close_visits_only_the_original_idle_local_sockets() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", home._runtime.path());
    let _test = jcode_env::EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let provider = ContinuationProvider::default();
    let sessions = SessionAgents::default();
    let members = Default::default();
    let host = DaemonSessions {
        sessions: sessions.clone(),
        provider: Arc::new(provider.clone()),
        soft_interrupt_queues: Default::default(),
        mcp_pool: Default::default(),
        swarm: LiveTurnSwarmContext::new(
            &members,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &broadcast::channel(8).0,
        ),
    };
    let connect = daemon_connections_with_state(
        provider.clone(),
        sessions.clone(),
        Default::default(),
        members,
    );
    let mut legacy = connect();
    let id = subscribe(&mut legacy, "jcode-tui", None).await;
    let mut watcher = connect();
    assert_eq!(
        subscribe(
            &mut watcher,
            "jcode-desktop-panel/1/mobile_session_close_v1/global-events",
            Some(&id)
        )
        .await,
        id
    );
    assert_eq!(token(&host, &id).await, None);
    let mut terminal = connect();
    let tui = "jcode-tui/mobile_session_close_v1";
    assert_eq!(subscribe(&mut terminal, tui, Some(&id)).await, id);
    let old = token(&host, &id).await.unwrap();
    let mut desktop = connect();
    assert_eq!(
        subscribe(
            &mut desktop,
            "jcode-desktop-panel/1/mobile_session_close_v1/inline_html_v1",
            Some(&id)
        )
        .await,
        id
    );
    let generation = token(&host, &id).await.unwrap();
    assert_ne!(old, generation);
    let mut neighbor = connect();
    let other = subscribe(&mut neighbor, tui, None).await;
    assert_ne!(other, id);
    assert_eq!(token(&host, &id).await.as_ref(), Some(&generation));
    let expires = chrono::Utc::now().timestamp_millis() as u64 + 12_000;
    assert!(host.close_views(&id, &old, expires).is_err());
    assert!(host.close_views(&other, &generation, expires).is_err());
    assert!(host.close_views(&id, &generation, 1).is_err());
    let agent = sessions.read().await[&id].clone();
    let busy = agent.lock().await;
    assert!(host.close_views(&id, &generation, expires).is_err());
    drop(busy);
    host.close_views(&id, &generation, expires)?;
    // Pong uses an independent writer. Fence the same
    // per-client event queues as the close instead, with no sleeps.
    for member in host.swarm.members.read().await.values() {
        for tx in member.event_txs.values() {
            tx.send(ServerEvent::Done { id: 333 }).unwrap();
        }
    }
    for (mut socket, expected) in [
        (desktop, true),
        (terminal, true),
        (neighbor, false),
        (watcher, false),
        (legacy, false),
    ] {
        let rx = &mut socket.1;
        let mut count = 0;
        loop {
            match receive(rx).await {
                ServerEvent::MobileSessionCloseRequested {
                    session_id,
                    expires_at_ms,
                } => {
                    assert_eq!(session_id, id);
                    assert_eq!(expires_at_ms, expires);
                    count += 1;
                }
                ServerEvent::Done { id: 333 } => break,
                ServerEvent::SessionCloseRequested { .. } => panic!("unconditional close"),
                _ => {}
            }
        }
        assert_eq!(count, usize::from(expected));
        socket.0.abort();
        let _ = socket.0.await;
    }
    assert_eq!(token(&host, &id).await, None);
    assert!(Arc::ptr_eq(&agent, &sessions.read().await[&id]));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}
