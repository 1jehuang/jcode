use super::*;
use crate::message::{Message, StreamEvent};
use crate::provider::Provider;
use futures::StreamExt;
use jcode_serverless::gateway::{
    CAPABILITIES_HEADER, CLIENT_ENV_HEADER, SUPERSEDE_STALE_TURN_HEADER, TURN_ID_HEADER,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[path = "account_refusal_tests.rs"]
mod account_refusal_tests;
#[path = "preflight_tests.rs"]
mod preflight_tests;
#[path = "receipt_tests.rs"]
mod receipt_tests;

#[tokio::test]
async fn sandbox_headers_are_request_local_and_only_for_the_canonical_initial_post() {
    use reqwest::header::{AUTHORIZATION, HeaderValue};
    let (client, post, _) = turn_post(
        DEFAULT_SERVERLESS_URL,
        "native",
        PostKind::Initial,
        false,
        || {
            let mut bearer = HeaderValue::from_static("Bearer synthetic-key");
            bearer.set_sensitive(true);
            Some(bearer)
        },
    )
    .unwrap();
    let post = post.build().unwrap();
    assert_eq!(post.method(), reqwest::Method::POST);
    assert_eq!(
        post.url().as_str(),
        "https://runtime.jcode.sh/v1/sessions/native/turn"
    );
    assert_eq!(
        post.headers()[CAPABILITIES_HEADER],
        "turns.v1,turns.recovery.v1,env.sandbox.v1"
    );
    assert_eq!(post.headers()[AUTHORIZATION], "Bearer synthetic-key");
    assert!(post.headers()[AUTHORIZATION].is_sensitive());
    assert!(!format!("{post:?}").contains("synthetic-key"));
    let other = client
        .get("https://runtime.jcode.sh/v1/sessions/native/turns/id/result")
        .build()
        .unwrap();
    assert!(!other.headers().contains_key(AUTHORIZATION));
    assert!(!other.headers().contains_key(CAPABILITIES_HEADER));

    for (url, session, resumed) in [
        (DEFAULT_SERVERLESS_URL, "native", true),
        (DEFAULT_SERVERLESS_URL, "native?signature=custom", false),
        ("https://runtime.jcode.sh/", "native", false),
        ("https://runtime.jcode.sh?sig=custom", "native", false),
        ("https://runtime.jcode.sh.example", "native", false),
    ] {
        let (_, post, _) = turn_post(
            url,
            session,
            if resumed {
                PostKind::Resume
            } else {
                PostKind::Initial
            },
            false,
            || panic!("unexpected login lookup"),
        )
        .unwrap();
        let post = post.build().unwrap();
        if resumed {
            assert_eq!(post.url().path(), "/v1/sessions/native/resume");
        }
        assert_eq!(
            post.headers()[CAPABILITIES_HEADER],
            "turns.v1,turns.recovery.v1"
        );
        assert!(!post.headers().contains_key(AUTHORIZATION));
    }
    assert!(
        turn_post(
            DEFAULT_SERVERLESS_URL,
            "native",
            PostKind::WithoutDevice,
            false,
            || None
        )
        .is_err()
    );
    let (_, offline, _) = turn_post(
        DEFAULT_SERVERLESS_URL,
        "native",
        PostKind::WithoutDevice,
        true,
        || Some(HeaderValue::from_static("Bearer fixture")),
    )
    .unwrap();
    let offline = offline.build().unwrap();
    assert!(offline.headers().contains_key(AUTHORIZATION));
    assert_eq!(offline.url().path(), "/v1/sessions/native/scoped-turn");
    let (_, ordinary, _) = turn_post(
        DEFAULT_SERVERLESS_URL,
        "native",
        PostKind::Initial,
        false,
        || None,
    )
    .unwrap();
    let ordinary = ordinary.build().unwrap();
    assert!(!ordinary.headers().contains_key(AUTHORIZATION));
    assert_eq!(
        ordinary.headers()[CAPABILITIES_HEADER],
        "turns.v1,turns.recovery.v1"
    );
}

#[tokio::test(start_paused = true)]
async fn interleaves_wake_on_enqueue_but_only_unsent_input_stays_cancellable() {
    use jcode_agent_runtime::{InterruptSignal, SoftInterruptQueue, SoftInterruptSource};
    let session = "interleave-signal";
    let queue = SoftInterruptQueue::default();
    let control = crate::server::SessionControlHandle::cancel_only(
        session,
        queue.clone(),
        InterruptSignal::new(),
    );
    let fwd = InterleaveForwarder::new(queue.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = build_client(&url, None).unwrap();
    assert!(control.queue_soft_interrupt(
        "other".into(),
        vec![],
        false,
        SoftInterruptSource::System
    ));
    {
        let run = fwd.run(&client, &url, session, "grant", "t");
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        crate::wait_registry::notify_user_input("not-this-turn");
        assert!(futures::poll!(&mut run).is_pending());
        assert!(control.queue_soft_interrupt_with_id(
            "course correction".into(),
            vec![("image/png".into(), "data".into())],
            false,
            SoftInterruptSource::User,
            Some("m1".into())
        ));
        assert!(futures::poll!(&mut run).is_pending());
        assert_eq!(control.pending_soft_interrupt_count(), 1);
        assert_eq!(fwd.sent.lock().unwrap()[0].content, "course correction");
        // Dropping during a request cannot prove the gateway didn't consume
        // it. Leave only the second, unprocessed input in the local queue.
        assert!(control.queue_soft_interrupt(
            "second".into(),
            vec![],
            false,
            SoftInterruptSource::User
        ));
    }
    let first = fwd.sent.lock().unwrap().pop().unwrap();
    assert_eq!(first.client_id.as_deref(), Some("m1"));
    assert_eq!(first.images[0].1, "data");
    assert_eq!(fwd.take_user_message().unwrap().content, "second");
    assert!(fwd.take_user_message().is_none());
    assert_eq!(queue.lock().unwrap()[0].content, "other");
}

#[tokio::test]
async fn interleave_recovery_only_cancels_a_proven_refusal() {
    use jcode_agent_runtime::{InterruptSignal, SoftInterruptQueue, SoftInterruptSource};
    for (reply, refused) in [
        (None, false),
        (Some(("202 Accepted", r#"{"queued":true}"#)), false),
        (Some(("503 Service Unavailable", "unknown")), false),
        (Some(("409 Conflict", "ambiguous")), false),
        (Some(("409 Conflict", "turn not running")), true),
    ] {
        let queue = SoftInterruptQueue::default();
        let control = crate::server::SessionControlHandle::cancel_only(
            "interleave-check",
            queue.clone(),
            InterruptSignal::new(),
        );
        let fwd = InterleaveForwarder::new(queue);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = build_client(&url, None).unwrap();
        let id = "correction".to_string();
        assert!(control.queue_soft_interrupt_with_id(
            "change of plan".into(),
            vec![("image/png".into(), "data".into())],
            false,
            SoftInterruptSource::User,
            Some(id.clone()),
        ));
        // The server reads the POST, but the stream ends without an injection
        // event. A terminal reply alone does not prove this input was unused.
        let server = async {
            let (mut socket, headers) = next_request(&listener).await;
            assert!(
                headers.starts_with("POST /v1/sessions/interleave-check/turns/turn/interleave ")
            );
            let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["client_id"],
                id
            );
            if let Some((status, data)) = reply {
                socket.get_mut().write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).as_bytes()).await.unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(4), async {
            let run = fwd.run(&client, &url, "interleave-check", "grant", "turn");
            tokio::pin!(run);
            tokio::select! {
                biased;
                _ = server => (),
                _ = &mut run => panic!("forwarder returned before the POST was read"),
            }
            if !matches!(reply, Some(("202 Accepted", _))) {
                run.await;
            }
        })
        .await
        .unwrap();
        drop(fwd);
        let (cancelled, missing) = control.cancel_soft_interrupts_by_id(std::slice::from_ref(&id));
        assert_eq!(cancelled.len(), usize::from(refused), "{reply:?}");
        assert_eq!(missing.len(), usize::from(!refused));
        assert_eq!(control.pending_soft_interrupt_count(), 0);
    }
}

#[test]
fn interleave_confirmation_never_consumes_human_input_for_machine_notices() {
    use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptSource as S};
    let fwd = InterleaveForwarder::new(Default::default());
    let text = crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE;
    for (source, id) in [
        (S::User, Some("first")),
        (S::User, None),
        (S::JarvisUser, None),
    ] {
        fwd.sent.lock().unwrap().push(
            SoftInterruptMessage {
                content: text.into(),
                images: vec![],
                urgent: false,
                source,
                client_id: id.map(str::to_owned),
            }
            .into(),
        );
    }
    for role in ["system", "background_task", "file_activity"] {
        fwd.confirm(text, Some(role), &["first".into()]);
    }
    fwd.confirm(text, None, &[]);
    assert_eq!(fwd.sent.lock().unwrap().len(), 3);
    fwd.confirm(
        &format!("{text}\n\n{text}"),
        Some("user"),
        &["first".into()],
    );
    let sent = fwd.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].source, S::JarvisUser);
    assert!(fwd.take_user_message().is_none());
}

#[test]
fn interleave_attachments_belong_only_to_the_confirmed_input() {
    use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptSource as S};
    let fwd = InterleaveForwarder::new(Default::default());
    for (id, content, data) in [
        (None, "same", "unconfirmed"),
        (Some("a"), "same\n\ncaption", "first"),
        (Some("b"), "same", "second"),
        (None, "", "third"),
        (Some("c"), "", "last"),
        (Some("d"), "local", "identified"),
        (Some("e"), "legacy", "legacy-image"),
    ] {
        fwd.sent.lock().unwrap().push(
            SoftInterruptMessage {
                content: content.into(),
                images: vec![("image/jpeg".into(), data.into())],
                source: S::User,
                urgent: false,
                client_id: id.map(str::to_owned),
            }
            .into(),
        );
    }
    let confirm = |content: &str, id: &str| {
        fwd.confirm(content, Some("user"), &[id.into()])
            .into_iter()
            .map(|(_, data)| data)
            .collect::<Vec<_>>()
    };
    for role in ["system", "jarvis_user", "background_task"] {
        assert!(
            fwd.confirm("same\n\ncaption", Some(role), &["a".into()])
                .is_empty()
        );
    }
    assert_eq!(confirm("same\n\ncaption", "a"), ["first"]);
    assert!(confirm("same\n\ncaption", "a").is_empty());
    assert_eq!(confirm("same\n\n", "b"), ["second", "third"]);
    assert_eq!(confirm("", "c"), ["last"]);
    assert_eq!(confirm("elsewhere\n\nlocal", "d"), ["identified"]);
    assert_eq!(fwd.confirm("legacy", None, &[])[0].1, "legacy-image");
    let sent = fwd.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].images[0].1, "unconfirmed");
    assert!(fwd.take_user_message().is_none());
}

#[test]
fn only_unambiguous_terminal_200_can_authorize_resume() {
    let id = uuid::Uuid::new_v4().to_string();
    let token = json!({"handoff":id}).to_string();
    assert!(TurnOutcome::parse(StatusCode::ACCEPTED, &token).is_err());
    for body in [
        r#"{"handoff":"invalid"}"#.to_owned(),
        json!({"handoff":id,"response":"ambiguous"}).to_string(),
        format!(r#"{{"handoff":"{id}","handoff":"{id}"}}"#),
        r#"{"response":"first","response":"second"}"#.to_owned(),
        r#"{"response":"ok","served_model":"first","served_model":"second"}"#.to_owned(),
        r#"{"response":"ok","handoff":null}"#.to_owned(),
        r#"{"response":"ok","response_usage":{"input_tokens":1,"input_tokens":2}}"#.to_owned(),
        r#"{"response":"ok","response_usage":{"metered_cost_nanos":0}}"#.to_owned(),
        r#"{"response":"ok","response_usage":[1,2,null,null,true]}"#.to_owned(),
        json!({"handoff":id,"response_usage":{}}).to_string(),
        r#"["response",null]"#.to_owned(),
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

/// Read the full request before simulating loss. A second POST would hang
/// this test because only the first connection receives a response.
async fn after_submission(response: &[u8]) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let server = async {
        let (mut socket, headers) = next_request(&listener).await;
        assert!(headers.starts_with("POST /v1/sessions/delivery/turn "));
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        assert!(!headers.contains(SUPERSEDE_STALE_TURN_HEADER));
        assert_eq!(
            header(&headers, CAPABILITIES_HEADER),
            "turns.v1,turns.recovery.v1"
        );
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        socket.read_exact(&mut body).await.unwrap();
        socket.get_mut().write_all(response).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let ((), result) = tokio::join!(
            server,
            send_turn(&gateway, "delivery", "grant", "anthropic", "hello")
        );
        result
    })
    .await
    .expect("unexpected second turn submission")
}

async fn sse(body: &str) -> Result<String> {
    after_submission(format!("HTTP/1.1 200 OK\r\nContent-Type: Text/Event-Stream; charset=utf-8\r\nConnection: close\r\n\r\n{body}").as_bytes()).await
}

fn assert_unknown(error: anyhow::Error) {
    assert!(
        error
            .to_string()
            .starts_with("hosted turn outcome unknown:"),
        "{error:#}"
    );
    assert!(!is_missing_vault_account(&error));
    assert!(
        crate::network_retry::classify_network_interruption(error.as_ref()).is_none(),
        "{error:#}"
    );
}

#[tokio::test]
async fn only_connection_failure_before_submission_is_recoverable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let error = send_turn(&gateway, "not-sent", "grant", "anthropic", "hello")
        .await
        .unwrap_err();
    assert!(error.to_string().starts_with("failed to connect to"));
    assert!(crate::network_retry::classify_network_interruption(error.as_ref()).is_some());

    for response in [
        b"".as_slice(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 512\r\n\r\n{\"response\":\"incomplete\"}",
        b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 512\r\n\r\nretry after 5 seconds",
        b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"response\":\"\xff\"}",
        b"HTTP/1.1 202 Accepted\r\nConnection: close\r\n\r\n{\"response\":\"pending\"}",
        b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /duplicate\r\nContent-Length: 0\r\n\r\n",
    ] {
        assert_unknown(after_submission(response).await.unwrap_err());
    }
}

#[tokio::test]
async fn malformed_or_unterminated_sse_cannot_authorize_recovery() {
    let end = json!({"type":"end", "status":"200 OK", "body":r#"{"response":"done"}"#});
    assert_eq!(
        sse(&format!(": keepalive\r\n\r\ndata: {end}\r\n\r\n"))
            .await
            .unwrap(),
        "done"
    );
    for frame in [
        format!("data: {end}\n"),
        format!("data: {end}\ndata: {end}\n\n"),
        format!("data: {{broken\n\ndata: {end}\n\n"),
        "data: {\"type\":\"end\",\"status\":\"429 Too Many Requests\"}\n\n".into(),
        "data: {\"type\":\"end\",\"body\":\"connection reset by peer\"}\n\n".into(),
        "data: {\"type\":\"end\",\"status\":\"200 OK\",\"status\":\"429\",\"body\":\"rate limited\"}\n\n".into(),
        "data: {\"type\":\"end\",\"status\":\"+429\",\"body\":\"rate limited\"}\n\n".into(),
        "data: {\"type\":\"progress\",\"text\":\"hello\"}\n\n".into(),
    ] {
        assert_unknown(sse(&frame).await.unwrap_err());
    }
}

#[tokio::test]
async fn late_vault_conflict_cannot_replay_earlier_tools() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let end = json!({"type":"end", "status":"409 Conflict", "body":"turn execution or persistence failed: selected serverless account is not in the uploaded vault"});
    let tool = json!({"type":"progress", "events":[{"kind":"tool_exec","id":"t"}]});
    assert_unknown(
        sse(&format!("data: {tool}\n\ndata: {end}\n\n"))
            .await
            .unwrap_err(),
    );
    for event in [json!({"kind":"tool_exec"}), json!({"kind":"future_action"})] {
        let unknown = json!({"type":"progress", "events":[event]});
        assert_unknown(
            sse(&format!("data: {unknown}\n\ndata: {end}\n\n"))
                .await
                .unwrap_err(),
        );
    }
    let setup = json!({"type":"progress", "events":[{"kind":"todos","payload":"{}"}]});
    assert!(is_missing_vault_account(
        &sse(&format!("data: {setup}\n\ndata: {end}\n\n"))
            .await
            .unwrap_err()
    ));
}

#[test]
fn legacy_worker_loss_is_unsafe_even_before_visible_progress() {
    let (prompt, context) = conversation::prepare_turn(&[Message::user("hello")], "").unwrap();
    let mut request = TurnRequest {
        provider: "worker".into(),
        plan_title: None,
        prompt,
        context: Some(context),
    };
    let failure = |request: &TurnRequest, status, body: &str| {
        finish(request, status, body.into(), false).err().unwrap()
    };
    assert_unknown(failure(
        &request,
        StatusCode::BAD_GATEWAY,
        "turn execution or persistence failed: inference worker disconnected",
    ));
    let limited = "turn execution or persistence failed: 429 Too Many Requests";
    assert!(
        failure(&request, StatusCode::TOO_MANY_REQUESTS, limited)
            .to_string()
            .starts_with("turn failed (429")
    );
    request.context.as_mut().unwrap().worker_owns_loop = true;
    assert_unknown(failure(&request, StatusCode::TOO_MANY_REQUESTS, limited));
    let admission = failure(&request, StatusCode::TOO_MANY_REQUESTS, "too many turns");
    assert!(admission.to_string().starts_with("turn failed (429"));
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
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _policy =
        crate::tool::register_session_tool_policy("rolling_session", None, Default::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", listener.local_addr().unwrap()),
        grant: "grant".to_string(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        serving: Default::default(),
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
            assert!(!headers.to_ascii_lowercase().contains("authorization:"));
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
                assert!(!headers.to_ascii_lowercase().contains("authorization:"));
                reply(
                    &mut health,
                    "application/json",
                    r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#,
                )
                .await;
            }
            let (mut socket, headers) = next_request(&listener).await;
            assert!(!headers.to_ascii_lowercase().contains("authorization:"));
            assert_eq!(header(&headers, "x-jcode-handoff"), "v1");
            assert_eq!(header(&headers, SERVING_MODEL_HEADER), "1");
            assert_eq!(header(&headers, RESPONSE_USAGE_HEADER), "1");
            assert_eq!(
                header(&headers, CAPABILITIES_HEADER),
                "turns.v1,turns.recovery.v1"
            );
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
                        json!({"response":"after!","served_account":"claude:test", "served_model":"claude-final",
                         "response_usage":{"input_tokens":7,"output_tokens":1,"cache_read_input_tokens":0,"input_includes_cache":false}}).to_string(),
                    )
                };
                let account = if stage == 1 {
                    "anthropic-api"
                } else {
                    "claude:test"
                };
                let progress = json!({"type":"progress", "seq":1, "served_account":account,
                    "served_model":"claude-live", "input_tokens":120, "output_tokens":55,
                    "events":[{"kind":"text","text":text}]});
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
        use jcode_provider_core::ResolvedCredential;
        for (expected, account, credential) in [
            ("before", "anthropic-api", ResolvedCredential::ApiKey),
            ("after", "claude:test", ResolvedCredential::Oauth),
        ] {
            assert!(matches!(stream.next().await.unwrap().unwrap(),
                StreamEvent::ServingAccount { account_key } if account_key == account));
            assert_eq!(provider.serving_account_key().as_deref(), Some(account));
            assert_eq!(provider.active_resolved_credential(), Some(credential));
            assert_eq!(provider.serving_model(), None);
            assert!(matches!(stream.next().await.unwrap().unwrap(),
                StreamEvent::ResolvedModel { model } if model == "claude-live"));
            assert_eq!(provider.serving_model().as_deref(), Some("claude-live"));
            assert!(
                matches!(stream.next().await.unwrap().unwrap(),StreamEvent::TextDelta(text) if text == expected)
            );
        }
        assert!(matches!(stream.next().await.unwrap().unwrap(),
            StreamEvent::ResolvedModel { model } if model == "claude-final"));
        assert_eq!(provider.serving_model().as_deref(), Some("claude-final"));
        assert!(
            matches!(stream.next().await.unwrap().unwrap(), StreamEvent::TextDelta(text) if text == "!")
        );
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::InputIncludesCache(false)
        ));
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::TokenUsage {
                input_tokens: Some(7),
                output_tokens: Some(1),
                cache_read_input_tokens: Some(0),
                cache_creation_input_tokens: None,
            }
        ));
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::MessageEnd { .. }
        ));
        assert_eq!(
            provider.serving_account_key().as_deref(),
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
async fn tool_scope_checked_before_initial_post_and_again_before_resume() -> Result<()> {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", sandbox.root());
    let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", sandbox.root().join("scope.sock"));
    let _test = jcode_env::EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    for (resume, capable) in [(false, false), (true, false), (false, true), (true, true)] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let gateway = format!("http://{}", listener.local_addr()?);
        let session = "tool_scope_handoff";
        let turn_id = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().to_string();
        let request: TurnRequest = serde_json::from_value(json!({
            "prompt":"private", "provider":"anthropic", "context":{"tool_scope":{"only":["read"]}}
        }))?;
        let server = async {
            let (mut health, headers) = next_request(&listener).await;
            assert!(headers.starts_with("GET /health "));
            let feature = if capable {
                "tool_scope.v1"
            } else {
                "tool_scope.v10"
            };
            reply(
                &mut health,
                "application/json",
                &json!({"capabilities":["turn_context.v1", "turns.cancel.v1", feature]})
                    .to_string(),
            )
            .await;
            if !capable {
                assert!(
                    tokio::time::timeout(Duration::from_millis(100), listener.accept())
                        .await
                        .is_err()
                );
                return;
            }
            let (mut socket, headers) = next_request(&listener).await;
            // Health and the POST can hit different generations. A legacy
            // handler must not mistake this for an unrestricted turn.
            if resume {
                assert!(headers.starts_with("POST /v1/sessions/tool_scope_handoff/scoped-resume "));
                assert_eq!(header(&headers, "x-jcode-resume"), token);
            } else {
                assert!(headers.starts_with("POST /v1/sessions/tool_scope_handoff/scoped-turn "));
            }
            let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            let posted: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(posted["context"]["tool_scope"], json!({"only":["read"]}));
            reply(&mut socket, "application/json", r#"{"response":"ok"}"#).await;
        };
        let client = async {
            if !resume {
                let result = submit(&gateway, session, "grant", request, None).await;
                if capable {
                    assert_eq!(result.unwrap().response, "ok");
                } else {
                    let error = result.err().unwrap();
                    assert!(error.to_string().contains("tool_scope.v1"));
                    assert!(error.to_string().contains("No inference request was sent"));
                }
                return;
            }
            let submission = Submission {
                gateway_url: &gateway,
                session_id: session,
                grant: "grant",
                turn_id: &turn_id,
                request,
                native: None,
                revision_supported: false,
                progress_mode: conversation::ProgressMode::Stream,
                vault_sync: Default::default(),
                supersede_stale: None,
                cancel: cancellation::register(
                    &build_client(&gateway, None).unwrap(),
                    &gateway,
                    session,
                    "grant",
                    &turn_id,
                    None,
                ),
            };
            let result = submission.attempt(Some(&token), None).await;
            if capable {
                assert!(matches!(result, Ok(TurnOutcome::Finished(_))));
            } else {
                let error = result.err().unwrap();
                let message = format!("{error:#}");
                assert!(message.contains("could not verify tool restrictions"));
                assert_eq!(
                    crate::network_retry::hosted_turn_stop(&message),
                    Some(crate::network_retry::HostedTurnStop::Unknown)
                );
                assert!(
                    !message.contains("No inference request was sent"),
                    "{message}"
                );
                assert!(!message.contains("before retrying"), "{message}");
                assert!(error.to_string().contains("Review your workspace"));
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client);
        })
        .await?;
    }
    Ok(())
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
        revision_supported: false,
        progress_mode: conversation::ProgressMode::Stream,
        vault_sync: Default::default(),
        supersede_stale: None,
        cancel: cancellation::register(
            &build_client(&gateway, None).unwrap(),
            &gateway,
            session,
            "grant",
            &id,
            None,
        ),
    };
    crate::turn_cancel_registry::remote::fire(session);
    let token = uuid::Uuid::new_v4().to_string();
    let result = turn.attempt(Some(&token), None).await;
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
    assert!(!headers.to_ascii_lowercase().contains("authorization:"));
    assert_eq!(header(&headers, GRANT_HEADER), "grant");
    reply(&mut cancel, "application/json", "{}").await;
}

#[tokio::test]
async fn explicit_stop_after_grant_expiry_stays_on_the_original_turn() -> Result<()> {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _key = jcode_env::EnvVarGuard::set("JCODE_API_KEY", "synthetic-stop-key");
    for (tenant, provider) in [
        ("owner", "worker"),
        ("other", "worker"),
        ("owner", "openai"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let gateway = format!("http://{}", listener.local_addr()?);
        let client = build_client(&gateway, None)?;
        let session = "expired-stop";
        let id = uuid::Uuid::new_v4().to_string();
        let expired = "owner:worker:1.signature";
        let fresh = format!("{tenant}:{provider}:{}.signature", now_unix_s() + 3600);
        let lifecycle = credential_lifecycle::GrantLifecycle::new(
            gateway.clone(),
            expired.into(),
            "worker".into(),
            "owner".into(),
        );
        let stop = cancellation::register(
            &client,
            &gateway,
            session,
            expired,
            &id,
            Some((&lifecycle, "worker")),
        );
        crate::turn_cancel_registry::remote::fire(session);
        crate::turn_cancel_registry::remote::fire(session);
        assert!(stop.cancelled());
        drop(stop); // The streaming task can be aborted immediately on Stop.

        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut socket, headers) = next_request(&listener).await;
            assert!(headers.starts_with("POST /v1/auth/exchange "));
            let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            let auth: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(auth["account_token"], "synthetic-stop-key");
            assert_eq!(auth["provider"], "worker");
            assert_eq!(auth["credentials"], json!({}));
            assert!(auth.get("routing").is_none() && auth.get("prompt").is_none());
            let response =
                json!({"tenant_id":tenant,"provider":provider,"grant":fresh,"expires_in":3600});
            reply(&mut socket, "application/json", &response.to_string()).await;
            if tenant == "owner" && provider == "worker" {
                let (mut cancel, headers) = next_request(&listener).await;
                assert!(
                    headers.starts_with(&format!("POST /v1/sessions/{session}/turns/{id}/cancel "))
                );
                assert_eq!(header(&headers, GRANT_HEADER), fresh);
                assert!(!headers.to_ascii_lowercase().contains("authorization:"));
                // A refusal must not trigger another exchange or POST.
                cancel
                    .get_mut()
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
            }
        })
        .await?;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }
    Ok(())
}

async fn sever_stream(listener: &TcpListener, session: &str) -> String {
    let (mut socket, headers) = next_request(listener).await;
    assert!(headers.starts_with(&format!("POST /v1/sessions/{session}/turn ")));
    let id = header(&headers, TURN_ID_HEADER);
    let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
    socket.read_exact(&mut body).await.unwrap();
    socket.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Jcode-Turn-Result: v1\r\nContent-Length: 9999\r\n\r\ndata: {\"type\":\"progress\",\"text\":\"hel\"}\n\n").await.unwrap();
    id.to_owned()
}

async fn next_lookup(listener: &TcpListener, session: &str, id: &str) -> BufReader<TcpStream> {
    next_lookup_headers(listener, session, id).await.0
}

async fn next_lookup_headers(
    listener: &TcpListener,
    session: &str,
    id: &str,
) -> (BufReader<TcpStream>, String) {
    let turn = format!("GET /v1/sessions/{session}/turns/{id}");
    loop {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let mut headers = String::new();
        // The POST response cancels its progress poll. It can leave a TCP
        // connection with no request, or a progress GET ahead of the lookup.
        if socket.read_line(&mut headers).await.unwrap() == 0 {
            continue;
        }
        while !headers.ends_with("\r\n\r\n") {
            assert!(socket.read_line(&mut headers).await.unwrap() > 0);
        }
        assert_eq!(header(&headers, GRANT_HEADER), "grant");
        if headers.starts_with(&format!("{turn}/progress ")) {
            continue;
        }
        assert!(headers.starts_with(&format!("{turn}/result ")));
        assert_eq!(header(&headers, SERVING_MODEL_HEADER), "1");
        assert_eq!(header(&headers, RESPONSE_USAGE_HEADER), "1");
        assert_eq!(header(&headers, SESSION_API_COST_HEADER), "1");
        return (socket, headers);
    }
}

#[tokio::test]
async fn ambiguous_or_unrequested_progress_suffixes_never_authorize_recovery() {
    for (status, echoed) in [
        ("202 Accepted", "0:2"),
        ("202 Accepted", "0:3"),
        ("202 Accepted", "0:3\r\nx-jcode-progress-from: 0:3"),
        ("200 OK", "0:3"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let id = sever_stream(&listener, "delivery").await;
            let (mut socket, headers) = next_lookup_headers(&listener, "delivery", &id).await;
            assert_eq!(header(&headers, "x-jcode-progress-from"), "0:3");
            let body = json!({"session_id":"delivery","turn_id":id,"response":"hello"}).to_string();
            socket.get_mut().write_all(format!("HTTP/1.1 {status}\r\nx-jcode-progress-from: {echoed}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        };
        let ((), result) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                server,
                send_turn(&gateway, "delivery", "grant", "anthropic", "hello")
            )
        })
        .await
        .unwrap();
        assert_unknown(result.unwrap_err());
    }
}

#[tokio::test]
async fn broken_stream_recovers_only_matching_reply_without_reposting() {
    for matching in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let id = sever_stream(&listener, "delivery").await;
            for pending in [true, false] {
                let mut socket = next_lookup(&listener, "delivery", &id).await;
                if pending {
                    socket.get_mut().write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
                } else {
                    let result = json!({"session_id":"delivery", "turn_id": if matching {id.as_str()} else {"other"}, "response":"hello"});
                    reply(&mut socket, "application/json", &result.to_string()).await;
                }
            }
        };
        let ((), result) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(
                server,
                send_turn(&gateway, "delivery", "grant", "anthropic", "hello")
            )
        })
        .await
        .unwrap();
        if matching {
            assert_eq!(result.unwrap(), "hello");
        } else {
            assert_unknown(result.unwrap_err());
        }
    }
}

#[tokio::test]
async fn explicit_stop_wakes_pending_receipt_get_and_cancels_once() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for (session, response) in [
        ("lookup-headers", ""),
        (
            "lookup-body",
            "HTTP/1.1 200 OK\r\nContent-Length: 999\r\n\r\n{",
        ),
        (
            "lookup-delay",
            "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let id = sever_stream(&listener, session).await;
            let mut lookup = next_lookup(&listener, session, &id).await;
            lookup
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            crate::turn_cancel_registry::remote::fire(session);
            crate::turn_cancel_registry::remote::fire(session);
            let (mut cancel, headers) = next_request(&listener).await;
            assert!(
                headers.starts_with(&format!("POST /v1/sessions/{session}/turns/{id}/cancel "))
            );
            assert_eq!(header(&headers, GRANT_HEADER), "grant");
            reply(&mut cancel, "application/json", "{}").await;
            // Keep a stalled GET open until the client has observed Stop.
            lookup
        };
        let (_held, result) = tokio::time::timeout(Duration::from_millis(1500), async {
            tokio::join!(
                server,
                send_turn(&url, session, "grant", "anthropic", "hello")
            )
        })
        .await
        .expect("Stop waited for polling backoff or HTTP timeout");
        let error = result.unwrap_err();
        assert_eq!(turn_stop(&format!("{error:#}")), Some(TurnStop::Cancelled));
        assert!(
            tokio::time::timeout(Duration::from_millis(40), listener.accept())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn severed_result_body_retries_only_the_get_and_preserves_the_serving_account() {
    let session = "receipt-body-retry";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = async {
        let id = sever_stream(&listener, session).await;
        let mut first = next_lookup(&listener, session, &id).await;
        first
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 999\r\n\r\n{")
            .await
            .unwrap();
        drop(first);
        let mut second = next_lookup(&listener, session, &id).await;
        let body = json!({"session_id":session, "turn_id":id, "response":"hello", "served_account":"work", "served_model":"claude-actual", "response_usage":{"input_tokens":0,"cache_creation_input_tokens":20,"input_includes_cache":false}});
        reply(&mut second, "application/json", &body.to_string()).await;
    };
    let ((), result) = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(
            server,
            send_turn_detailed(&url, session, "grant", "anthropic", "hello", None, None)
        )
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!(result.response, "hello");
    assert_eq!(result.served_account.as_deref(), Some("work"));
    assert_eq!(result.served_model.as_deref(), Some("claude-actual"));
    assert_eq!(
        result.native_usage("anthropic"),
        Some(ResponseUsage {
            input_tokens: Some(0),
            cache_creation_input_tokens: Some(20),
            input_includes_cache: Some(false),
            ..Default::default()
        })
    );
}

#[tokio::test]
async fn unverifiable_receipts_end_lookup_without_another_request() {
    let session = "invalid-receipt";
    for template in [
        r#"{"session_id":"other","turn_id":"ID","response":"wrong session"}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"one","response":"two"}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"ok","served_model":"one","served_model":"two"}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"one","handoff":"ID"}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"one","response_usage":{"output_tokens":1,"output_tokens":2}}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"one","response_usage":{"api_cost_usd":0}}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"one","response_usage":[1,2,3,4,true]}"#,
        r#"{"session_id":"invalid-receipt","turn_id":"ID","response":"one","response_usage":{},"response_usage":{}}"#,
        r#"["invalid-receipt","ID","array",null]"#,
        r#"{"handoff":"ID"}"#,
        "not JSON",
        "404",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let id = sever_stream(&listener, session).await;
            let mut lookup = next_lookup(&listener, session, &id).await;
            if template == "404" {
                lookup
                    .get_mut()
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
            } else {
                reply(
                    &mut lookup,
                    "application/json",
                    &template.replace("ID", &id),
                )
                .await;
            }
        };
        let ((), result) = tokio::time::timeout(Duration::from_millis(1500), async {
            tokio::join!(
                server,
                send_turn(&url, session, "grant", "anthropic", "hello")
            )
        })
        .await
        .expect("invalid receipt led to a retry");
        let error = result.unwrap_err();
        assert!(!format!("{error:#}").contains("/v1/sessions/"));
        assert_unknown(error);
    }
}

#[tokio::test]
async fn live_worker_can_repair_its_own_missing_route_without_reposting() -> Result<()> {
    live_vault_repair(false).await
}

#[tokio::test]
async fn live_relay_can_renew_before_inference_without_reposting() -> Result<()> {
    live_vault_repair(true).await
}

async fn live_vault_repair(renewal: bool) -> Result<()> {
    use jcode_serverless::auth_proxy::{AuthProxyServer, TenantGrantSigner, TenantSecretVault};
    use jcode_serverless::gateway::{
        GatewayHandlers, LiveVaultSync, ServerlessGateway, TurnResult,
    };
    use jcode_serverless::{SecretString, TenantId};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _token = jcode_env::EnvVarGuard::set("JCODE_API_KEY", "test-account-only");
    let label = crate::auth::codex::upsert_account_from_tokens(
        &crate::auth::codex::primary_account_label(),
        "fixture-oauth",
        "fixture-refresh",
        None,
        Some(9_999_999_999_999),
    )?;
    let key = format!("openai:{label}");
    let _keys = jcode_env::EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, &key);
    let signer = TenantGrantSigner::new(SecretString::new("sync-test"));
    let tenant = TenantId::remote("sync-tenant")?;
    let vault = TenantSecretVault::new();
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse()?,
        "127.0.0.1:1".parse()?,
        signer.clone(),
        vault.clone(),
    )
    .await?;
    let grant = signer.issue(&tenant, "openai", 600);
    let root = tempfile::tempdir()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let attempts = calls.clone();
    let observed = vault.clone();
    let expected = key.clone();
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        format!("http://{}", proxy.addr()),
        signer,
        GatewayHandlers {
            account_verifier: Some(Arc::new(|token| {
                Box::pin(async move {
                    anyhow::ensure!(token == "test-account-only", "invalid token");
                    TenantId::remote("sync-tenant")
                })
            })),
            worker_attach: Some(Arc::new(|_, _, mut socket, _, _, _, _| {
                Box::pin(async move {
                    let _ = socket.read_u8().await;
                })
            })),
            turn_executor: Some(Arc::new(move |ctx, _, req| {
                let observed = observed.clone();
                let expected = expected.clone();
                assert_eq!(attempts.fetch_add(1, Ordering::SeqCst), 0);
                Box::pin(async move {
                    // A scheduled worker may start before the first text/tool event.
                    let signal = LiveVaultSync::capture();
                    assert!(!signal.request());
                    if renewal {
                        assert!(signal.request_renewal(&expected));
                        assert!(!signal.request_renewal(&expected));
                    } else {
                        tokio::spawn(async move {
                            signal.worker_dispatched();
                            assert!(signal.request());
                            assert!(signal.request());
                        })
                        .await?;
                    }
                    let owner = ctx.tenant_id().as_key();
                    while observed.routing_snapshot(owner)["routing_revision"] == 0 {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    assert_eq!(
                        observed.routing_snapshot(owner)["routing"]["routes"][0]["account_key"],
                        expected
                    );
                    Ok(TurnResult {
                        response: "continued".into(),
                        served_account: Some(expected),
                        context: req.context,
                        usage: None,
                    })
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", gateway.addr()),
        grant: grant.expose().into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("openai".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(sandbox.root().to_owned()),
    };
    provider.set_session_id("repair-test");
    provider.set_model(&format!("openai-oauth@{label}:gpt-future-2077"))?;
    let (_, context) = conversation::prepare_turn(&[Message::user("one turn")], "")?;
    let wrong = reupload_local_vault(
        &provider.gateway_url,
        "openai",
        Some((&context, "other:openai:0.sig")),
    )
    .await
    .unwrap_err();
    assert!(wrong.to_string().contains("account changed"));
    assert_eq!(
        vault.routing_snapshot(tenant.as_key())["routing_revision"],
        0
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = provider
            .complete(&[Message::user("one turn")], &[], "", None)
            .await?;
        let mut reply = String::new();
        while let Some(event) = stream.next().await {
            if let StreamEvent::TextDelta(text) = event? {
                reply.push_str(&text);
            }
        }
        assert_eq!(reply, "continued");
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        vault.routing_snapshot(tenant.as_key())["routing_revision"],
        1
    );
    assert_eq!(provider.serving_account_key().as_ref(), Some(&key));
    Ok(())
}

#[tokio::test]
async fn lost_terminal_frame_recovers_from_real_gateway_transcript() {
    use jcode_serverless::auth_proxy::TenantGrantSigner;
    use jcode_serverless::gateway::{GatewayHandlers, ServerlessGateway, TurnResult};
    use jcode_serverless::{SecretString, TenantId};
    use std::sync::Arc;
    let root = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("recovery-test"));
    let grant = signer.issue(
        &TenantId::remote("recovery-tenant").unwrap(),
        "anthropic",
        60,
    );
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        root.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        GatewayHandlers {
            turn_executor: Some(Arc::new(|_, _, _| {
                Box::pin(async {
                    Ok(TurnResult {
                        response: "persisted answer".into(),
                        served_account: Some("claude:work".into()),
                        context: None,
                        usage: None,
                    })
                })
            })),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let sever = async {
        let (mut downstream, headers) = next_request(&proxy).await;
        let mut body = vec![0; header(&headers, "content-length").parse().unwrap()];
        downstream.read_exact(&mut body).await.unwrap();
        let mut upstream = TcpStream::connect(gateway.addr()).await.unwrap();
        upstream.write_all(headers.as_bytes()).await.unwrap();
        upstream.write_all(&body).await.unwrap();
        let mut wire = String::new();
        upstream.read_to_string(&mut wire).await.unwrap();
        let (head, events) = wire.split_once("\r\n\r\n").unwrap();
        assert!(events.contains("persisted answer"), "{events}");
        // Cut the terminal event mid-JSON after the server has committed the turn.
        downstream
            .get_mut()
            .write_all(format!("{head}\r\n\r\ndata: {{\"ty").as_bytes())
            .await
            .unwrap();
        drop(downstream);
        let (mut lookup, _) = proxy.accept().await.unwrap();
        let mut method = [0; 4];
        lookup.read_exact(&mut method).await.unwrap();
        assert_eq!(&method, b"GET ");
        let mut upstream = TcpStream::connect(gateway.addr()).await.unwrap();
        upstream.write_all(&method).await.unwrap();
        tokio::io::copy_bidirectional(&mut lookup, &mut upstream)
            .await
            .unwrap();
    };
    let ((), result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            sever,
            send_turn(
                &url,
                "recover-lost-end",
                grant.expose(),
                "anthropic",
                "hello"
            )
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), "persisted answer");
}
