use super::receipt_tests::accept_worker;
use super::*;
use crate::auth::test_sandbox::AuthTestSandbox;
use crate::provider::EventStream;
use tokio::time::{advance, pause, resume, timeout};

struct Preflight {
    listener: TcpListener,
    events: EventStream,
    client_env: String,
    // Recovery must rotate even a worker whose socket still appears healthy.
    _worker: BufReader<TcpStream>,
    _home: AuthTestSandbox,
}

impl Preflight {
    async fn start(session: &str, messages: &[Message]) -> Self {
        let home = AuthTestSandbox::new().unwrap();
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
        provider.set_session_id(session);
        let client_env = provider.execution.client_env.to_string();
        let (worker, events) = tokio::join!(
            accept_worker(&listener, session, &client_env),
            provider.complete(messages, &[], "test system", None)
        );
        Self {
            listener,
            events: events.unwrap(),
            client_env,
            _worker: worker,
            _home: home,
        }
    }

    async fn health(&self) -> BufReader<TcpStream> {
        let (socket, headers) = next_request(&self.listener).await;
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        assert!(
            headers.starts_with("GET /health "),
            "{:?}",
            headers.lines().next()
        );
        socket
    }

    async fn recover_health(&mut self, seconds: u64) {
        let mut healthy = self.retry_health(seconds).await;
        reply(
            &mut healthy,
            "application/json",
            r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#,
        )
        .await;
    }

    async fn expect_retry(&mut self) {
        assert!(matches!(
            self.events.next().await.unwrap().unwrap(),
            StreamEvent::ConnectionPhase { .. }
        ));
        assert!(matches!(self.events.next().await.unwrap().unwrap(),
            StreamEvent::StatusDetail { detail } if !detail.trim().is_empty()));
    }

    async fn retry_health(&mut self, seconds: u64) -> BufReader<TcpStream> {
        self.expect_retry().await;
        // Freeze only the backoff. Let real socket I/O run without Tokio's
        // automatic time jumps racing HTTP and worker handshake timeouts.
        pause();
        let early = Duration::from_secs(seconds) - Duration::from_millis(250);
        assert!(
            timeout(early, self.listener.accept()).await.is_err(),
            "retried before {seconds}s"
        );
        advance(Duration::from_millis(300)).await;
        resume();
        timeout(Duration::from_secs(1), self.health())
            .await
            .expect("gateway was not probed after backoff")
    }

    async fn terminal_error(&mut self) -> anyhow::Error {
        let error = timeout(Duration::from_secs(1), self.events.next())
            .await
            .expect("preflight failed to stop before the next retry")
            .unwrap()
            .unwrap_err();
        assert!(self.events.next().await.is_none());
        // Even after a full backoff, there must not be a delayed probe,
        // worker attachment, turn submission, or cancel for a nonexistent ID.
        pause();
        advance(Duration::from_secs(21)).await;
        resume();
        assert!(
            timeout(Duration::from_millis(50), next_request(&self.listener))
                .await
                .is_err()
        );
        error
    }
}

async fn reject_health(mut socket: BufReader<TcpStream>, status: StatusCode) {
    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    socket
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn only_legacy_gateways_get_a_parallel_progress_request() {
    for stream in [true, false] {
        let session = if stream {
            "push-progress"
        } else {
            "poll-progress"
        };
        let mut turn = Preflight::start(session, &[Message::user("hello")]).await;
        let mut caps = vec![
            "turn_context.v1",
            "turns.cancel.v1",
            "turns.progress.v1",
            "env.sandbox.v1",
        ];
        if stream {
            caps.push("turns.stream.v1");
        }
        let mut health = turn.health().await;
        reply(
            &mut health,
            "application/json",
            &json!({"capabilities":caps}).to_string(),
        )
        .await;
        let mut post = None;
        let mut polls = 0;
        for _ in 0..if stream { 1 } else { 2 } {
            let (socket, _) = timeout(Duration::from_secs(3), turn.listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut socket = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(socket.read_line(&mut headers).await.unwrap(), 0);
            }
            assert!(!headers.to_ascii_lowercase().contains("authorization:"));
            assert!(!headers.contains("env.sandbox.v1"));
            if headers.starts_with("POST ") {
                assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
                let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
                socket.read_exact(&mut body).await.unwrap();
                assert!(post.replace(socket).is_none());
            } else {
                assert!(headers.starts_with("GET ") && headers.contains("/progress "));
                polls += 1;
                reply(&mut socket, "application/json", r#"{"seq":1,"text":"ok"}"#).await;
            }
        }
        let mut post = post.unwrap();
        if stream {
            // Leave the POST awaiting headers for more than two legacy ticks.
            assert!(
                timeout(Duration::from_millis(350), turn.listener.accept())
                    .await
                    .is_err()
            );
            let end = json!({"type":"end","status":"200 OK","body":r#"{"response":"ok"}"#});
            reply(&mut post, "text/event-stream", &format!("data: {end}\n\n")).await;
        } else {
            assert_eq!(polls, 1);
            reply(&mut post, "application/json", r#"{"response":"ok"}"#).await;
        }
        let mut ends = 0;
        while let Some(event) = turn.events.next().await {
            if matches!(event.unwrap(), StreamEvent::MessageEnd { .. }) {
                ends += 1;
            }
        }
        assert_eq!(ends, 1);
    }
}

#[tokio::test]
async fn network_hint_rechecks_gateway_before_backoff_and_is_not_proof_of_recovery() {
    use crate::network_retry::test_hooks::{TestNetworkHooks, with_test_network_hooks};
    use std::sync::Arc;
    let home = AuthTestSandbox::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let session = "preflight-hint";
    let worker = exec_worker::ExecutionWorker::new(home.root().to_owned());
    worker.set_session_id(session);
    let env = worker.client_env.to_string();
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let native = NativeTurn {
        local_input: None,
        execution: &worker,
        generation: worker.generation(),
        progress: &tx,
        grant_lifecycle: None,
        interleaves: None,
    };
    let (armed, mut waits) = tokio::sync::mpsc::unbounded_channel();
    let mut hooks = TestNetworkHooks::from_probe_sequence(vec![]);
    hooks.probe = Arc::new(|| panic!("do not substitute a public internet probe"));
    hooks.wait = Arc::new(move |delay| {
        let (wake, event) = tokio::sync::oneshot::channel();
        armed.send((delay, wake)).unwrap();
        Box::pin(async move { event.await.unwrap() })
    });
    let server = async {
        let _worker = accept_worker(&listener, session, &env).await;
        for (seconds, hint) in [(2, false), (4, true), (2, true)] {
            let (socket, headers) = next_request(&listener).await;
            assert!(headers.starts_with("GET /health "));
            reject_health(socket, StatusCode::SERVICE_UNAVAILABLE).await;
            let (delay, wake) = waits.recv().await.unwrap();
            assert_eq!(delay, Duration::from_secs(seconds));
            wake.send(hint).unwrap();
        }
        let (mut socket, headers) = next_request(&listener).await;
        assert!(headers.starts_with("GET /health "));
        reply(
            &mut socket,
            "application/json",
            r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#,
        )
        .await;
        let _replacement = accept_worker(&listener, session, &env).await;
        let (mut socket, headers) = next_request(&listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        socket.read_exact(&mut body).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<TurnRequest>(&body).unwrap().prompt,
            "hello"
        );
        reply(&mut socket, "application/json", r#"{"response":"ok"}"#).await;
    };
    let client = with_test_network_hooks(
        hooks,
        send_turn_detailed(
            &url,
            session,
            "grant",
            "anthropic",
            "hello",
            None,
            Some(&native),
        ),
    );
    let ((), result) = timeout(Duration::from_secs(2), async {
        tokio::join!(server, client)
    })
    .await
    .expect("probe waited for the fallback timer");
    assert_eq!(result.unwrap().response, "ok");
}

#[tokio::test]
async fn prolonged_gateway_outage_rechecks_health_before_one_native_submission() {
    let session = "preflight-recovery";
    let messages = [
        Message::user("first prompt"),
        Message::assistant_text("first answer"),
        Message::user_with_images("second prompt", vec![("image/png".into(), "image".into())]),
    ];
    timeout(Duration::from_secs(180), async {
        let mut turn = Preflight::start(session, &messages).await;
        // Lose the first health response, then outlast a short retry budget.
        drop(turn.health().await);
        for seconds in [2, 4, 8, 16, 20] {
            reject_health(
                turn.retry_health(seconds).await,
                StatusCode::SERVICE_UNAVAILABLE,
            )
            .await;
        }
        // The health endpoint can come back before worker upgrades do.
        turn.recover_health(20).await;
        let (mut stalled, headers) = next_request(&turn.listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/worker ")));
        pause();
        advance(Duration::from_secs(16)).await;
        resume();
        turn.recover_health(20).await;
        assert_eq!(stalled.read_line(&mut String::new()).await.unwrap(), 0);
        let _replacement = accept_worker(&turn.listener, session, &turn.client_env).await;
        let (mut socket, headers) = next_request(&turn.listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        socket.read_exact(&mut body).await.unwrap();
        let request: TurnRequest = serde_json::from_slice(&body).unwrap();
        assert_eq!(request.prompt, "second prompt");
        let context = request.context.unwrap();
        assert_eq!(context.system.as_deref(), Some("test system"));
        assert_eq!(context.history, [json!(messages[0]), json!(messages[1])]);
        assert_eq!(context.current_message, Some(json!(messages[2])));
        reply(
            &mut socket,
            "application/json",
            r#"{"response":"recovered"}"#,
        )
        .await;

        let mut text = String::new();
        let mut ends = 0;
        while let Some(event) = turn.events.next().await {
            match event.unwrap() {
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                StreamEvent::MessageEnd { .. } => ends += 1,
                StreamEvent::ConnectionPhase { .. } | StreamEvent::StatusDetail { .. } => {}
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert_eq!(text, "recovered");
        assert_eq!(ends, 1);
        assert!(
            timeout(Duration::from_millis(50), next_request(&turn.listener))
                .await
                .is_err()
        );
    })
    .await
    .expect("native turn did not recover after the gateway became healthy");
}

#[tokio::test]
async fn lost_post_response_after_reconnect_does_not_restart_preflight() {
    timeout(Duration::from_secs(40), async {
        let session = "preflight-lost-response";
        let mut turn = Preflight::start(session, &[Message::user("submit once")]).await;
        reject_health(turn.health().await, StatusCode::BAD_GATEWAY).await;
        turn.recover_health(2).await;
        let _replacement = accept_worker(&turn.listener, session, &turn.client_env).await;
        let (mut socket, headers) = next_request(&turn.listener).await;
        assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        socket.read_exact(&mut body).await.unwrap();
        drop(socket);
        // Drain the one reconnect notice. Only a terminal error may follow.
        turn.expect_retry().await;
        assert_unknown(turn.terminal_error().await);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stop_during_health_backoff_prevents_submission() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};

    timeout(Duration::from_secs(40), async {
        let session = "preflight-stop";
        let mut turn = Preflight::start(session, &[Message::user("do not submit")]).await;
        reject_health(turn.health().await, StatusCode::SERVICE_UNAVAILABLE).await;
        turn.expect_retry().await;
        crate::turn_cancel_registry::remote::fire(session);
        let error = turn.terminal_error().await;
        assert_eq!(turn_stop(&format!("{error:#}")), Some(TurnStop::Cancelled));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn permanent_health_rejection_ends_recovery_without_submission() {
    timeout(Duration::from_secs(40), async {
        let mut turn =
            Preflight::start("preflight-denied", &[Message::user("do not submit")]).await;
        reject_health(turn.health().await, StatusCode::SERVICE_UNAVAILABLE).await;
        reject_health(turn.retry_health(2).await, StatusCode::FORBIDDEN).await;
        let error = turn.terminal_error().await;
        assert_eq!(
            error.downcast_ref::<reqwest::Error>().unwrap().status(),
            Some(StatusCode::FORBIDDEN)
        );
    })
    .await
    .unwrap();
}
