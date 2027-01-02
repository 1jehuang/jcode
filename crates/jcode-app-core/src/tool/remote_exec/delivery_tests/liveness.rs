use super::*;
use serde_json::json;
use tokio::time::advance;

mod admission;
mod bash;
mod legacy_receipt;
mod status;

fn context(session: &str) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: "message".into(),
        tool_call_id: "tool".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    }
}

async fn capable(session: &str) -> (Arc<Client>, Peer) {
    let (client, peer) = duplex(8192);
    let (r, w) = split(client);
    let _closed = attach_gateway_worker_stream(
        session,
        None,
        Some("submitter".into()),
        r,
        w,
        Some("/device".into()),
        jcode_serverless::gateway::WorkerCapabilities {
            probe: true,
            ..Default::default()
        },
    )
    .await;
    (client_for(session).await.unwrap().0, BufReader::new(peer))
}

async fn health_probe(peer: &mut Peer) -> u64 {
    let Frame::ProbeEnv {
        id,
        health_only: true,
        working_dir: None,
        wire_form_v1: false,
    } = read(peer).await
    else {
        panic!("expected a health probe before dispatch");
    };
    id
}

async fn healthy(peer: &mut Peer, id: u64) {
    // Also accept a legacy probe-capable worker's full EnvInfo response. It
    // must not override the directory chosen at connection time.
    env_info(peer, id, "/untrusted").await;
}

async fn env_info(peer: &mut Peer, id: u64, cwd: &str) {
    send(
        peer,
        Frame::EnvInfo {
            id,
            status_v1: false,
            wire_form_v1_ack: false,
            info: WorkerEnvInfo {
                os: "linux".into(),
                arch: "test".into(),
                hostname: None,
                working_dir: Some(cwd.into()),
                git_branch: None,
            },
        },
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn fresh_replies_and_parallel_subcalls_share_one_idle_probe() -> Result<()> {
    let session = "transport::probe-coalesce";
    let (client, mut peer) = capable(session).await;
    let ctx = context(session);
    // The upgrade is fresh. A normal command can run without a probe.
    let mut first = submit_call("read", Value::Null, &ctx).await?;
    let Frame::Call { id, .. } = read(&mut peer).await else {
        panic!()
    };
    advance(Duration::from_secs(10)).await;
    send(
        &mut peer,
        Frame::Result {
            id,
            output: "ok".into(),
            title: None,
            metadata: None,
            images: vec![],
            error: None,
        },
    )
    .await;
    first.recv(LIMIT).await?;
    assert!(client.reachable().await);
    advance(Duration::from_secs(10)).await;
    let verify = async {
        let id = health_probe(&mut peer).await;
        assert_eq!(client.pending_count(), 1);
        healthy(&mut peer, id).await;
        for _ in 0..2 {
            let Frame::Call { working_dir, .. } = read(&mut peer).await else {
                panic!("unexpected second probe")
            };
            assert_eq!(working_dir, Some("/device".into()));
        }
    };
    let (one, two, ()) = tokio::join!(
        submit_call("bash", Value::Null, &ctx),
        submit_call("read", Value::Null, &ctx),
        verify
    );
    drop((one?, two?));
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stalled_device_cannot_start_background_work_or_discard_an_earlier_receipt() -> Result<()> {
    let session = "transport::probe-stall";
    let _turn = sandbox::enter(session, false, true, true);
    let (client, mut peer) = capable(session).await;
    let ctx = context(session);
    let earlier = submit_call("write", Value::Null, &ctx).await?;
    let Frame::Call { id, .. } = read(&mut peer).await else {
        panic!()
    };
    advance(Duration::from_secs(10)).await;
    let background = execute(
        "bash",
        json!({"run_in_background":true, "command":"must-not-run"}),
        &ctx,
    );
    let (result, probe) = tokio::join!(
        timeout(Duration::from_secs(10), background),
        health_probe(&mut peer)
    );
    let error = result?.unwrap_err();
    assert!(!error.is::<UnknownToolOutcome>());
    assert!(error.to_string().contains("Environment lost"));
    assert!(error.to_string().contains("not run"));
    assert!(error.to_string().contains("action=sandbox"));
    assert!(!list_envs(session)[0].online);
    assert_eq!(client.pending_count(), 1);
    assert!(matches!(read(&mut peer).await, Frame::Cancel { id } if id == probe));
    // A canceled health probe cannot resurrect this stream. The old write
    // still owns its receipt, independent of the fresh connection.
    let (fresh, _next) = attach(session).await;
    healthy(&mut peer, probe).await;
    send(
        &mut peer,
        Frame::Result {
            id,
            output: "committed".into(),
            title: None,
            metadata: None,
            images: vec![],
            error: None,
        },
    )
    .await;
    assert_eq!(receive_call(earlier, session).await?.output, "committed");
    assert!(!client.online());
    assert!(fresh.online());
    assert_eq!(fresh.pending_count(), 0);
    assert!(
        timeout(LIMIT, transport::read_frame(&mut peer))
            .await??
            .is_none()
    );
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn probing_does_not_borrow_a_new_turn_or_its_sandbox_guidance() -> Result<()> {
    let session = "transport::probe-permit";
    let _first = sandbox::enter(session, false, true, false);
    let (client, mut peer) = capable(session).await;
    advance(Duration::from_secs(10)).await;
    let later = async {
        let id = health_probe(&mut peer).await;
        let next = sandbox::enter(session, false, true, true);
        healthy(&mut peer, id).await;
        next
    };
    let ctx = context(session);
    let (result, _next) = tokio::join!(submit_call("write", Value::Null, &ctx), later);
    let error = result.err().context("old turn dispatched a write")?;
    assert!(error.to_string().contains("not run"));
    assert!(!error.to_string().contains("action=sandbox"));
    assert_eq!(client.pending_count(), 0);
    assert!(client.online() && sandbox::native_recovery(session));
    register_session_worker(session, "", Some("/changed".into()));
    assert!(
        client_for(session).await.is_err(),
        "mismatched registration"
    );
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn probe_cannot_authorize_a_replacement_or_outlive_its_registration() -> Result<()> {
    let session = "transport::probe-replace";
    let ctx = context(session);
    for replace in [false, true] {
        let (original, mut peer) = capable(session).await;
        advance(Duration::from_secs(10)).await;
        let race = async {
            let probe = health_probe(&mut peer).await;
            let replacement = if replace {
                Some(attach(session).await)
            } else {
                register_session_worker(session, "false", None);
                None
            };
            healthy(&mut peer, probe).await;
            replacement
        };
        let (result, replacement) = tokio::join!(execute("write", Value::Null, &ctx), race);
        let error = result.unwrap_err();
        assert!(!error.is::<UnknownToolOutcome>());
        assert!(error.to_string().contains("not run"));
        assert!(!error.to_string().contains("action=sandbox"));
        assert_eq!(original.pending_count(), 0);
        if let Some((client, mut next)) = replacement {
            assert_eq!(client.pending_count(), 0);
            // The replacement did not negotiate probes. It must not inherit
            // probe support or the previous dispatch from the retired socket.
            advance(Duration::from_secs(10)).await;
            let _explicit = submit_call("read", Value::Null, &ctx).await?;
            assert!(matches!(read(&mut next).await, Frame::Call { name, .. } if name == "read"));
        }
    }
    unregister_session_worker(session).await;
    Ok(())
}
