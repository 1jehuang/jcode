use super::*;
use tokio::io::DuplexStream;

async fn device(session: &str, name: &str) -> DuplexStream {
    let (stream, peer) = tokio::io::duplex(1024);
    let (reader, writer) = tokio::io::split(stream);
    let _closed = attach_named_session_worker_stream(
        session,
        Some(name.into()),
        Some("origin".into()),
        reader,
        writer,
        Some("/device".into()),
    )
    .await;
    peer
}

async fn guest(session: &str, grace: Duration) -> Result<DuplexStream> {
    let (stream, peer) = tokio::io::duplex(4096);
    let handshake = async move {
        let mut reader = BufReader::new(peer);
        let Some(Frame::ProbeEnv { id, working_dir }) = transport::read_frame(&mut reader).await?
        else {
            anyhow::bail!("no probe");
        };
        let mut peer = reader.into_inner();
        let answer = serde_json::json!({"type":"env_info", "id":id,"info":{"os":"linux", "arch":"x86_64", "working_dir":working_dir}});
        peer.write_all(format!("{answer}\n").as_bytes()).await?;
        Ok(peer)
    };
    let (_, peer) = tokio::try_join!(
        attach(
            session.to_owned(),
            "/guest".into(),
            [1; 32],
            stream,
            grace,
            ()
        ),
        handshake
    )?;
    select(session);
    Ok(peer)
}

#[tokio::test]
async fn selection_is_private_and_swarm_children_stay_pinned() -> Result<()> {
    let session = "sandbox-routing::colliding-device";
    let _turn = enter(session, false, true);
    let _device = device(session, ":sandbox").await;
    let device_child = format!("gateway-swarm:::{}", uuid::Uuid::new_v4());
    let _bound = bind_swarm_child(session, &device_child)?;
    assert_eq!(list_envs(session)[0].name, "device:sandbox");
    assert!(!reuse(session));
    let _peer = guest(session, Duration::from_secs(30)).await?;
    let child = format!("gateway-swarm:::{}", uuid::Uuid::new_v4());
    let _bound_guest = bind_swarm_child(session, &child)?;
    assert_eq!(list_envs(&child)[0].name, NAME);
    assert_eq!(list_envs(&device_child)[0].name, "device:sandbox");
    let _reconnected = device(session, "sandbox").await;
    assert_eq!(
        selected_worker_usage(session, Some("origin")).await,
        (Some(NAME.into()), None)
    );
    assert_eq!(client_for(session).await?.1, Some("/guest".into()));
    assert_eq!(client_for(&device_child).await?.1, Some("/device".into()));
    // Only the reverse worker can handle inference/speech/video callbacks.
    assert!(!Arc::ptr_eq(
        &submitting_worker(session, "origin")?.unwrap(),
        &client(session).unwrap().0
    ));
    for name in [SLOT, NAME, "unknown"] {
        assert!(switch_env(session, name).await.is_err());
        assert!(selected(session));
    }
    switch_env(session, "device:sandbox").await?;
    assert_eq!(client_for(session).await?.1, Some("/device".into()));
    assert_eq!(client_for(&child).await?.1, Some("/guest".into()));
    drop(_turn);
    assert!(client_for(&child).await.is_err());
    assert_eq!(client_for(&device_child).await?.1, Some("/device".into()));
    let _authorized = enter(session, false, true);
    assert!(release(session)?);
    assert!(!release(session)?);
    assert!(client_for(&child).await.is_err());
    assert_eq!(client_for(&device_child).await?.1, Some("/device".into()));
    unregister_session_worker(session).await;
    Ok(())
}

#[test]
fn cold_turn_cleanup_does_not_revoke_a_newer_turn() {
    let session = "sandbox-routing::cold";
    let first = enter(session, false, true);
    let second = enter(session, false, true);
    drop(first);
    assert!(
        check(session, "bash")
            .unwrap_err()
            .to_string()
            .contains("action=sandbox")
    );
    drop(second);
    assert!(!SESSION_ENVS.lock().unwrap().contains_key(session));
}

#[tokio::test]
async fn release_only_closes_the_requesting_chat() -> Result<()> {
    let first = "sandbox-routing::first";
    let other = "sandbox-routing::other";
    let _a = enter(first, false, true);
    let _b = enter(other, false, true);
    let _one = guest(first, Duration::from_secs(30)).await?;
    let _two = guest(other, Duration::from_secs(30)).await?;
    assert!(release(first)?);
    assert!(client_for(first).await.is_err());
    assert!(reuse(other));
    assert_eq!(client_for(other).await?.1, Some("/guest".into()));
    assert!(release(other)?);
    unregister_session_worker(first).await;
    unregister_session_worker(other).await;
    Ok(())
}

#[tokio::test]
async fn release_refuses_pending_work_and_idle_does_not_fail_over() -> Result<()> {
    let session = "sandbox-routing::busy";
    let _turn = enter(session, false, true);
    let _device = device(session, "laptop").await;
    let _peer = guest(session, Duration::from_millis(80)).await?;
    let (worker, _) = client(session).unwrap();
    let pending = worker.submit(Frame::ProbeEnv {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        working_dir: None,
    })?;
    assert!(release(session).is_err());
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert_eq!(worker.pending_count(), 1);
    assert!(worker.alive.load(Ordering::Acquire));
    drop(pending);
    tokio::time::timeout(Duration::from_secs(2), async {
        while list_envs(session)
            .iter()
            .any(|s| s.name == NAME && s.online)
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await?;
    let _reconnected = device(session, "laptop").await;
    assert!(selected(session));
    assert!(client_for(session).await.is_err());
    assert_eq!(
        selected_worker_usage(session, Some("origin")).await,
        (None, None)
    );
    assert!(
        list_envs(session)
            .iter()
            .any(|s| s.name == NAME && !s.online && s.active)
    );
    assert!(switch_env(session, "laptop").await?.active);
    assert_eq!(client_for(session).await?.1, Some("/device".into()));
    unregister_session_worker(session).await;
    Ok(())
}
