use super::*;

fn result(id: u64, metadata: Option<Value>) -> Frame {
    Frame::Result {
        id,
        output: "from original worker".into(),
        title: Some("command".into()),
        metadata,
        error: None,
        images: vec![],
    }
}

// Run the timer with virtual time, but let file IO and the manager's other
// timers progress normally once the command has been handed off.
async fn promote(session: &str, peer: &mut Peer) -> Result<(String, u64)> {
    let ctx = context(session);
    tokio::time::pause();
    let mut work = std::pin::pin!(execute(
        "bash",
        json!({"command":"never reissue", "timeout":null, "notify":false, "wake":true}),
        &ctx
    ));
    let frame = tokio::select! {
        biased;
        res = &mut work => panic!("no dispatch: {res:?}"),
        frame = read(peer) => frame,
    };
    let Frame::Call { id, input, .. } = frame else {
        panic!()
    };
    assert_eq!(input["timeout"], 600_000);
    assert_eq!(input["run_in_background"], false);
    advance(Duration::from_secs(120)).await;
    tokio::time::resume();
    let out = timeout(LIMIT, work).await??;
    let meta = out.metadata.unwrap();
    assert_eq!(meta["timeout_promoted"], true);
    assert_eq!(meta["foreground_timeout_ms"], 120_000);
    let task = meta["task_id"].as_str().unwrap().to_owned();
    assert!(out.output.contains(&format!("Task ID: {task}")));
    assert!(crate::background::global().owned_by(session, &task).await);
    Ok((task, id))
}

fn clean(task: &str) {
    let manager = crate::background::global();
    let _ = std::fs::remove_file(manager.status_path_for(task));
    let _ = std::fs::remove_file(manager.output_path_for(task));
}

#[tokio::test]
async fn promotion_keeps_original_worker_and_exit_status() -> Result<()> {
    let session = "transport::bash-promote-exit";
    let (client, mut original) = attach(session).await;
    let (task, id) = promote(session, &mut original).await?;
    let (new, _replacement) = attach(session).await;
    assert_eq!(client.pending_count(), 1);
    send(&mut original, result(id, Some(json!({"exit_code":7})))).await;
    let manager = crate::background::global();
    let saved = manager.wait(&task, LIMIT, false).await.unwrap().task;
    assert_eq!(saved.exit_code, Some(7));
    assert!(!saved.outcome_unknown() && saved.wake && saved.notify);
    assert_eq!(
        std::fs::read_to_string(manager.output_path_for(&task))?,
        "from original worker"
    );
    assert_eq!((client.pending_count(), new.pending_count()), (0, 0));
    clean(&task);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn promotion_does_not_reset_deadline_or_wake_on_loss() -> Result<()> {
    let session = "transport::bash-promote-clock";
    let (client, mut peer) = attach(session).await;
    let (task, id) = promote(session, &mut peer).await?;
    tokio::time::pause();
    advance(TOOL_REPLY_TIMEOUT - Duration::from_secs(119)).await;
    assert!(matches!(read(&mut peer).await, Frame::Cancel{id:i} if i == id));
    tokio::time::resume();
    let manager = crate::background::global();
    timeout(LIMIT, async {
        loop {
            let saved = manager.wait(&task, LIMIT, false).await.unwrap().task;
            if saved.status != crate::bus::BackgroundTaskStatus::Running {
                assert!(
                    saved.outcome_unknown() && saved.notify && !saved.wake,
                    "{saved:?}"
                );
                assert!(saved.error.unwrap().contains("deadline"));
                break;
            }
        }
    })
    .await?;
    assert_eq!(client.pending_count(), 0);
    clean(&task);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn dropping_waiter_or_cancelling_task_stops_the_same_call() -> Result<()> {
    let session = "transport::bash-promote-stop";
    let (client, mut peer) = attach(session).await;
    let ctx = context(session);
    let first = {
        let call = execute("bash", json!({"command":"stop"}), &ctx);
        tokio::select! {
            res = call => panic!("unexpected completion: {res:?}"),
            frame = read(&mut peer) => frame.request_id().unwrap(),
        }
    };
    assert!(matches!(read(&mut peer).await, Frame::Cancel{id} if id == first));
    let (task, id) = promote(session, &mut peer).await?;
    assert!(crate::background::global().cancel(&task).await?);
    assert!(matches!(read(&mut peer).await, Frame::Cancel{id:i} if i == id));
    assert_eq!(client.pending_count(), 0);
    clean(&task);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn no_invalid_override_or_false_manual_handoff() -> Result<()> {
    let session = "transport::bash-promotion-flags";
    let (client, mut peer) = attach(session).await;
    let ctx = context(session);
    for input in [
        json!({"command":"skip","timeout":"50"}),
        json!({"command":"skip","run_in_background":1}),
    ] {
        assert!(execute("bash", input, &ctx).await.is_err());
    }
    assert_eq!(client.pending_count(), 0);
    for manual in [true, false] {
        let (out, ()) = tokio::join!(
            execute("bash", json!({"command":"example","timeout":10000}), &ctx),
            async {
                let Frame::Call { id, input, .. } = read(&mut peer).await else {
                    panic!()
                };
                assert_eq!(input["command"], "example");
                send(
                    &mut peer,
                    Frame::Result {
                        id,
                        output:
                            "Tool 'bash' was moved to background by user request (task_id: local)."
                                .into(),
                        title: (!manual).then(|| "example".into()),
                        metadata: None,
                        images: vec![],
                        error: None,
                    },
                )
                .await;
            }
        );
        if manual {
            assert!(out.unwrap_err().is::<UnknownToolOutcome>());
        } else {
            assert!(out?.metadata.is_none());
        }
    }
    unregister_session_worker(session).await;
    Ok(())
}
