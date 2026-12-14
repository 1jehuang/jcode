use super::*;
use crate::message::{Message, StreamEvent};
use crate::provider::Provider;
use futures::StreamExt;
use jcode_serverless::gateway::{CLIENT_ENV_HEADER, SUPERSEDE_STALE_TURN_HEADER, TURN_ID_HEADER};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[test]
fn only_unambiguous_terminal_200_can_authorize_resume() {
    let id = uuid::Uuid::new_v4().to_string();
    let token = json!({"handoff":id}).to_string();
    assert!(TurnOutcome::parse(StatusCode::ACCEPTED, &token).is_err());
    for body in [
        r#"{"handoff":"invalid"}"#.to_owned(),
        json!({"handoff":id,"response":"ambiguous"}).to_string(),
        format!(r#"{{"handoff":"{id}","handoff":"{id}"}}"#),
        "{}".to_owned(),
    ] {
        assert!(TurnOutcome::parse(StatusCode::OK, &body).is_err());
    }
}

async fn next_request(listener: &TcpListener) -> (BufReader<TcpStream>, String) {
    loop {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            if socket.read_line(&mut headers).await.unwrap_or_default() == 0 {
                break;
            }
        }
        if headers.starts_with("POST ") || headers.starts_with("GET /health ") {
            return (socket, headers);
        }
        // Progress polling races the response headers and may be abandoned.
        assert!(headers.is_empty() || headers.contains("/progress "));
    }
}

fn header<'a>(headers: &'a str, name: &str) -> &'a str {
    headers
        .lines()
        .filter_map(|line| line.split_once(": "))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .unwrap()
        .1
}

async fn reply(socket: &mut BufReader<TcpStream>, mime: &str, body: &str) {
    socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn standalone_turn_cannot_resume_even_on_a_valid_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let server = async {
        let (mut socket, headers) = next_request(&listener).await;
        assert!(!headers.contains("x-jcode-handoff"));
        reply(
            &mut socket,
            "application/json",
            &json!({"handoff":uuid::Uuid::new_v4().to_string()}).to_string(),
        )
        .await;
    };
    let ((), result) = tokio::join!(
        server,
        send_turn(&gateway, "standalone", "grant", "anthropic", "hello")
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("unsolicited handoff")
    );
}

#[tokio::test]
async fn native_turn_reattaches_across_json_and_sse_handoffs() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", listener.local_addr().unwrap()),
        grant: "grant".to_string(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        served_account: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(std::env::current_dir().unwrap()),
    };
    provider.set_session_id("rolling_session");
    let server = async {
        let mut previous = None;
        let mut original = Vec::new();
        let mut id = String::new();
        let mut token = String::new();
        for stage in 0..3 {
            let (mut worker, headers) = next_request(&listener).await;
            assert!(headers.starts_with("POST /v1/sessions/rolling_session/worker "));
            assert_eq!(
                header(&headers, CLIENT_ENV_HEADER),
                provider.execution.client_env.to_string()
            );
            assert_eq!(header(&headers, GRANT_HEADER), "grant");
            worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            if let Some(mut old) = previous.replace(worker) {
                assert_eq!(old.read_line(&mut String::new()).await.unwrap(), 0);
            }
            if stage == 0 {
                let (mut health, headers) = next_request(&listener).await;
                assert!(headers.starts_with("GET /health "));
                reply(
                    &mut health,
                    "application/json",
                    r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#,
                )
                .await;
            }
            let (mut socket, headers) = next_request(&listener).await;
            assert_eq!(header(&headers, "x-jcode-handoff"), "v1");
            assert_eq!(header(&headers, GRANT_HEADER), "grant");
            let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            if stage == 0 {
                assert!(headers.starts_with("POST /v1/sessions/rolling_session/turn "));
                assert!(!headers.contains("x-jcode-resume"));
                original = body;
                id = header(&headers, TURN_ID_HEADER).to_owned();
            } else {
                assert!(headers.starts_with("POST /v1/sessions/rolling_session/resume "));
                assert_eq!(header(&headers, "x-jcode-resume"), token);
                assert_eq!(header(&headers, TURN_ID_HEADER), id);
                assert!(!headers.contains(SUPERSEDE_STALE_TURN_HEADER));
                assert_eq!(body, original);
            }
            token = uuid::Uuid::new_v4().to_string();
            let handoff = json!({"handoff":token}).to_string();
            if stage == 0 {
                reply(&mut socket, "application/json", &handoff).await;
            } else {
                let (text, body) = if stage == 1 {
                    ("before", handoff)
                } else {
                    (
                        "after",
                        json!({"response":"after!","served_account":"claude:test"}).to_string(),
                    )
                };
                let progress = json!({"type":"progress","events":[{"kind":"text","text":text}]});
                let end = json!({"type":"end","status":"200 OK","body":body});
                reply(
                    &mut socket,
                    "text/event-stream",
                    &format!("data: {progress}\n\ndata: {end}\n\n"),
                )
                .await;
            }
        }
    };
    let client = async {
        let mut stream = provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap();
        for expected in ["before", "after", "!"] {
            assert!(
                matches!(stream.next().await.unwrap().unwrap(),StreamEvent::TextDelta(text) if text == expected)
            );
        }
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::MessageEnd { .. }
        ));
        assert_eq!(
            provider.served_account.lock().unwrap().as_deref(),
            Some("claude:test")
        );
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stop_during_handoff_prevents_continuation_submission() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let session = "rolling_cancel_session";
    let id = uuid::Uuid::new_v4().to_string();
    let turn = Submission {
        gateway_url: &gateway,
        session_id: session,
        grant: "grant",
        turn_id: &id,
        request: TurnRequest {
            plan_title: None,
            provider: "anthropic".into(),
            prompt: "hello".into(),
            context: None,
        },
        native: None,
        supersede_stale: false,
        cancel: cancellation::register(
            &build_client(&gateway, None).unwrap(),
            &gateway,
            session,
            "grant",
            &id,
        ),
    };
    crate::turn_cancel_registry::remote::fire(session);
    let token = uuid::Uuid::new_v4().to_string();
    let result = turn.attempt(Some(&token)).await;
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("cancelled before remote submission")
    );
    let (mut cancel, headers) =
        tokio::time::timeout(Duration::from_secs(5), next_request(&listener))
            .await
            .unwrap();
    assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turns/{id}/cancel ")));
    assert_eq!(header(&headers, GRANT_HEADER), "grant");
    reply(&mut cancel, "application/json", "{}").await;
}
