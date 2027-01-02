use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerEof {
    Recover,
    Inactive,
    Unrelated,
    Rebound,
    Stop,
    End,
    LateFailure,
}

#[tokio::test]
async fn worker_repair_keeps_healthy_sse_and_probes_only_after_eof() -> Result<()> {
    worker_eof(WorkerEof::Recover).await
}

#[tokio::test]
async fn worker_repair_refuses_inactive_unrelated_or_rebound_turns() -> Result<()> {
    for case in [
        WorkerEof::Inactive,
        WorkerEof::Unrelated,
        WorkerEof::Rebound,
    ] {
        worker_eof(case).await?;
    }
    Ok(())
}

#[tokio::test]
async fn worker_repair_stop_and_end_interrupt_a_stalled_upgrade() -> Result<()> {
    worker_eof(WorkerEof::Stop).await?;
    worker_eof(WorkerEof::End).await
}

#[tokio::test]
async fn worker_repair_probe_work_fences_replay_before_sse_catches_up() -> Result<()> {
    worker_eof(WorkerEof::LateFailure).await
}

async fn worker_eof(case: WorkerEof) -> Result<()> {
    use jcode_serverless::gateway::CAP_TURN_STREAM_V1;
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let gateway = format!("http://{}", listener.local_addr()?);
    let session = "worker-eof";
    let execution = exec_worker::ExecutionWorker::new(home.root().to_owned());
    execution.set_session_id(session);
    let env = execution.client_env.to_string();
    let (progress, mut events) = live_relay::progress_channel();
    let native = NativeTurn {
        local_input: None,
        execution: &execution,
        generation: execution.generation(),
        grant_lifecycle: None,
        progress: &progress,
        interleaves: None,
    };
    let request = TurnRequest {
        plan_title: None,
        provider: "anthropic".into(),
        prompt: "only once".into(),
        context: None,
    };
    let server = async {
        let worker = accept_worker(&listener, session, &env).await;
        let (mut health, headers) = next_request(&listener).await;
        assert!(headers.starts_with("GET /health "));
        let caps =
            json!({"capabilities":["turn_context.v1", "turns.cancel.v1", CAP_TURN_STREAM_V1]});
        reply(&mut health, "application/json", &caps.to_string()).await;
        let (mut stream, headers) = next_request(&listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
        let id = header(&headers, TURN_ID_HEADER);
        let mut body = vec![0; header(&headers, "content-length").parse()?];
        stream.read_exact(&mut body).await?;
        // No SSE evidence of work: only the later authenticated probe sees it.
        stream.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Jcode-Turn-Result: v1\r\n\r\ndata: {\"type\":\"progress\",\"seq\":1}\n\n").await?;
        assert!(
            matches!(events.recv().await, Some(Progress::Delta { frame, .. }) if frame.seq == 1 && !frame.observed_work())
        );
        if case == WorkerEof::Recover {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(20)).await;
            tokio::time::resume();
            assert!(
                tokio::time::timeout(Duration::from_millis(50), listener.accept())
                    .await
                    .is_err()
            );
        }
        drop(worker);
        let path = format!("/v1/sessions/{session}/turns/{id}/progress");
        let mut probe = receipt_get(&listener, &path, "grant").await?;
        // SSE delivery must continue even while the probe cannot finish.
        stream
            .get_mut()
            .write_all(b"data: {\"type\":\"progress\",\"seq\":2}\n\n")
            .await?;
        assert!(
            matches!(events.recv().await, Some(Progress::Delta { frame, .. }) if frame.seq == 2 && !frame.observed_work())
        );
        let end = if case == WorkerEof::LateFailure {
            json!({"type":"end","status":"409 Conflict","body":"turn execution or persistence failed: selected serverless account is not in the uploaded vault"})
        } else {
            json!({"type":"end", "status":"200 OK", "body":r#"{"response":"hello"}"#})
        };
        let active = if case == WorkerEof::LateFailure {
            r#"{"seq":3,"committed":true}"#
        } else {
            r#"{"seq":3,"text":"never relay this snapshot"}"#
        };
        let mut replacement = None;
        match case {
            WorkerEof::Recover => {
                probe.get_mut().write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
                assert!(
                    tokio::time::timeout(Duration::from_millis(100), listener.accept())
                        .await
                        .is_err()
                );
                let mut retry = receipt_get(&listener, &path, "grant").await?;
                reply(&mut retry, "application/json", active).await;
                let mut worker =
                    accept_worker_grant(&listener, session, &env, "grant", Some(id)).await;
                confirm_worker_alive(&mut worker).await?;
                replacement = Some(worker);
            }
            WorkerEof::Inactive => {
                probe
                    .get_mut()
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                    .await?;
            }
            WorkerEof::Unrelated => {
                reply(
                    &mut probe,
                    "application/json",
                    r#"{"seq":2,"turn_id":"other"}"#,
                )
                .await;
            }
            WorkerEof::Rebound => {
                execution.set_session_id("other");
                execution.set_session_id(session);
                reply(&mut probe, "application/json", active).await;
            }
            WorkerEof::Stop | WorkerEof::End | WorkerEof::LateFailure => {
                reply(&mut probe, "application/json", active).await;
                let (mut upgrade, headers) = next_request(&listener).await;
                assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/worker ")));
                assert_eq!(header(&headers, TURN_ID_HEADER), id);
                if case == WorkerEof::Stop {
                    crate::turn_cancel_registry::remote::fire(session);
                    let (mut cancel, headers) = next_request(&listener).await;
                    assert!(
                        headers.starts_with(&format!(
                            "POST /v1/sessions/{session}/turns/{id}/cancel "
                        ))
                    );
                    reply(&mut cancel, "application/json", "{}").await;
                } else {
                    stream
                        .get_mut()
                        .write_all(format!("data: {end}\n\n").as_bytes())
                        .await?;
                }
                assert_eq!(
                    tokio::time::timeout(
                        Duration::from_secs(2),
                        upgrade.read_line(&mut String::new())
                    )
                    .await??,
                    0
                );
                return Ok(());
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(600), listener.accept())
                .await
                .is_err()
        );
        stream
            .get_mut()
            .write_all(format!("data: {end}\n\n").as_bytes())
            .await?;
        drop(replacement);
        Ok::<_, anyhow::Error>(())
    };
    let (server, result) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            server,
            submit(&gateway, session, "grant", request, Some(&native))
        )
    })
    .await?;
    server?;
    if case == WorkerEof::Stop {
        assert_eq!(
            result.err().unwrap().to_string(),
            jcode_provider_core::recovery::CANCELLED
        );
    } else if case == WorkerEof::LateFailure {
        assert_unknown(
            result
                .err()
                .expect("must not treat a late failure as pre-work"),
        );
    } else {
        assert_eq!(result?.response, "hello");
    }
    assert!(
        events.try_recv().is_err(),
        "probe replaced live SSE progress"
    );
    Ok(())
}

#[tokio::test]
async fn worker_repair_uses_the_renewed_original_result_grant() -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _key = jcode_env::EnvVarGuard::set("JCODE_API_KEY", "synthetic-receipt-key");
    for (tenant, provider, denied) in [
        ("tenant", "worker", false),
        ("other", "worker", false),
        ("tenant", "anthropic", false),
        ("tenant", "worker", true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let gateway = format!("http://{}", listener.local_addr()?);
        let client = build_client(&gateway, None)?;
        let session = "receipt-expiry";
        let id = uuid::Uuid::new_v4().to_string();
        // The grant was valid at submission, but expired while the tool ran.
        let expired = "tenant:worker:1.signature";
        let fresh = format!("{tenant}:{provider}:{}.signature", now_unix_s() + 3600);
        let lifecycle = credential_lifecycle::GrantLifecycle::new(
            gateway.clone(),
            expired.into(),
            "worker".into(),
            "tenant".into(),
        );
        let execution = exec_worker::ExecutionWorker::new(home.root().to_owned());
        execution.set_session_id(session);
        let env = execution.client_env.to_string();
        let (mut worker, ready) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                accept_worker_grant(&listener, session, &env, expired, None),
                execution.ensure_ready_for_turn(&gateway, expired),
            )
        })
        .await?;
        ready?;
        let (progress, mut events) = live_relay::progress_channel();
        let native = NativeTurn {
            local_input: None,
            execution: &execution,
            generation: execution.generation(),
            grant_lifecycle: Some(&lifecycle),
            progress: &progress,
            interleaves: None,
        };
        let submission = Submission {
            gateway_url: &gateway,
            session_id: session,
            grant: expired,
            turn_id: &id,
            request: TurnRequest {
                plan_title: None,
                provider: "worker".into(),
                prompt: "never replay".into(),
                context: None,
            },
            native: Some(&native),
            revision_supported: false,
            progress_mode: conversation::ProgressMode::Stream,
            vault_sync: Default::default(),
            supersede_stale: None,
            cancel: cancellation::register(
                &gateway,
                session,
                expired,
                &id,
                Some((&lifecycle, "worker")),
            ),
        };
        let same_identity = tenant == "tenant" && provider == "worker";
        let server = async {
            let (mut socket, headers) = next_request(&listener).await;
            assert!(headers.starts_with("POST /v1/auth/exchange "));
            let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            let exchange: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(exchange["account_token"], "synthetic-receipt-key");
            assert_eq!(exchange["provider"], "worker");
            assert_eq!(exchange["credentials"], json!({}));
            assert!(exchange.get("routing").is_none() && exchange.get("prompt").is_none());
            let response =
                json!({"tenant_id":tenant,"provider":provider,"grant":fresh,"expires_in":3600});
            reply(&mut socket, "application/json", &response.to_string()).await;
            if !same_identity {
                return;
            }
            let path = format!("/v1/sessions/{session}/turns/{id}/result");
            let mut socket = receipt_get(&listener, &path, &fresh).await.unwrap();
            if denied {
                let denial = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
                socket.get_mut().write_all(denial).await.unwrap();
                return;
            }
            // The first authenticated 202 must neither revoke the old socket
            // nor trigger an upgrade just because its token has expired.
            let live = b"HTTP/1.1 202 Accepted\r\nContent-Length: 9\r\nConnection: close\r\n\r\n{\"seq\":1}";
            socket.get_mut().write_all(live).await.unwrap();
            while !matches!(events.recv().await.unwrap(), Progress::Snapshot(_)) {}
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(3)).await;
            tokio::time::resume();
            let mut socket = receipt_get(&listener, &path, &fresh).await.unwrap();
            confirm_worker_alive(&mut worker).await.unwrap();
            drop(worker);
            let pending = execution
                .pending_worker(&gateway, expired, session, native.generation, &id)
                .unwrap();
            assert!(pending.wait_for_exit().await);
            socket.get_mut().write_all(live).await.unwrap();
            let mut replacement =
                accept_worker_grant(&listener, session, &env, &fresh, Some(&id)).await;
            confirm_worker_alive(&mut replacement).await.unwrap();
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(3)).await;
            tokio::time::resume();
            let mut socket = receipt_get(&listener, &path, &fresh).await.unwrap();
            let result = json!({"session_id":session,"turn_id":id,"response":"finished once"});
            reply(&mut socket, "application/json", &result.to_string()).await;
        };
        let ((), result) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(
                server,
                submission.lookup_result(
                    &client,
                    Some(&progress),
                    submission.worker_repair(),
                    ProgressOffset::default()
                )
            )
        })
        .await?;
        if same_identity && !denied {
            assert!(matches!(result?, TurnOutcome::Finished(r) if r.response == "finished once"));
        } else {
            let err = result
                .err()
                .expect("must stop on identity change or access denial");
            assert!(!format!("{err:#}").contains("signature"));
            if denied {
                assert!(err.to_string().contains("access expired or was denied"));
            }
            assert_unknown(err);
        }
    }
    Ok(())
}
