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

pub(super) fn clean(task: &str) {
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
        json!({"command":"skip","wake":"yes"}),
        json!({"command":"skip","notify":42}),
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

async fn terminal(session: &str) -> (Arc<Client>, Peer) {
    let (stream, peer) = duplex(8192);
    let (r, w) = split(stream);
    let _closed = attach_gateway_worker_stream(
        session,
        None,
        None,
        r,
        w,
        None,
        jcode_serverless::gateway::WorkerCapabilities {
            bash_terminal: true,
            ..Default::default()
        },
    )
    .await;
    (client_for(session).await.unwrap().0, BufReader::new(peer))
}

#[tokio::test]
async fn terminal_handoffs_are_never_partial_command_output() -> Result<()> {
    let session = "transport::bash-terminal-handoff";
    let (client, mut peer) = terminal(session).await;
    let ctx = context(session);
    for (metadata, error, partial) in [
        (Some(json!({"background":true,"exit_code":0})), None, false),
        (Some(json!({"timeout_promoted":true})), None, false),
        (Some(json!({"task_id":"private"})), Some("private"), false),
        (None, None, false),
        (Some(json!({"bash_outcome_unknown":true})), None, true),
    ] {
        let (out, ()) = tokio::join!(execute("bash", json!({"command":"example"}), &ctx), async {
            let Frame::Call {
                id,
                bash_terminal_v1: Some(_),
                ..
            } = read(&mut peer).await
            else {
                panic!("expected a negotiated Bash call")
            };
            send(
                &mut peer,
                Frame::Result {
                    id,
                    output: if partial {
                        "real partial output".into()
                    } else {
                        "Tool 'bash' was moved to background by user request (task_id: private)."
                            .into()
                    },
                    title: metadata.as_ref().map(|_| "example".into()),
                    metadata,
                    images: vec![WireImage {
                        media_type: "image/png".into(),
                        data: "YQ==".into(),
                        label: None,
                    }],
                    error: error.map(str::to_owned),
                },
            )
            .await;
        });
        let mut err = out.unwrap_err().downcast::<UnknownToolOutcome>()?;
        assert!(!err.to_string().contains("private"));
        let evidence = err.take_partial();
        assert_eq!(evidence.is_some(), partial);
        if let Some(receipt) = evidence {
            assert_eq!(receipt.output, "real partial output");
            assert_eq!(receipt.images.len(), 1);
        }
        assert_eq!(client.pending_count(), 0);
    }
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn long_budget_survives_rotation_but_does_not_follow_the_replacement() -> Result<()> {
    let session = "transport::bash-budget";
    let (client, mut peer) = terminal(session).await;
    let ctx = context(session);
    tokio::time::pause();
    let mut work = std::pin::pin!(execute(
        "bash",
        json!({"command":"example","timeout":600_000}),
        &ctx
    ));
    let frame = tokio::select! {
        biased;
        r = &mut work => panic!("unexpected result: {r:?}"),
        frame = read(&mut peer) => frame,
    };
    let Frame::Call {
        id,
        bash_terminal_v1,
        ..
    } = frame
    else {
        panic!()
    };
    assert_eq!(bash_terminal_v1, Some(3_600_000));
    advance(Duration::from_secs(601)).await;
    tokio::time::resume();
    let out = timeout(LIMIT, work).await??;
    let task = out.metadata.unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, mut legacy) = attach(session).await;
    tokio::time::pause();
    advance(TOOL_REPLY_TIMEOUT).await;
    tokio::time::resume();
    assert_eq!(client.pending_count(), 1);
    send(&mut peer, result(id, Some(json!({"exit_code":0})))).await;
    let manager = crate::background::global();
    // The clock jump also makes the elapsed review due. That notice may end a
    // wait before the result is saved, so wait through it.
    let saved = loop {
        let waited = manager.wait(&task, LIMIT, false).await.unwrap();
        if waited.reason != crate::background::BackgroundTaskWaitReason::Stalled {
            break waited.task;
        }
    };
    assert_eq!(saved.exit_code, Some(0));
    clean(&task);
    // Same selected slot, different peer. A model field cannot opt in and
    // neither the extended timer nor a bogus gateway task should appear.
    let (lost, ()) = tokio::join!(
        execute(
            "bash",
            json!({"command":"example","timeout":600_000,"bash_terminal_v1":3_600_000}),
            &ctx
        ),
        async {
            let frame = read(&mut legacy).await;
            assert!(
                serde_json::to_value(&frame)
                    .unwrap()
                    .get("bash_terminal_v1")
                    .is_none()
            );
            send(
                &mut legacy,
                result(
                    frame.request_id().unwrap(),
                    Some(json!({"timeout_promoted":true})),
                ),
            )
            .await;
        }
    );
    assert!(lost.unwrap_err().is::<UnknownToolOutcome>());
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn explicit_background_cap_requires_matching_terminal_receipt() -> Result<()> {
    let session = "transport::bash-hard-cap";
    let (_, mut peer) = terminal(session).await;
    let manager = crate::background::global();
    for (meta, confirmed) in [
        (
            Some(json!({"exit_code":null,"timeout_ms":950,"timed_out":true})),
            true,
        ),
        (
            Some(json!({"exit_code":null,"timeout_ms":951,"timed_out":true})),
            false,
        ),
        (
            Some(json!({"exit_code":null,"bash_outcome_unknown":true})),
            false,
        ),
        (Some(json!({"exit_code":0,"background":true})), false),
        (None, false),
    ] {
        let output = execute(
            "bash",
            json!({"command":"example","timeout":950,"run_in_background":true,"wake":true}),
            &context(session),
        )
        .await?;
        let task = output.metadata.unwrap()["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let Frame::Call {
            id,
            bash_terminal_v1,
            input,
            ..
        } = read(&mut peer).await
        else {
            panic!()
        };
        assert_eq!(bash_terminal_v1, Some(950));
        assert_eq!(input["run_in_background"], false);
        send(&mut peer, result(id, meta)).await;
        let saved = manager.wait(&task, LIMIT, false).await.unwrap().task;
        assert_eq!(saved.status, crate::bus::BackgroundTaskStatus::Failed);
        assert_eq!(saved.exit_code, None);
        assert_eq!(saved.outcome_unknown(), !confirmed);
        assert_eq!(saved.wake, confirmed);
        if confirmed {
            assert!(saved.error.unwrap().contains("time limit"));
        }
        clean(&task);
    }
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn background_limit_tracks_accepting_socket() -> Result<()> {
    let session = "transport::bash-explicit-limit";
    let ctx = context(session);
    for supported in [true, false] {
        let (client, mut peer) = if supported {
            terminal(session).await
        } else {
            attach(session).await
        };
        for ms in [Some(754_000u64), Some(600_001), Some(600_000), None] {
            let mut input = json!({"command":"printf '%s' unchanged", "run_in_background":true});
            if let Some(ms) = ms {
                input["timeout"] = ms.into();
            }
            let out = execute("bash", input.clone(), &ctx).await;
            if !supported && ms.is_some_and(|n| n > 600_000) {
                let err = out.unwrap_err();
                assert!(!err.is::<UnknownToolOutcome>());
                assert!(err.to_string().contains("600000"));
                assert_eq!(client.pending_count(), 0);
                continue;
            }
            let out = out?;
            assert_eq!(out.output.contains("may lose"), !supported);
            let task = out.metadata.unwrap()["task_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let frame = read(&mut peer).await;
            let wire = serde_json::to_value(&frame)?;
            input["timeout"] = 600_000.into();
            input["run_in_background"] = false.into();
            if !supported {
                input["notify"] = false.into();
                input["wake"] = false.into();
            }
            assert_eq!(wire["input"], input);
            assert_eq!(
                wire.get("bash_terminal_v1").cloned(),
                supported.then(|| json!(ms.unwrap_or(3_600_000)))
            );
            send(
                &mut peer,
                result(frame.request_id().unwrap(), Some(json!({"exit_code":0}))),
            )
            .await;
            let saved = crate::background::global()
                .wait(&task, LIMIT, false)
                .await
                .unwrap()
                .task;
            assert_eq!(saved.exit_code, Some(0));
            clean(&task);
        }
    }
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn script_can_handle_legacy_refusal_before_any_command_runs() -> Result<()> {
    use crate::tool::{Registry, bash::BashTool, codemode::CodemodeTool};
    let session = "transport::bash-script-refusal";
    let (_, mut peer) = attach(session).await;
    let registry = Registry::empty();
    registry
        .register("bash".into(), Arc::new(BashTool::new()))
        .await;
    registry
        .register(
            "codemode".into(),
            Arc::new(CodemodeTool::new(registry.downgrade())),
        )
        .await;
    let code = r#"
        try { await tools.bash({command:'never', timeout:754000, run_in_background:true}); }
        catch (error) { return [error.message, await tools.bash({command:'distinct', timeout:1000})]; }
    "#;
    let (report, ()) = tokio::join!(
        registry.execute("codemode", json!({"code":code}), context(session)),
        async {
            let frame = read(&mut peer).await;
            assert_eq!(
                serde_json::to_value(&frame).unwrap()["input"]["command"],
                "distinct"
            );
            send(
                &mut peer,
                result(frame.request_id().unwrap(), Some(json!({"exit_code":0}))),
            )
            .await;
        }
    );
    let report = report?;
    assert!(report.output.contains("600000"), "{report:?}");
    unregister_session_worker(session).await;
    Ok(())
}
