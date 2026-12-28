use super::*;
use crate::tool::env::EnvTool;
use tokio::time::Instant;

async fn status(session: &str, name: Option<&str>) -> Result<String> {
    Ok(EnvTool
        .execute(
            json!({"action":"status", "name":name, "timeout_seconds":null, "operation":null}),
            context(session),
        )
        .await?
        .output)
}

async fn resources(peer: &mut Peer, session: &str) -> u64 {
    let Frame::EnvResources { id, session_id } = read(peer).await else {
        panic!("expected a scoped resource request")
    };
    assert_eq!(session_id, session);
    id
}

async fn headroom(peer: &mut Peer, id: u64) {
    send(
        peer,
        Frame::EnvResourcesInfo {
            id,
            resources: serde_json::from_value(json!({"busy_percent": 33, "logical_cpus":12}))
                .unwrap(),
        },
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn status_times_only_echoes_and_never_satisfies_dispatch_admission() -> Result<()> {
    let session = "transport::env-status";
    let (client, mut peer) = capable(session).await;
    client.enable_status();
    tokio::task::yield_now().await;
    advance(Duration::from_secs(30)).await;
    let Frame::EnvPing { id } = read(&mut peer).await else {
        panic!("expected automatic echo only")
    };
    advance(Duration::from_millis(40)).await;
    send(&mut peer, Frame::EnvPong { id }).await;
    while client.pending_count() != 0 {
        tokio::task::yield_now().await;
    }
    advance(Duration::from_secs(6)).await;
    let (report, ()) = tokio::join!(status(session, None), async {
        let Frame::EnvPing { id } = read(&mut peer).await else {
            panic!("expected status echo")
        };
        let resources_id = resources(&mut peer, session).await;
        advance(Duration::from_millis(20)).await;
        send(&mut peer, Frame::EnvPong { id }).await;
        tokio::time::sleep(Duration::from_millis(850)).await;
        headroom(&mut peer, resources_id).await;
    });
    let report = report?;
    for text in [
        "worker (active): online",
        "2/2 replies",
        "median 30.0 ms",
        "p95 40.0 ms",
        "40.0 ms, 20.0 ms",
        "CPU: 33% busy",
    ] {
        assert!(report.contains(text), "{report}");
    }
    let (reachable, ()) = tokio::join!(client.reachable(), async {
        let id = health_probe(&mut peer).await;
        healthy(&mut peer, id).await;
    });
    assert!(reachable);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn missed_status_does_not_retire_or_redirect_the_worker_or_its_receipts() -> Result<()> {
    let session = "transport::env-status-timeout";
    let (client, mut peer) = attach(session).await;
    client.enable_status();
    let mut pending = client.submit(hook(0xf000_0000))?;
    assert!(matches!(read(&mut peer).await, Frame::RunHook { .. }));
    let start = Instant::now();
    let report = status(session, Some("worker")).await?;
    assert!(start.elapsed() <= Duration::from_millis(3010));
    assert!(
        report.contains("0/1 replies") && report.contains("missed"),
        "{report}"
    );
    let Frame::EnvPing { id } = read(&mut peer).await else {
        panic!()
    };
    let resources_id = resources(&mut peer, session).await;
    for _ in 0..2 {
        assert!(
            matches!(read(&mut peer).await, Frame::Cancel { id: n } if n == id || n == resources_id)
        );
    }
    send(&mut peer, Frame::EnvPong { id }).await;
    headroom(&mut peer, resources_id).await;
    send(&mut peer, hook_result(pending.id)).await;
    assert!(matches!(
        pending.recv(LIMIT).await?,
        Frame::HookResult { .. }
    ));
    assert!(client.online() && client.pending_count() == 0);
    assert!(list_envs(session)[0].active);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn legacy_status_is_passive_scoped_and_cannot_inherit_another_link() -> Result<()> {
    let session = "transport::env-status-legacy";
    let (old, mut peer) = capable(session).await;
    advance(Duration::from_secs(10)).await;
    let (ready, ()) = tokio::join!(old.reachable(), async {
        let id = health_probe(&mut peer).await;
        advance(Duration::from_millis(67)).await;
        healthy(&mut peer, id).await;
    });
    assert!(ready);
    let report = status(session, None).await?;
    assert!(
        report.contains("67.0 ms") && report.contains("Update and reconnect"),
        "{report}"
    );
    assert!(!report.contains("/untrusted"));
    assert!(
        timeout(Duration::from_secs(40), transport::read_frame(&mut peer))
            .await
            .is_err()
    );
    drop(peer);
    while old.online() {
        tokio::task::yield_now().await;
    }
    let offline = status(session, None).await?;
    assert!(offline.contains("offline") && offline.contains("67.0 ms"));
    let (_new, _peer) = attach(session).await;
    assert!(
        status(session, None)
            .await?
            .contains("no recent probe samples")
    );
    assert!(
        status(session, Some("local"))
            .await?
            .contains("not available")
    );
    for input in [
        json!({"name":" "}),
        json!({"operation":"connect"}),
        json!({"timeout_seconds":2}),
        json!({"path":"/"}),
    ] {
        let mut input = input;
        input["action"] = "status".into();
        assert!(EnvTool.execute(input, context(session)).await.is_err());
    }
    unregister_session_worker(session).await;
    let empty = status(session, None).await?;
    assert!(empty.contains("No execution environment") && !empty.contains("CPU:"));
    Ok(())
}

#[tokio::test]
async fn status_discards_a_reply_when_the_same_name_is_reconnected() -> Result<()> {
    let session = "transport::env-status-replace";
    let (old, mut peer) = attach(session).await;
    old.enable_status();
    let (report, (_replacement, mut new_peer)) =
        tokio::join!(status(session, Some("worker")), async {
            let Frame::EnvPing { id } = read(&mut peer).await else {
                panic!()
            };
            let rid = resources(&mut peer, session).await;
            let replacement = attach(session).await;
            send(&mut peer, Frame::EnvPong { id }).await;
            headroom(&mut peer, rid).await;
            replacement
        });
    let report = report?;
    assert!(
        report.contains("connection changed") && !report.contains("33%"),
        "{report}"
    );
    assert!(
        timeout(
            Duration::from_millis(30),
            transport::read_frame(&mut new_peer)
        )
        .await
        .is_err()
    );
    unregister_session_worker(session).await;
    Ok(())
}
