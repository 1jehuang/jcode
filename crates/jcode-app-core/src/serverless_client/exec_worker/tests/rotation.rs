//! Lifecycle and isolation of retiring worker sockets.
use super::*;

#[tokio::test]
async fn crossed_callback_receipt_does_not_disconnect_another_inference() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let execution = ExecutionWorker::new(dir.path().into());
    let mut socket = turn_socket(&execution, &listener, "grant").await;
    let abandoned = pending_callback(&execution, &mut socket, 1).await;
    let mut other = pending_callback(&execution, &mut socket, 2).await;
    let receipt = |id, content| {
        serde_json::json!({
            "type":"infer_receipt", "id":id, "request_id":"pending", "content":content, "is_error":false
        })
    };
    // The gateway has committed its reply, but the final byte is still in
    // transit when the local provider drops its native callback receiver.
    let late = receipt(1, "late");
    socket
        .get_mut()
        .write_all(late.to_string().as_bytes())
        .await
        .unwrap();
    drop(abandoned);
    let end = reply(&mut socket).await.unwrap();
    assert_eq!(end["type"], "infer_end");
    assert_eq!(end["id"], 1);
    assert!(
        end["error"]
            .as_str()
            .unwrap()
            .contains(crate::network_retry::INFERENCE_NO_REPLAY)
    );

    // Both RPCs use the same provider request ID. Only the original pair
    // can consume the late frame. The second RPC must settle normally.
    let rest = format!("\n{}\n", receipt(2, "other"));
    socket.get_mut().write_all(rest.as_bytes()).await.unwrap();
    let result = timeout(Duration::from_secs(5), other.recv()).await.unwrap();
    assert_eq!(
        result.and_then(|r| r.result.output).as_deref(),
        Some("other")
    );
    let end = reply(&mut socket).await.unwrap();
    assert_eq!(end["type"], "infer_end");
    assert_eq!(end["id"], 2);
    assert!(end["error"].is_null());

    // A duplicate is still a protocol error, not another crossed frame.
    worker_write_frame(&mut socket, late).await;
    let task = execution.state.lock().unwrap().worker.take().unwrap().task;
    let error = timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("unexpected native tool receipt"));
}

#[tokio::test]
async fn callback_deadline_allows_one_crossed_receipt_but_cancel_does_not() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let execution = ExecutionWorker::new(dir.path().into());
    let mut socket = turn_socket(&execution, &listener, "grant").await;
    let expired = pending_callback(&execution, &mut socket, 1).await;
    let receipt = |id| {
        serde_json::json!({
            "type":"infer_receipt", "id":id, "request_id":"pending", "content":"late", "is_error":false
        })
    };

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(901)).await;
    tokio::time::resume();
    let end = reply(&mut socket).await.unwrap();
    assert_eq!(end["id"], 1);
    assert_eq!(end["type"], "infer_end");
    assert!(
        end["error"]
            .as_str()
            .unwrap()
            .contains(crate::network_retry::INFERENCE_NO_REPLAY)
    );
    worker_write_frame(&mut socket, receipt(1)).await;
    let mut cancelled = pending_callback(&execution, &mut socket, 2).await;
    assert!(expired.is_closed() && expired.is_empty());

    // Cancel is ordered on this same socket, never a crossed provider error.
    worker_write_frame(&mut socket, serde_json::json!({"type":"cancel","id":2})).await;
    assert!(
        timeout(Duration::from_secs(5), cancelled.recv())
            .await
            .unwrap()
            .is_none()
    );
    worker_write_frame(&mut socket, receipt(2)).await;
    let task = execution.state.lock().unwrap().worker.take().unwrap().task;
    let error = timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("unexpected native tool receipt"));
}

#[tokio::test]
async fn rotation_drains_only_accepted_rpcs_and_keeps_cancels_on_the_old_socket() {
    assert_isolated_rotation(false).await;
}

#[tokio::test]
async fn matching_recovery_never_replaces_a_retired_socket_that_is_still_flushing() {
    assert_isolated_rotation(true).await;
}

async fn assert_isolated_rotation(recover: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let execution = ExecutionWorker::new(dir.path().into());
    let mut old = turn_socket(&execution, &listener, "grant").await;
    let mut first = pending_callback(&execution, &mut old, 1).await;
    let cancelled = pending_callback(&execution, &mut old, 2).await;
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let (session, generation) = execution.session_binding();
    let pending = execution
        .pending_worker(&gateway, "grant", &session, generation, "turn")
        .unwrap();
    let rotated = if recover {
        // Reproduce the state between observing input EOF and finishing a
        // backpressured write. Hold open the old test peer to inspect it too.
        {
            let state = execution.state.lock().unwrap();
            let worker = state.worker.as_ref().unwrap();
            worker.retire.cancel();
            assert!(!worker.task.is_finished());
        }
        assert!(!pending.disconnected());
        assert!(futures::poll!(Box::pin(pending.wait_for_exit())).is_pending());
        pending.reconnect("renewed").await.unwrap();
        assert!(
            timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
        None
    } else {
        // On a normal rotation the same IDs can be active on both sockets.
        let mut new = turn_socket(&execution, &listener, "grant").await;
        let current = pending_callback(&execution, &mut new, 2).await;
        Some((new, current))
    };
    // No late work is allowed on the old socket, even with an unused ID.
    worker_write_frame(
        &mut old,
        serde_json::json!({
            "type": "call", "id": 3, "name": "write", "session_id": "s",
            "message_id": "m", "tool_call_id": "t",
            "input": {"file_path": "late", "content": "must not run"}
        }),
    )
    .await;
    worker_write_frame(&mut old, serde_json::json!({"type":"cancel","id":2})).await;
    let receipt = |id, content| {
        serde_json::json!({
            "type": "infer_receipt", "id": id, "request_id": "pending", "content": content, "is_error": false
        })
    };
    worker_write_frame(&mut old, receipt(1, "original")).await;
    let end = reply(&mut old).await.unwrap();
    assert_eq!(end["type"], "infer_end", "{end}");
    assert_eq!(end["id"], 1);
    assert!(end["error"].is_null());
    assert!(reply(&mut old).await.is_none());
    assert_eq!(
        first.try_recv().unwrap().result.output.as_deref(),
        Some("original")
    );
    assert!(cancelled.is_closed() && cancelled.is_empty());
    assert!(!dir.path().join("late").exists());
    let (mut new, mut current) = if let Some(pair) = rotated {
        pair
    } else {
        assert!(
            timeout(Duration::from_secs(5), pending.wait_for_exit())
                .await
                .unwrap()
        );
        let mut socket = upgraded_socket(&listener, pending.reconnect("renewed")).await;
        let current = pending_callback(&execution, &mut socket, 2).await;
        (socket, current)
    };
    worker_write_frame(&mut new, receipt(2, "current")).await;
    assert_eq!(reply(&mut new).await.unwrap()["type"], "infer_end");
    assert_eq!(
        current.try_recv().unwrap().result.output.as_deref(),
        Some("current")
    );
    assert!(first.is_empty() && current.is_empty());
    drop(execution);
    assert!(reply(&mut new).await.is_none());
}

#[tokio::test]
async fn binding_change_or_drop_aborts_active_and_draining_sockets() {
    for change in ["session", "workspace", "grant", "endpoint", "owner"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let execution = ExecutionWorker::new(dir.path().into());
        let mut old = turn_socket(&execution, &listener, "grant").await;
        let mut prior = pending_callback(&execution, &mut old, 1).await;
        let mut active = turn_socket(&execution, &listener, "grant").await;
        let mut current = pending_callback(&execution, &mut active, 1).await;
        assert!(!prior.is_closed());
        match change {
            "session" => assert!(execution.set_session_id("different")),
            "workspace" => execution.set_working_dir(&dir.path().join("different")),
            "grant" => drop(turn_socket(&execution, &listener, "renewed").await),
            "endpoint" => {
                let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
                drop(turn_socket(&execution, &other, "grant").await);
            }
            "owner" => drop(execution),
            _ => unreachable!(),
        }
        assert!(reply(&mut old).await.is_none(), "{change}");
        assert!(reply(&mut active).await.is_none(), "{change}");
        for channel in [&mut prior, &mut current] {
            assert!(
                timeout(Duration::from_secs(5), channel.recv())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn drain_timeout_bounds_a_stalled_callback() {
    check_callback_deadline(None).await;
}

#[cfg(unix)]
#[tokio::test]
async fn settled_terminal_bash_does_not_extend_a_stalled_callback() {
    check_callback_deadline(Some("cancel")).await;
    check_callback_deadline(Some("finish")).await;
}

#[cfg(unix)]
#[tokio::test]
async fn only_live_terminal_bash_survives_the_original_callback_deadline() {
    for late in ["exact", "duplicate", "unknown", "mismatch"] {
        check_callback_deadline(Some(late)).await;
    }
}

async fn check_callback_deadline(bash: Option<&str>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let execution = ExecutionWorker::new(dir.path().into());
    let mut old = turn_socket(&execution, &listener, "grant").await;
    let mut prior = pending_callback(&execution, &mut old, 1).await;
    if bash.is_some() {
        worker_write_frame(&mut old, serde_json::json!({
            "type":"call", "id":2, "name":"bash", "session_id":"s", "message_id":"m",
            "tool_call_id":"t", "bash_terminal_v1":3_600_000,
            "input":{"command":"echo $$ > pid; touch ready; while ! test -f release; do sleep .01; done"}
        })).await;
        timeout(Duration::from_secs(5), async {
            while !dir.path().join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    let _active = turn_socket(&execution, &listener, "grant").await;
    let mut task = execution.state.lock().unwrap().draining.pop().unwrap();
    if bash == Some("cancel") {
        worker_write_frame(&mut old, serde_json::json!({"type":"cancel","id":2})).await;
        let pid = std::fs::read_to_string(dir.path().join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        timeout(Duration::from_secs(5), async {
            while crate::platform::is_process_running(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    } else if bash == Some("finish") {
        std::fs::write(dir.path().join("release"), "").unwrap();
        assert_eq!(reply(&mut old).await.unwrap()["metadata"]["exit_code"], 0);
    }
    let drain = crate::tool::remote_exec::TOOL_REPLY_TIMEOUT;
    let margin = Duration::from_secs(1);
    tokio::time::pause();
    assert!(timeout(drain - margin, &mut task).await.is_err());
    if let Some(late) = bash.filter(|mode| !matches!(*mode, "cancel" | "finish")) {
        assert!(timeout(margin * 2, &mut task).await.is_err());
        tokio::time::resume();
        let end = reply(&mut old).await.unwrap();
        assert_eq!(end["type"], "infer_end");
        assert_eq!(end["id"], 1);
        assert!(end["error"].is_string() && prior.is_closed());
        let receipt = serde_json::json!({
            "type":"infer_receipt", "id":if late == "unknown" { 3 } else { 1 },
            "request_id":if late == "mismatch" { "other" } else { "pending" },
            "content":"late", "is_error":false
        });
        worker_write_frame(&mut old, receipt.clone()).await;
        if late == "exact" {
            std::fs::write(dir.path().join("release"), "").unwrap();
            let result = reply(&mut old).await.unwrap();
            assert_eq!(result["id"], 2);
            assert_eq!(result["metadata"]["exit_code"], 0);
            task.await.unwrap().unwrap();
        } else {
            if late == "duplicate" {
                worker_write_frame(&mut old, receipt).await;
            }
            let error = timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(
                error.to_string().contains("native tool receipt"),
                "{late}: {error}"
            );
        }
        assert!(reply(&mut old).await.is_none());
        return;
    }
    let error = timeout(margin * 2, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    tokio::time::resume();
    assert!(error.to_string().contains("drain timed out"));
    assert!(reply(&mut old).await.is_none());
    assert!(
        timeout(Duration::from_secs(5), prior.recv())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn saturated_drain_set_rejects_turn_without_evicting_any_worker() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let execution = ExecutionWorker::new(std::env::current_dir().unwrap());
    let _active = turn_socket(&execution, &listener, "grant").await;
    execution.state.lock().unwrap().draining = (0..MAX_DRAINING_WORKERS)
        .map(|_| AbortOnDropHandle::new(tokio::spawn(std::future::pending())))
        .collect();
    let error = execution
        .ensure_ready_for_turn(&gateway, "grant")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("before turn submission"));
    let state = execution.state.lock().unwrap();
    assert!(!state.worker.as_ref().unwrap().retire.is_cancelled());
    assert_eq!(state.draining.len(), MAX_DRAINING_WORKERS);
    assert!(state.draining.iter().all(|task| !task.is_finished()));
}

#[cfg(windows)]
mod windows_terminal {
    use super::*;
    use jcode_serverless::gateway::{CAP_BASH_TERMINAL_V1, CAPABILITIES_HEADER};
    use serde_json::json;
    use tokio::net::windows::named_pipe::ServerOptions;
    use tokio::time::Instant;

    enum Case {
        Exit,
        Deadline,
        WallClock,
    }

    #[tokio::test]
    async fn nonzero_exit_survives_rotation() {
        check(Case::Exit).await;
    }

    #[tokio::test]
    async fn hard_deadline_survives_rotation() {
        check(Case::Deadline).await;
    }

    #[tokio::test]
    #[ignore = "holds a real cmd.exe across the ten-minute foreground limit"]
    async fn real_605_second_exit_survives_rotation() {
        check(Case::WallClock).await;
    }

    async fn negotiate(listener: &TcpListener) -> BufReader<TcpStream> {
        let mut peer = BufReader::new(listener.accept().await.unwrap().0);
        let request = headers(&mut peer).await;
        let caps = request
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case(CAPABILITIES_HEADER)
                    .then_some(value)
            })
            .expect("worker capabilities");
        assert!(
            caps.split(',')
                .any(|cap| cap.trim() == CAP_BASH_TERMINAL_V1),
            "reverse worker did not offer terminal Bash: {caps}"
        );
        peer.get_mut()
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
            .await
            .unwrap();
        peer
    }

    async fn advance(by: Duration) {
        tokio::time::pause();
        tokio::time::advance(by).await;
        tokio::time::resume();
    }

    async fn check(case: Case) {
        const CAP_MS: u64 = 900_000;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let execution = ExecutionWorker::new(dir.path().into());
        let (session, old) = tokio::join!(
            execution.ensure_ready_for_turn(&gateway, "grant"),
            timeout(Duration::from_secs(10), negotiate(&listener)),
        );
        let session = session.unwrap();
        let mut old = old.unwrap();
        let real_time = matches!(case, Case::WallClock);
        let _callback = if real_time {
            None
        } else {
            Some(pending_callback(&execution, &mut old, 1).await)
        };

        // Opening the gate proves cmd has already appended its launch and emitted
        // more than a pipe buffer. SET /P blocks without spinning, even in the
        // wall-clock case. Dropping our pipe on failure also unblocks cmd.
        let pipe = format!(r"\\.\pipe\jcode-terminal-{}", uuid::Uuid::new_v4());
        let mut gate = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe)
            .unwrap();
        std::fs::write(dir.path().join("payload"), "prefix-".repeat(16_384)).unwrap();
        std::fs::write(
            dir.path().join("probe.cmd"),
            format!(
                "@echo off\r\n>>launches echo once\r\ntype payload\r\n\
                 set /p \"release=\" <\"{pipe}\"\r\n\
                 if not \"%release%\"==\"go\" exit /b 1\r\nexit /b 124\r\n"
            ),
        )
        .unwrap();
        worker_write_frame(
            &mut old,
            json!({
                "type":"call", "id":2, "name":"bash", "session_id":&session,
                "message_id":"m", "tool_call_id":"t", "bash_terminal_v1":CAP_MS,
                "input":{"command":r".\probe.cmd", "timeout":600_000}
            }),
        )
        .await;
        tokio::select! {
            connected = gate.connect() => connected.unwrap(),
            early = reply(&mut old) => panic!("worker finished before the release gate: {early:?}"),
        }
        // Separate admission and retirement by more than reply()'s wait,
        // so a cap accidentally restarted on rotation cannot pass.
        let deadline = Instant::now() + Duration::from_millis(CAP_MS + 1);
        if !real_time {
            advance(Duration::from_secs(60)).await;
        }
        let mut current = turn_socket(&execution, &listener, "grant").await;
        if real_time {
            assert!(
                timeout(Duration::from_secs(605), old.fill_buf())
                    .await
                    .is_err(),
                "worker replied or disconnected before the gate was released"
            );
        } else {
            // The callback expires on the original drain timeout. Its end is a
            // barrier: the worker has extended the drain for the still-live cmd.
            advance(crate::tool::remote_exec::TOOL_REPLY_TIMEOUT + Duration::from_secs(1)).await;
            let end = reply(&mut old).await.unwrap();
            assert_eq!(end["type"], "infer_end", "{end}");
            assert_eq!(end["id"], 1);
            assert!(end["error"].is_string());
        }
        assert!(
            crate::background::global()
                .list_owned(&session)
                .await
                .is_empty(),
            "the device must not adopt a gateway-owned command"
        );
        let expected = if matches!(case, Case::Deadline) {
            advance(deadline - Instant::now()).await;
            json!({"timed_out":true, "timeout_ms":CAP_MS, "exit_code":null})
        } else {
            gate.write_all(b"go\r\n").await.unwrap();
            json!({"exit_code":124})
        };
        let result = reply(&mut old).await.unwrap();
        assert_eq!(result["type"], "result");
        assert_eq!(result["id"], 2);
        assert!(result["error"].is_null(), "{result}");
        assert_eq!(result["metadata"], expected);
        let text = result["output"].as_str().unwrap();
        assert!(
            text.contains("prefix-") && text.contains("output truncated") && text.len() < 31_000
        );
        assert!(reply(&mut old).await.is_none());
        // Reuse the ID on the replacement. Only its own probe may arrive there.
        worker_write_frame(
            &mut current,
            json!({"type":"probe_env", "id":2, "health_only":true}),
        )
        .await;
        let probe = reply(&mut current).await.unwrap();
        assert_eq!(probe["type"], "env_info");
        assert_eq!(probe["id"], 2);
        drop(execution);
        assert!(reply(&mut current).await.is_none());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("launches"))
                .unwrap()
                .trim(),
            "once"
        );
    }
}
