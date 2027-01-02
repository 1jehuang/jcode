use super::*;
use tokio::io::DuplexStream;

#[test]
fn ordinary_cloud_permits_cannot_grant_speech() {
    let session = "sandbox-routing::mobile::without-voice";
    assert!(!allowed("speak"));
    assert!(check(session, "speak").is_err());
    let _turn = enter(session, false, true, true);
    assert!(check(session, "speak").is_err());
}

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
        let Some(Frame::ProbeEnv {
            id,
            working_dir,
            health_only: false,
            wire_form_v1: true,
        }) = transport::read_frame(&mut reader).await?
        else {
            anyhow::bail!("no probe");
        };
        let mut peer = reader.into_inner();
        let answer = serde_json::json!({"type":"env_info", "id":id, "status_v1":true, "info":{"os":"linux", "arch":"x86_64", "working_dir":working_dir}});
        peer.write_all(format!("{answer}\n").as_bytes()).await?;
        Ok(peer)
    };
    let (_, peer) = tokio::try_join!(
        attach(
            session.to_owned(),
            "/guest".into(),
            Guest {
                id: [1; 32],
                github: None
            },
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
async fn sandbox_worker_wire_requires_the_private_probe_id() -> Result<()> {
    let session = "sandbox-routing::wire";
    let _turn = enter(session, false, true, true);
    for correct_id in [false, true] {
        let (stream, peer) = tokio::io::duplex(4096);
        let mut peer = BufReader::new(peer);
        let install = attach(
            session.into(),
            "/guest".into(),
            Guest {
                id: [1; 32],
                github: None,
            },
            stream,
            Duration::from_secs(60),
            (),
        );
        let handshake = async {
            let Some(Frame::ProbeEnv {
                id,
                wire_form_v1: true,
                ..
            }) = Wire::Json.read(&mut peer).await?
            else {
                anyhow::bail!("missing offer")
            };
            let reply_id = if correct_id { id } else { id + 1 };
            let answer = serde_json::json!({"type":"env_info", "id":reply_id, "wire_form_v1_ack":true, "info":{"os":"linux", "arch":"test", "working_dir":"/guest"}});
            peer.write_all(format!("{answer}\n").as_bytes()).await?;
            Ok::<_, anyhow::Error>(())
        };
        let (installed, sent) = tokio::join!(install, handshake);
        sent?;
        if !correct_id {
            assert!(installed.is_err());
            assert!(client(session).is_none());
            continue;
        }
        installed?;
        let (worker, _) = client(session).unwrap();
        let mut request = worker.submit(Frame::EnvPing { id: 100 })?;
        assert!(matches!(
            Wire::FormV1.read(&mut peer).await?,
            Some(Frame::EnvPing { id: 100 })
        ));
        let mut bytes = Vec::new();
        Wire::FormV1.encode(&Frame::EnvPong { id: 100 }, &mut bytes)?;
        peer.write_all(&bytes).await?;
        assert!(matches!(
            request.recv(Duration::from_secs(5)).await?,
            Frame::EnvPong { id: 100 }
        ));
        assert!(release(session)?);
    }
    Ok(())
}

#[tokio::test]
async fn selection_is_private_and_swarm_children_stay_pinned() -> Result<()> {
    let session = "sandbox-routing::colliding-device";
    let _turn = enter(session, false, true, true);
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
    let _authorized = enter(session, false, true, true);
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
    let first = enter(session, false, true, true);
    let second = enter(session, false, true, true);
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
async fn disconnected_native_slot_stays_selected_and_recovery_requires_env_authority() -> Result<()>
{
    let session = "sandbox-routing::no-native-failover";
    let peer = device(session, "laptop").await;
    drop(peer);
    tokio::time::timeout(Duration::from_secs(1), async {
        while list_envs(session)[0].online {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let _other = device(session, "other").await;
    assert!(
        list_envs(session)
            .iter()
            .any(|e| e.active && !e.online && e.name == "laptop")
    );
    assert!(client_for(session).await.is_err());
    for (authorized, env_allowed) in [(false, true), (true, false), (true, true)] {
        let _turn = enter(session, false, authorized, env_allowed);
        let offered = authorized && env_allowed;
        assert_eq!(native_recovery(session), offered);
        let error = check(session, "bash").unwrap_err().to_string();
        assert!(error.contains("Environment lost") && error.contains("not run"));
        assert_eq!(error.contains("env action=sandbox"), offered);
        assert_eq!(error.contains("env action=wait"), offered);
        assert_eq!(
            switch_env(session, NAME)
                .await
                .unwrap_err()
                .to_string()
                .contains("action=sandbox"),
            offered
        );
    }
    assert!(!native_recovery(session));
    assert!(switch_env(session, "other").await?.active);
    assert!(client_for(session).await.is_ok());
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn viewer_loss_rechecks_a_fresh_link_once_and_only_for_its_own_turn() -> Result<()> {
    let session = "sandbox-routing::response-lost";
    let first = enter(session, false, true, true);
    let (stream, peer) = tokio::io::duplex(1024);
    let (r, w) = tokio::io::split(stream);
    let _closed = attach_gateway_worker_stream(
        session,
        None,
        None,
        r,
        w,
        None,
        jcode_serverless::gateway::WorkerCapabilities {
            probe: true,
            ..Default::default()
        },
    )
    .await;
    let (client, _) = client_for(session).await?;
    let current = enter(session, false, true, true);
    recheck_after_detach(session, &Arc::downgrade(&first.permit));
    assert!(client.reachable().await);
    recheck_after_detach(session, &Arc::downgrade(&current.permit));
    assert!(client.online());
    assert_eq!(
        client.pending_count(),
        0,
        "detach alone must not start work"
    );
    let mut peer = BufReader::new(peer);
    let check = async {
        let Some(Frame::ProbeEnv {
            id,
            health_only: true,
            ..
        }) = transport::read_frame(&mut peer).await?
        else {
            anyhow::bail!("missing recheck after response loss");
        };
        let answer =
            serde_json::json!({"type":"env_info", "id":id,"info":{"os":"linux", "arch":"test"}});
        peer.get_mut()
            .write_all(format!("{answer}\n").as_bytes())
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    let (response, verified) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(check, client.reachable())
    })
    .await?;
    response?;
    assert!(verified && client.reachable().await);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn release_only_closes_the_requesting_chat() -> Result<()> {
    let first = "sandbox-routing::first";
    let other = "sandbox-routing::other";
    let _a = enter(first, false, true, true);
    let _b = enter(other, false, true, true);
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
    let _turn = enter(session, false, true, true);
    let _device = device(session, "laptop").await;
    let _peer = guest(session, Duration::from_millis(80)).await?;
    let (worker, _) = client(session).unwrap();
    let pending = worker.submit(Frame::ProbeEnv {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        working_dir: None,
        health_only: false,
        wire_form_v1: false,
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

#[tokio::test(start_paused = true)]
async fn status_neither_probes_an_idle_guest_nor_extends_or_blocks_release() -> Result<()> {
    let session = "sandbox-routing::diagnostics-idle";
    let _turn = enter(session, false, true, true);
    let mut peer = BufReader::new(guest(session, Duration::from_secs(60)).await?);
    let (worker, _) = client(session).unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(59), transport::read_frame(&mut peer))
            .await
            .is_err()
    );
    let ping = worker.submit(Frame::EnvPing { id: 1001 })?;
    assert!(matches!(
        transport::read_frame(&mut peer).await?,
        Some(Frame::EnvPing { id: 1001 })
    ));
    drop(ping);
    let _snapshot = worker.submit(Frame::EnvResources {
        id: 1002,
        session_id: session.into(),
    })?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!worker.online());
    let _peer = guest(session, Duration::from_secs(60)).await?;
    let _pending = client(session)
        .unwrap()
        .0
        .submit(Frame::EnvPing { id: 1003 })?;
    assert!(release(session)?);
    unregister_session_worker(session).await;
    Ok(())
}
