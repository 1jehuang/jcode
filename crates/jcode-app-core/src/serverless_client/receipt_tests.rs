use super::*;
use crate::network_retry::test_hooks::{TestNetworkHooks, with_test_network_hooks};
use std::sync::Arc;

#[tokio::test]
async fn receipt_fixture_accepts_lookup_after_abandoned_progress_connections() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(TcpStream::connect(addr).await.unwrap());
        let send = |endpoint: &'static str| async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            let request = format!(
                "GET /v1/sessions/s/turns/t/{endpoint} HTTP/1.1\r\n{GRANT_HEADER}: grant\r\n{SERVING_MODEL_HEADER}: 1\r\n{RESPONSE_USAGE_HEADER}: 1\r\n{SESSION_API_COST_HEADER}: 1\r\n\r\n"
            );
            client.write_all(request.as_bytes()).await.unwrap();
            client
        };
        let _poll = send("progress").await;
        let result = send("result").await;
        let lookup = next_lookup(&listener, "s", "t").await;
        assert_eq!(
            lookup.get_ref().peer_addr().unwrap(),
            result.local_addr().unwrap()
        );
    })
    .await
    .expect("the queued result GET was not accepted");
}

#[tokio::test]
async fn offline_result_checks_do_not_exhaust_the_online_budget() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let session = "offline-receipt";
    let hooks = TestNetworkHooks::from_probe_sequence([false, true].repeat(12));
    let server = async {
        let id = sever_stream(&listener, session).await;
        // Drop more reads than the whole online budget. Every request must
        // still use the first POST's turn ID, never another POST or resume.
        for _ in 0..12 {
            drop(next_lookup(&listener, session, &id).await);
        }
        let mut socket = next_lookup(&listener, session, &id).await;
        let result = json!({"session_id":session,"turn_id":id,"response":"hello"});
        reply(&mut socket, "application/json", &result.to_string()).await;
    };
    let client = with_test_network_hooks(
        hooks,
        send_turn(&url, session, "grant", "anthropic", "hello"),
    );
    let ((), result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), "hello");
}

#[tokio::test]
async fn unattended_gateway_outage_remains_bounded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let session = "unattended-gateway-outage";
    let server = async {
        let id = sever_stream(&listener, session).await;
        for _ in 0..60 {
            drop(next_lookup(&listener, session, &id).await);
        }
    };
    let client = with_test_network_hooks(
        TestNetworkHooks::from_probe_sequence(vec![true]),
        send_turn(&gateway, session, "grant", "anthropic", "only once"),
    );
    let ((), result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client)
    })
    .await
    .expect("unattended receipt lookup kept retrying");
    assert_unknown(result.unwrap_err());
}

#[tokio::test]
async fn desktop_keeps_its_worker_after_a_long_gateway_only_outage() -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let gateway = format!("http://{}", listener.local_addr()?);
    let session = "desktop-gateway-outage";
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
        reply(
            &mut health,
            "application/json",
            r#"{"capabilities":["turn_context.v1","turns.cancel.v1","turns.stream.v1"]}"#,
        )
        .await;
        let id = sever_stream(&listener, session).await;
        // Public connectivity checks succeed throughout. The original worker
        // stays up until after the old transport budget would abandon it.
        for _ in 0..61 {
            let (socket, headers) = next_lookup_headers(&listener, session, &id).await;
            assert_eq!(header(&headers, "x-jcode-progress-from"), "0:3");
            drop(socket);
        }
        let socket = next_lookup(&listener, session, &id).await;
        drop(worker);
        let pinned = execution
            .pending_worker(&gateway, "grant", session, native.generation, &id)
            .unwrap();
        assert!(pinned.wait_for_exit().await);
        drop(socket);
        // The large result is still unreachable. Only a separate authenticated
        // live probe can let this exact device resume accepting future tools.
        let path = format!("/v1/sessions/{session}/turns/{id}/progress");
        let mut probe = receipt_get(&listener, &path, "grant").await?;
        reply(&mut probe, "application/json", r#"{"committed":true}"#).await;
        let path_result = format!("/v1/sessions/{session}/turns/{id}/result");
        drop(receipt_get(&listener, &path_result, "grant").await?);
        let mut probe = receipt_get(&listener, &path, "grant").await?;
        reply(
            &mut probe,
            "application/json",
            r#"{"seq":100,"committed":true}"#,
        )
        .await;
        let mut replacement =
            accept_worker_grant(&listener, session, &env, "grant", Some(&id)).await;
        confirm_worker_alive(&mut replacement).await?;
        let (mut last, headers) = next_lookup_headers(&listener, session, &id).await;
        assert_eq!(header(&headers, "x-jcode-progress-from"), "0:3");
        let result = json!({"session_id":session, "turn_id":id, "response":"hello"});
        reply(&mut last, "application/json", &result.to_string()).await;
        Ok::<_, anyhow::Error>(())
    };
    let client = with_test_network_hooks(
        TestNetworkHooks::from_probe_sequence(vec![true]),
        async {
            let run = submit(&gateway, session, "grant", request, Some(&native));
            tokio::pin!(run);
            loop {
                tokio::select! {
                    result = &mut run => break result,
                    event = events.recv() => assert!(matches!(event, Some(Progress::Connection(..) | Progress::Delta { .. }))),
                }
            }
        },
    );
    let (_, result) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(server, client)
    })
    .await??;
    assert_eq!(result.response, "hello");
    Ok(())
}

#[tokio::test]
async fn stop_interrupts_offline_wait_without_retrying_prompt_or_lookup() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let session = "offline-stop";
    let waiting = Arc::new(tokio::sync::Notify::new());
    let signal = waiting.clone();
    let mut hooks = TestNetworkHooks::from_probe_sequence(vec![false]);
    hooks.wait = Arc::new(move |_| {
        signal.notify_one();
        Box::pin(std::future::pending())
    });
    let server = async {
        let id = sever_stream(&listener, session).await;
        drop(next_lookup(&listener, session, &id).await);
        waiting.notified().await;
        crate::turn_cancel_registry::remote::fire(session);
        let (mut socket, headers) = next_request(&listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turns/{id}/cancel ")));
        reply(&mut socket, "application/json", "{}").await;
    };
    let client = with_test_network_hooks(
        hooks,
        send_turn(&url, session, "grant", "anthropic", "hello"),
    );
    let ((), result) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(server, client)
    })
    .await
    .expect("Stop waited for network restoration");
    assert_eq!(
        result.unwrap_err().to_string(),
        jcode_provider_core::recovery::CANCELLED
    );
}

pub(super) async fn accept_worker(
    listener: &TcpListener,
    session: &str,
    env: &str,
) -> BufReader<TcpStream> {
    accept_worker_grant(listener, session, env, "grant", None).await
}

async fn accept_worker_grant(
    listener: &TcpListener,
    session: &str,
    env: &str,
    grant: &str,
    recovery: Option<&str>,
) -> BufReader<TcpStream> {
    let (mut socket, headers) = next_request(listener).await;
    assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/worker ")));
    assert_eq!(header(&headers, CLIENT_ENV_HEADER), env);
    assert_eq!(header(&headers, GRANT_HEADER), grant);
    let turn_headers: Vec<_> = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter_map(|(name, value)| {
            name.eq_ignore_ascii_case(TURN_ID_HEADER)
                .then(|| value.trim())
        })
        .collect();
    assert_eq!(turn_headers, recovery.as_slice());
    socket.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
    socket
}

async fn confirm_worker_alive(socket: &mut BufReader<TcpStream>) -> Result<()> {
    socket
        .get_mut()
        .write_all(b"{\"type\":\"probe_env\",\"id\":1,\"health_only\":true,\"working_dir\":null}\n")
        .await?;
    let mut line = String::new();
    socket.read_line(&mut line).await?;
    let frame: serde_json::Value = serde_json::from_str(&line)?;
    assert_eq!(frame["type"], "env_info");
    assert_eq!(frame["id"], 1);
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Disconnect {
    BeforeHeaders,
    Legacy,
    DifferentTurn,
    UnknownOutcome,
    TerminalConflict,
    TerminalMismatch,
}

#[tokio::test]
async fn tracked_desktop_agent_records_each_post_and_blocks_after_losing_the_result() -> Result<()>
{
    tracked_desktop_disconnect(Disconnect::BeforeHeaders).await
}

#[tokio::test]
async fn lost_stream_with_a_missing_result_checks_the_exact_tool_outcome_in_place() -> Result<()> {
    tracked_desktop_disconnect(Disconnect::UnknownOutcome).await
}

#[tokio::test]
async fn streamed_terminal_conflict_requires_exact_evidence_before_showing_review() -> Result<()> {
    tracked_desktop_disconnect(Disconnect::TerminalConflict).await?;
    tracked_desktop_disconnect(Disconnect::TerminalMismatch).await
}

#[tokio::test]
async fn unrelated_and_legacy_missing_results_stay_unverified_without_replay() -> Result<()> {
    tracked_desktop_disconnect(Disconnect::DifferentTurn).await?;
    tracked_desktop_disconnect(Disconnect::Legacy).await
}

async fn receipt_get(
    listener: &TcpListener,
    path: &str,
    grant: &str,
) -> Result<BufReader<TcpStream>> {
    let mut socket = BufReader::new(listener.accept().await?.0);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(socket.read_line(&mut headers).await?, 0);
    }
    assert!(headers.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
    if path.ends_with("/progress") {
        assert_eq!(header(&headers, "x-jcode-progress-from"), "probe");
    }
    assert_eq!(header(&headers, GRANT_HEADER), grant);
    assert!(!headers.to_ascii_lowercase().contains("authorization:"));
    Ok(socket)
}

async fn missing_result(
    listener: &TcpListener,
    mut socket: BufReader<TcpStream>,
    sid: &str,
    grant: &str,
    turns: &[String],
    disconnect: Disconnect,
) -> Result<()> {
    if matches!(
        disconnect,
        Disconnect::TerminalConflict | Disconnect::TerminalMismatch
    ) {
        let end = json!({
            "type":"end", "status":"409 Conflict",
            "body":"turn execution or persistence failed: hosted turn outcome unknown: hosted turn not replayable: tool outcome unknown: Task: private task"
        });
        reply(
            &mut socket,
            "text/event-stream",
            &format!("data: {end}\n\n"),
        )
        .await;
        if disconnect == Disconnect::TerminalConflict {
            let mut busy =
                receipt_get(listener, &format!("/v1/sessions/{sid}/continuity"), grant).await?;
            busy.get_mut()
                .write_all(
                    b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
        }
    } else {
        socket
            .get_mut()
            .write_all(
                concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n",
                    "X-Jcode-Turn-Result: v1\r\nContent-Length: 9999\r\n\r\n",
                    "data: {\"type\":\"progress\",\"text\":\"partial\"}\n\n",
                )
                .as_bytes(),
            )
            .await?;
        if disconnect == Disconnect::DifferentTurn {
            socket.get_mut().write_all(concat!(
            "data: {\"type\":\"progress\",\"seq\":2,\"events\":[",
            "{\"kind\":\"interleaved\",\"content\":\"confirmed addition\",\"display_role\":\"user\"}]}\n\n"
        ).as_bytes()).await?;
        }
        drop(socket);
        let path = format!("/v1/sessions/{sid}/turns/{}/result", turns[2]);
        let mut lookup = receipt_get(listener, &path, grant).await?;
        lookup
            .get_mut()
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
    }
    if disconnect != Disconnect::Legacy {
        let mut check =
            receipt_get(listener, &format!("/v1/sessions/{sid}/continuity"), grant).await?;
        let failed = if matches!(
            disconnect,
            Disconnect::DifferentTurn | Disconnect::TerminalMismatch
        ) {
            &turns[0]
        } else {
            &turns[2]
        };
        let body = json!({
            "tenant_id":"fixture", "session_id":sid, "provider":"openai",
            "state":"blocked", "reason":"unknown_outcome", "failed_turn_id":failed,
            "revision":turns[1], "committed":[
                {"turn_id":turns[1],"mobile":false,"prompt":"prompt 1","response":"same answer"}
            ]
        });
        reply(&mut check, "application/json", &body.to_string()).await;
    }
    Ok(())
}

fn unscoped_receipt_sandbox() -> Result<crate::auth::test_sandbox::AuthTestSandbox> {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    // These gateways predate tool_scope. Read the sandbox's tool policy now,
    // even if the config cache is still within its previous home's check interval.
    crate::config::invalidate_config_cache();
    Ok(sandbox)
}

async fn tracked_desktop_disconnect(disconnect: Disconnect) -> Result<()> {
    use crate::{agent::Agent, message::Role, session::Session, tool::Registry};
    use jcode_env::EnvVarGuard;
    use jcode_serverless::gateway::{CAP_NATIVE_CONTINUITY_V1, CAP_TURN_STREAM_V1};
    let home = unscoped_receipt_sandbox()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let grant = "fixture:openai:4102444800.synthetic";
    let _env = [
        EnvVarGuard::set("JCODE_TEST_SESSION", "1"),
        EnvVarGuard::set("JCODE_RUNTIME_DIR", home.root().join("runtime")),
        EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "openai"),
        EnvVarGuard::set(SERVERLESS_TENANT_ENV, "fixture"),
        EnvVarGuard::set(SERVERLESS_GRANT_ENV, grant),
        EnvVarGuard::set(SERVERLESS_URL_ENV, &url),
        EnvVarGuard::remove(mobile_relay::READ_ONLY),
        EnvVarGuard::remove("JCODE_MOBILE_EXECUTION"),
    ];
    let provider = Arc::new(ServerlessGatewayProvider {
        inference: None,
        gateway_url: url,
        grant: grant.into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("openai".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(home.root().to_owned()),
    });
    provider.set_model("openai-oauth@work:gpt-future")?;
    let mut agent = Agent::new(provider, Registry::empty());
    let sid = agent.session_id().to_owned();
    let mut caps = vec![
        "turn_context.v1",
        "turns.cancel.v1",
        "exact_route.v1",
        "turn_controls.v1",
        CAP_TURN_STREAM_V1,
    ];
    if disconnect != Disconnect::Legacy {
        caps.push(CAP_NATIVE_CONTINUITY_V1);
    }
    let capabilities = json!({"capabilities": caps}).to_string();
    let gateway = async {
        let mut turns = Vec::<String>::new();
        for index in 0..3 {
            let (mut worker, headers) = next_request(&listener).await;
            assert!(headers.starts_with(&format!("POST /v1/sessions/{sid}/worker ")));
            assert_eq!(header(&headers, GRANT_HEADER), grant);
            worker
                .get_mut()
                .write_all(
                    concat!(
                        "HTTP/1.1 101 Switching Protocols\r\n",
                        "Upgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await?;
            let (mut health, headers) = next_request(&listener).await;
            assert!(headers.starts_with("GET /health "));
            reply(&mut health, "application/json", &capabilities).await;
            let (mut socket, headers) = next_request(&listener).await;
            assert!(headers.starts_with(&format!("POST /v1/sessions/{sid}/turn ")));
            assert_eq!(header(&headers, GRANT_HEADER), grant);
            assert!(!headers.contains(SUPERSEDE_STALE_TURN_HEADER));
            assert!(!headers.to_ascii_lowercase().contains("x-jcode-resume:"));
            let turn = header(&headers, TURN_ID_HEADER).to_owned();
            assert!(!turns.contains(&turn));
            if let Some(previous) = turns.last().filter(|_| disconnect != Disconnect::Legacy) {
                assert_eq!(header(&headers, "x-jcode-continuity-revision"), previous);
            } else {
                assert!(
                    !headers
                        .to_ascii_lowercase()
                        .contains("x-jcode-continuity-revision:")
                );
            }
            turns.push(turn);
            let mut body = vec![0; header(&headers, "content-length").parse()?];
            socket.read_exact(&mut body).await?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body)?["prompt"],
                format!("prompt {index}")
            );
            assert!(continuity::admit(&Session::load(&sid)?, "serverless").is_err());
            if index < 2 {
                reply(
                    &mut socket,
                    "application/json",
                    r#"{"response":"same answer"}"#,
                )
                .await;
            } else if disconnect != Disconnect::BeforeHeaders {
                missing_result(&listener, socket, &sid, grant, &turns, disconnect).await?;
            } else {
                // The POST was fully read but no headers came back. The client
                // checks the original turn with a read-only GET, never a resend.
                drop(socket);
                let path = format!("/v1/sessions/{sid}/turns/{}/result", turns[2]);
                let mut lookup = receipt_get(&listener, &path, grant).await?;
                lookup
                    .get_mut()
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                drop(lookup);
                let mut check =
                    receipt_get(&listener, &format!("/v1/sessions/{sid}/continuity"), grant)
                        .await?;
                let body = json!({
                    "tenant_id":"fixture", "session_id":sid, "provider":"openai",
                    "state":"blocked", "reason":"unknown_outcome", "failed_turn_id":turns[0],
                    "revision":turns[1], "committed":[
                        {"turn_id":turns[1],"mobile":false,"prompt":"prompt 1","response":"same answer"}
                    ]
                });
                reply(&mut check, "application/json", &body.to_string()).await;
            }
            // Otherwise the last POST is fully read, with no response headers.
        }
        Ok::<_, anyhow::Error>(turns)
    };
    let desktop = async {
        agent.run_once_capture("prompt 0").await?;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        agent
            .run_once_streaming_mpsc("prompt 1", vec![], None, tx.clone())
            .await?;
        let error = agent
            .run_once_streaming_mpsc("prompt 2", vec![], None, tx)
            .await
            .unwrap_err();
        if disconnect != Disconnect::BeforeHeaders {
            let message = format!("{error:#}");
            assert!(!message.contains("private task"));
            if matches!(
                disconnect,
                Disconnect::UnknownOutcome | Disconnect::TerminalConflict
            ) {
                assert_eq!(message, UNKNOWN_TOOL_OUTCOME);
            } else if disconnect == Disconnect::TerminalMismatch {
                assert_eq!(message, UNVERIFIED);
            } else {
                assert!(
                    message.contains("no matching result was saved"),
                    "{message}"
                );
            }
            assert!(!message.contains(&sid) && !message.contains(grant));
            assert_unknown(error);
        }
        assert!(
            agent.claim_server_turn().is_err(),
            "an unconfirmed request cannot be overwritten"
        );
        Ok::<_, anyhow::Error>(())
    };
    let (turns, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(gateway, desktop)
    })
    .await??;
    let mut saved = Session::load(&sid)?;
    let chat: Vec<_> = saved
        .messages
        .iter()
        .filter(|m| !m.has_context_display_role())
        .collect();
    let mut expected = vec![
        "prompt 0",
        "same answer",
        "prompt 1",
        "same answer",
        "prompt 2",
    ];
    if disconnect == Disconnect::DifferentTurn {
        expected.push("confirmed addition");
    }
    assert_eq!(
        chat.iter().map(|m| m.content_preview()).collect::<Vec<_>>(),
        expected
    );
    for (index, turn) in turns.iter().take(2).enumerate() {
        assert_eq!(chat[2 * index + 1].role, Role::Assistant);
        assert_eq!(
            chat[2 * index + 1].id,
            format!("message_hosted_{turn}_reply")
        );
    }
    if matches!(
        disconnect,
        Disconnect::UnknownOutcome | Disconnect::TerminalConflict
    ) {
        let code = unknown_turn_code(&sid).expect("local review code before reopening");
        assert!(unknown_turn_warning(&sid).unwrap().contains(&code));
    } else {
        assert!(unknown_turn_code(&sid).is_none());
    }
    if disconnect != Disconnect::BeforeHeaders {
        assert!(continuity::admit(&saved, "serverless").is_err());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
        if disconnect != Disconnect::DifferentTurn {
            return Ok(());
        }
    }
    let before = saved.messages.len();
    let mut recovery = continuity::Recovery::open(&saved, "serverless")?.expect("tracked session");
    let receipt = async {
        // next_request only recognizes POST and health. The very next request
        // after losing the response must instead be the read-only lookup.
        let mut socket =
            receipt_get(&listener, &format!("/v1/sessions/{sid}/continuity"), grant).await?;
        let committed = turns
            .iter()
            .enumerate()
            .map(|(i, turn)| {
                json!({
                    "turn_id": turn, "mobile": false,
                    "prompt": format!("prompt {i}"), "response": "same answer"
                })
            })
            .collect::<Vec<_>>();
        let body = json!({
            "tenant_id": "fixture", "session_id": sid, "state": "ready",
            "revision": turns.last(), "committed": committed
        });
        reply(&mut socket, "application/json", &body.to_string()).await;
        Ok::<_, anyhow::Error>(())
    };
    let ((), check) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::try_join!(receipt, recovery.check())
    })
    .await??;
    assert!(recovery.apply(&mut saved, check)?.changed);
    drop(recovery);
    let reopened = Session::load(&sid)?;
    assert_eq!(reopened.messages.len(), before + 1);
    assert_eq!(
        reopened.messages[before].id,
        format!("message_hosted_{}_reply", turns[2])
    );
    assert!(continuity::admit(&reopened, "serverless")?.is_some());
    Ok(())
}

#[tokio::test]
async fn live_account_updates_daemon_before_end_without_repinning_oauth() -> Result<()> {
    use crate::{agent::Agent, message::Role, protocol::ServerEvent, tool::Registry};
    use jcode_provider_core::ResolvedCredential;
    let sandbox = unscoped_receipt_sandbox()?;
    // The legacy fixture below has a bare test grant, not a desktop tenant.
    let _provider = jcode_env::EnvVarGuard::remove(SERVERLESS_PROVIDER_ENV);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider = Arc::new(ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", listener.local_addr()?),
        grant: "grant".into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("openai".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(sandbox.root().to_owned()),
    });
    provider.set_model("openai-oauth@work:gpt-future")?;
    provider.lock_selection().allow_account_failover = true;
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    agent.add_message(Role::User, Message::user("hi").content);
    let session = agent.session_id().to_owned();
    let lease = agent.claim_server_turn()?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let exchange = async {
        let _worker = accept_worker(
            &listener,
            &session,
            &provider.execution.client_env.to_string(),
        )
        .await;
        let (mut health, _) = next_request(&listener).await;
        reply(&mut health, "application/json", r#"{"capabilities":["turn_context.v1","turns.cancel.v1","exact_route.v1","turn_controls.v1"]}"#).await;
        let (mut socket, headers) = next_request(&listener).await;
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        socket.read_exact(&mut body).await?;
        let request: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(header(&headers, SERVING_MODEL_HEADER), "1");
        assert_eq!(header(&headers, RESPONSE_USAGE_HEADER), "1");
        assert_eq!(header(&headers, SESSION_API_COST_HEADER), "1");
        assert_eq!(request["context"]["route"]["model"], "gpt-future");
        assert_eq!(
            request["context"]["route"]["api_method"],
            "openai-oauth@work"
        );
        socket
            .get_mut()
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await?;
        for (seq, key, credential, label) in [
            (1, "openai:work", ResolvedCredential::Oauth, Some("work")),
            (2, "openai-api", ResolvedCredential::ApiKey, None),
        ] {
            let mut frame = json!({"type":"progress", "seq":seq, "served_account":key,
                "served_model":"gpt-actual-2099", "input_tokens":2048, "output_tokens":550});
            if credential == ResolvedCredential::ApiKey {
                frame["session_api_cost"] = json!({"nanos":"12345","partial":true});
            }
            socket
                .get_mut()
                .write_all(format!("data: {frame}\n\n").as_bytes())
                .await?;
            // Wait for the actual daemon event before permitting the next frame.
            loop {
                let event = rx
                    .recv()
                    .await
                    .expect("stream closed before route notification");
                if let ServerEvent::ModelChanged {
                    id,
                    model,
                    provider_name,
                    resolved_credential,
                    provider_oauth_account_label,
                    ..
                } = event
                {
                    assert_eq!(id, 0);
                    assert_eq!(model, "gpt-future");
                    assert_eq!(provider_name.as_deref(), Some("serverless"));
                    assert_eq!(resolved_credential, Some(credential));
                    assert_eq!(provider_oauth_account_label.as_deref(), label);
                    break;
                }
            }
            // No end frame yet. An actual account switch must refresh the
            // model even when both credentials serve the same snapshot.
            loop {
                let event = rx
                    .recv()
                    .await
                    .expect("stream closed before model notification");
                if let ServerEvent::UpstreamProvider {
                    provider: family,
                    model: Some(model),
                    ..
                } = event
                {
                    assert_eq!(family, "openai");
                    assert_eq!(model, "gpt-actual-2099");
                    assert_eq!(provider.serving_model().as_deref(), Some(model.as_str()));
                    assert_eq!(
                        provider.session_api_cost(&session),
                        (credential == ResolvedCredential::ApiKey).then_some(SessionApiCost {
                            nanos: 12345,
                            partial: true
                        })
                    );
                    break;
                }
            }
        }
        let body = json!({"response":"ok", "served_account":"openai-api", "served_model":"gpt-actual-2099",
            "session_api_cost":{"nanos":"33333","partial":false},
            "response_usage":{"input_tokens":100,"output_tokens":7,"cache_read_input_tokens":80,
            "cache_creation_input_tokens":5,"input_includes_cache":true}}).to_string();
        let end = json!({"type":"end", "status":"200 OK", "body":body});
        socket
            .get_mut()
            .write_all(format!("data: {end}\n\n").as_bytes())
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(
            exchange,
            agent.continue_turn_after_failover(&lease, None, tx)
        )
    })
    .await??;
    let mut reports = vec![];
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, ServerEvent::ModelChanged { .. }));
        if let ServerEvent::TokenUsage {
            input,
            output,
            response_only,
            prompt_tokens,
            cache_read_input,
            cache_creation_input,
            pricing,
            ..
        } = event
        {
            assert!(response_only);
            reports.push((
                input,
                output,
                prompt_tokens,
                cache_read_input,
                cache_creation_input,
                pricing,
            ));
        }
    }
    assert_eq!(reports, [(100, 7, Some(100), Some(80), Some(5), None)]);
    let stored = crate::session::Session::load(&session)?.token_usage_totals();
    assert!(stored.partial);
    assert_eq!(stored.prompt_tokens(), None);
    assert_eq!(stored.observed_prompt_tokens(), Some(100));
    assert!(
        agent
            .get_history()
            .iter()
            .all(|row| row.response_stats.is_none())
    );
    assert_eq!(stored.output_tokens, 7);
    assert_eq!(stored.metered_cost_nanos, None);
    assert_eq!(
        provider.session_api_cost(&session),
        Some(SessionApiCost {
            nanos: 33333,
            partial: false
        })
    );
    assert_eq!(
        provider.active_resolved_credential(),
        Some(ResolvedCredential::ApiKey)
    );
    assert_eq!(
        provider.active_route_api_method().as_deref(),
        Some("openai-oauth@work")
    );
    assert_eq!(
        agent.session_route_api_method().as_deref(),
        Some("openai-oauth@work")
    );
    assert!(provider.automatic_account_failover());
    assert_eq!(provider.model(), "gpt-future");
    assert_eq!(provider.serving_model().as_deref(), Some("gpt-actual-2099"));
    Ok(())
}

#[tokio::test]
async fn silent_stream_recovers_same_worker_and_emits_each_delta_once() {
    let home = unscoped_receipt_sandbox().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", listener.local_addr().unwrap()),
        grant: "grant".into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(home.root().to_owned()),
    };
    let session = "pending-reconnect";
    provider.set_session_id(session);
    let env = provider.execution.client_env.to_string();
    let server = async {
        let worker = accept_worker(&listener, session, &env).await;
        let (mut health, headers) = next_request(&listener).await;
        assert!(headers.starts_with("GET /health "));
        reply(
            &mut health,
            "application/json",
            r#"{"capabilities":["turn_context.v1","turns.cancel.v1","turns.stream.v1"]}"#,
        )
        .await;
        let (mut stream, headers) = next_request(&listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
        let id = header(&headers, TURN_ID_HEADER);
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        stream.read_exact(&mut body).await.unwrap();
        // Lose the reverse channel and leave the downstream TCP stream
        // silently open (no EOF), as happens on a failed route change.
        drop(worker);
        stream.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Jcode-Turn-Result: v1\r\n\r\ndata: {\"type\":\"progress\",\"text\":\"hel\"}\n\n").await.unwrap();
        // Fast offline failures exhaust every passive probe before the SSE
        // goes idle. Only the later /result 202 can authorize an upgrade.
        let turn = format!("/v1/sessions/{session}/turns/{id}");
        tokio::time::pause();
        for _ in 0..7 {
            drop(
                receipt_get(&listener, &format!("{turn}/progress"), "grant")
                    .await
                    .unwrap(),
            );
        }
        let (mut lookup, headers) = next_lookup_headers(&listener, session, id).await;
        assert_eq!(header(&headers, "x-jcode-progress-from"), "0:3");
        tokio::time::resume();
        let body = r#"{"seq":2,"text":"lo","served_model":"claude-snapshot","input_tokens":5000,"output_tokens":3500,"session_api_cost":{"nanos":"123"}}"#;
        lookup.get_mut().write_all(format!("HTTP/1.1 202 Accepted\r\nx-jcode-progress-from: 0:3\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let mut replacement =
            accept_worker_grant(&listener, session, &env, "grant", Some(id)).await;
        confirm_worker_alive(&mut replacement).await.unwrap();
        let (mut last, headers) = next_lookup_headers(&listener, session, id).await;
        assert_eq!(header(&headers, "x-jcode-progress-from"), "0:5");
        let result = json!({"session_id":session,"turn_id":id,"response":"hello!","served_model":"claude-snapshot",
            "session_api_cost":{"nanos":"456","partial":true}});
        reply(&mut last, "application/json", &result.to_string()).await;
    };
    let client = async {
        let mut stream = provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap();
        let mut text = String::new();
        let mut details = Vec::new();
        let mut models = Vec::new();
        while let Some(event) = stream.next().await {
            match event.unwrap() {
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                StreamEvent::StatusDetail { detail } => details.push(detail),
                StreamEvent::ResolvedModel { model } => {
                    assert_eq!(
                        text, "hel",
                        "pending snapshot precedes the recovered suffix"
                    );
                    models.push(model);
                    assert_eq!(
                        provider.session_api_cost(session),
                        Some(SessionApiCost {
                            nanos: 123,
                            partial: false
                        })
                    );
                }
                StreamEvent::RetryRollback { .. } => panic!("attempt was replayed"),
                StreamEvent::TokenUsage { .. } | StreamEvent::InputIncludesCache(_) => {
                    panic!("legacy pending estimates settled")
                }
                _ => {}
            }
        }
        assert_eq!(text, "hello!");
        assert_eq!(models, ["claude-snapshot"]);
        assert_eq!(provider.serving_provider().as_deref(), Some("anthropic"));
        assert_eq!(provider.serving_model().as_deref(), Some("claude-snapshot"));
        assert_eq!(provider.serving_account_key(), None);
        assert_eq!(
            provider.session_api_cost(session),
            Some(SessionApiCost {
                nanos: 456,
                partial: true
            })
        );
        assert!(details.iter().any(|d| d.contains("without resending")));
        assert!(details.iter().any(|d| d.contains("Reconnected")));
    };
    tokio::time::timeout(Duration::from_secs(75), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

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
