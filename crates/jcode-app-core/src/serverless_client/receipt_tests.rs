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
                "GET /v1/sessions/s/turns/t/{endpoint} HTTP/1.1\r\n{GRANT_HEADER}: grant\r\n\r\n"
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

async fn accept_worker(listener: &TcpListener, session: &str, env: &str) -> BufReader<TcpStream> {
    let (mut socket, headers) = next_request(listener).await;
    assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/worker ")));
    assert_eq!(header(&headers, CLIENT_ENV_HEADER), env);
    assert_eq!(header(&headers, GRANT_HEADER), "grant");
    socket.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
    socket
}

#[tokio::test]
async fn silent_stream_recovers_same_worker_and_emits_each_delta_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", listener.local_addr().unwrap()),
        grant: "grant".into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        served_account: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(std::env::current_dir().unwrap()),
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
            r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#,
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
        let mut lookup = next_lookup(&listener, session, id).await;
        let body = r#"{"seq":2,"text":"hello"}"#;
        lookup.get_mut().write_all(format!("HTTP/1.1 202 Accepted\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let _replacement = accept_worker(&listener, session, &env).await;
        let mut last = next_lookup(&listener, session, id).await;
        let result = json!({"session_id":session,"turn_id":id,"response":"hello!"});
        reply(&mut last, "application/json", &result.to_string()).await;
    };
    let client = async {
        let mut stream = provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap();
        let mut text = String::new();
        let mut details = Vec::new();
        while let Some(event) = stream.next().await {
            match event.unwrap() {
                StreamEvent::TextDelta(delta) => {
                    text.push_str(&delta);
                    if text == "hel" {
                        tokio::time::pause();
                        tokio::time::advance(Duration::from_secs(61)).await;
                        tokio::time::resume();
                    }
                }
                StreamEvent::StatusDetail { detail } => details.push(detail),
                StreamEvent::RetryRollback { .. } => panic!("attempt was replayed"),
                _ => {}
            }
        }
        assert_eq!(text, "hello!");
        assert!(details.iter().any(|d| d.contains("without resending")));
        assert!(details.iter().any(|d| d.contains("Reconnected")));
    };
    tokio::time::timeout(Duration::from_secs(75), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}
