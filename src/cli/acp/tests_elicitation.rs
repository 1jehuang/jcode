//! ACP elicitation/create forwarding of daemon `ask_user` decisions.

use super::*;
use crate::protocol::{DecisionChoice, DecisionOption};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

struct CaptureWriter {
    tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

impl tokio::io::AsyncWrite for CaptureWriter {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let _ = self.tx.send(buf.to_vec());
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

struct ElicitationRig {
    runtime: AcpRuntime,
    buffer_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    /// Client-wire lines not yet consumed by an await, kept in arrival order.
    pending_lines: Vec<String>,
}

fn rig() -> ElicitationRig {
    let (buffer_tx, buffer_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let captured = tokio::io::BufWriter::new(CaptureWriter { tx: buffer_tx });
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    // Swap the typed Stdout for the capturing writer after construction.
    let stdout_ptr = Arc::get_mut(&mut runtime.stdout).expect("rig owns the runtime");
    *stdout_ptr = Mutex::new(Box::new(captured));
    ElicitationRig {
        runtime,
        buffer_rx,
        pending_lines: Vec::new(),
    }
}

impl ElicitationRig {
    fn drained_output(&mut self) -> String {
        let mut output = String::new();
        while let Ok(chunk) = self.buffer_rx.try_recv() {
            output.push_str(&String::from_utf8_lossy(&chunk));
        }
        output
    }

    async fn initialize(&self, client_capabilities: Value) {
        self.runtime
            .handle_message(JsonRpcMessage::from_request_parts(
                Some(json!(1)),
                "initialize",
                json!({"clientCapabilities": client_capabilities}),
            ))
            .await
            .unwrap();
    }

    /// Feed one raw client wire line through the real parse path, like a
    /// live ACP client speaking JSON-RPC over stdio.
    async fn client_says(&self, line: &str) {
        let message = JsonRpcMessage::parse(line).expect("valid client JSON-RPC line");
        self.runtime.handle_message(message).await.unwrap();
    }

    /// Wait until the runtime wrote an `elicitation/create` for the session
    /// and return its full JSON-RPC line. Lines for other sessions stay
    /// buffered so a later await still finds them.
    async fn await_elicitation_for(&mut self, session_id: &str) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let new_output = self.drained_output();
            let buffered = std::mem::take(&mut self.pending_lines);
            let mut output = buffered.join("\n");
            output.push('\n');
            output.push_str(&new_output);
            let mut matched = None;
            for line in output.lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line)
                    && value["method"] == "elicitation/create"
                    && value["params"]["sessionId"] == session_id
                {
                    matched = Some(value);
                } else {
                    self.pending_lines.push(line.to_string());
                }
            }
            if let Some(value) = matched {
                return value;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "elicitation/create for {session_id} never reached the client"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn decision_options() -> Vec<DecisionOption> {
    vec![
        DecisionOption {
            label: "Yes".into(),
            detail: Some("ships to production".into()),
        },
        DecisionOption {
            label: "No".into(),
            detail: None,
        },
    ]
}

/// A daemon-side task asserting it receives exactly one decision response
/// with the expected choice, then answering Done so session teardown is clean.
fn spawn_asserting_daemon(
    expected_request_id: &'static str,
    expected_choice: DecisionChoice,
) -> (crate::transport::ReadHalf, crate::transport::WriteHalf) {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let (peer_reader, mut peer_writer) = peer.into_split();
    tokio::spawn(async move {
        let mut reader = BufReader::new(peer_reader);
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        let request: Request = serde_json::from_str(&line).unwrap();
        let Request::DecisionResponse {
            id,
            request_id,
            choice,
        } = request
        else {
            panic!("expected decision response, got: {line}");
        };
        assert_eq!(request_id, expected_request_id);
        assert_eq!(choice, expected_choice);
        let done = json!({"type": "done", "id": id});
        peer_writer
            .write_all(format!("{done}\n").as_bytes())
            .await
            .unwrap();
    });
    (reader, writer)
}

#[cfg(unix)]
#[tokio::test]
async fn subscribe_opts_into_decisions_only_with_form_capability() {
    for (capabilities, expected) in [
        (json!({"elicitation": {"form": {}}}), true),
        (json!({}), false),
    ] {
        let rig = rig();
        rig.initialize(capabilities).await;
        assert_eq!(rig.runtime.elicitation_form(), expected);

        let (client, peer) = crate::transport::stream_pair().unwrap();
        let (reader, writer) = client.into_split();
        let (peer_reader, mut peer_writer) = peer.into_split();
        let daemon = tokio::spawn(async move {
            let mut reader = BufReader::new(peer_reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            let Request::Subscribe {
                id,
                supports_decisions,
                ..
            } = request
            else {
                panic!("expected subscription, got: {line}");
            };
            assert_eq!(
                supports_decisions, expected,
                "Subscribe must follow the elicitation capability"
            );
            let response = json!({"type": "error", "id": id, "message": "subscription captured"});
            peer_writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let result = rig
            .runtime
            .create_new_session_connected(PathBuf::from("/acp-test"), reader, writer)
            .await;
        daemon.await.unwrap();
        assert!(result.is_err(), "mock daemon always rejects");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn without_capability_decision_is_answered_without_elicitation() {
    let mut rig = rig();
    rig.initialize(json!({})).await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));
    rig.runtime
        .handle_decision_request(
            &session,
            "dec-1".into(),
            "Deploy now?".into(),
            "tool-1".into(),
            decision_options(),
            rig.runtime.session_cancel_epoch("session-1").await,
        )
        .await
        .unwrap();
    let output = rig.drained_output();
    assert!(
        !output.contains("elicitation/create"),
        "no elicitation without the form capability, got: {output}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn decision_forwards_as_elicitation_and_accept_maps_to_option() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Option { index: 1 });
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
                epoch,
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let params = &elicitation["params"];
    assert_eq!(params["sessionId"], "session-1");
    assert_eq!(params["mode"], "form");
    assert_eq!(params["message"], "Deploy now?");
    let schema = &params["requestedSchema"];
    assert_eq!(schema["required"], json!(["answer"]));
    let answer = &schema["properties"]["answer"];
    assert_eq!(answer["type"], "string");
    assert_eq!(answer["oneOf"][0]["const"], "Yes");
    assert_eq!(answer["oneOf"][0]["title"], "Yes");
    assert_eq!(answer["oneOf"][0]["description"], "ships to production");
    assert_eq!(answer["oneOf"][1]["const"], "No");
    assert!(answer["oneOf"][1].get("description").is_none());
    // The trailing oneOf branch is the explicit free-text entry: it matches
    // any string outside the offered labels so schema-following clients can
    // submit a custom answer.
    assert_eq!(answer["oneOf"][2]["title"], "Other");
    assert_eq!(answer["oneOf"][2]["not"]["enum"], json!(["Yes", "No"]));
    assert!(serde_json::to_string(schema).unwrap().find("x-").is_none());

    // The client accepts the first option, over the wire.
    let reply_id = elicitation["id"].clone();
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"answer":"Yes"}}}}}}"#
    ))
    .await;

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("decision forwarding timed out")
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn free_form_answer_maps_to_text_choice() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    // A custom answer outside the offered labels must reach the daemon as a
    // free-form Text choice, the path DecisionRequest supports.
    let (reader, writer) = spawn_asserting_daemon(
        "dec-1",
        DecisionChoice::Text {
            text: "ship only to staging".into(),
        },
    );
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
                epoch,
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let reply_id = elicitation["id"].clone();
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"answer":"ship only to staging"}}}}}}"#
    ))
    .await;

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("free-form decision forwarding timed out")
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn decline_cancel_and_error_paths_answer_dismissed() {
    let cases = [
        r#"{"action":"decline"}"#,
        r#"{"action":"cancel"}"#,
        r#"__error__"#,
    ];
    for client_reply in cases {
        let mut rig = rig();
        rig.initialize(json!({"elicitation": {"form": {}}})).await;

        let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
        let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

        let runtime = rig.runtime.clone();
        let epoch = runtime.session_cancel_epoch("session-1").await;
        let forward = tokio::spawn(async move {
            runtime
                .handle_decision_request(
                    &session,
                    "dec-1".into(),
                    "Deploy now?".into(),
                    "tool-1".into(),
                    decision_options(),
                    epoch,
                )
                .await
        });

        let elicitation = rig.await_elicitation_for("session-1").await;
        let reply_id = elicitation["id"].clone();
        let wire_line = if client_reply == "__error__" {
            format!(
                r#"{{"jsonrpc":"2.0","id":{reply_id},"error":{{"code":-32601,"message":"Unsupported ACP method"}}}}"#
            )
        } else {
            format!(r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{client_reply}}}"#)
        };
        rig.client_says(&wire_line).await;

        tokio::time::timeout(Duration::from_secs(5), forward)
            .await
            .expect("decision forwarding timed out")
            .unwrap()
            .unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn session_cancel_dismisses_pending_elicitation() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));
    // session/cancel only forwards when a prompt is running.
    session.prompt_running.store(true, Ordering::SeqCst);
    rig.runtime
        .sessions
        .lock()
        .await
        .insert("session-1".into(), Arc::clone(&session));

    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
                epoch,
            )
            .await
    });

    let _ = rig.await_elicitation_for("session-1").await;

    rig.runtime
        .handle_session_cancel(JsonRpcMessage::from_request_parts(
            Some(json!(2)),
            "session/cancel",
            json!({"sessionId": "session-1"}),
        ))
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("pending elicitation must not hang the turn")
        .unwrap()
        .unwrap();
}

#[test]
fn elicitation_capability_requires_explicit_non_null_form() {
    assert!(parse_elicitation_form(&json!({
        "clientCapabilities": {"elicitation": {"form": {}}}
    })));
    assert!(!parse_elicitation_form(&json!({})));
    assert!(!parse_elicitation_form(&json!({
        "clientCapabilities": {"elicitation": null}
    })));
    assert!(!parse_elicitation_form(&json!({
        "clientCapabilities": {"elicitation": {"form": null}}
    })));
}

#[tokio::test]
async fn unknown_response_id_still_fails_loudly() {
    let mut rig = rig();
    rig.initialize(json!({})).await;
    rig.client_says(r#"{"jsonrpc":"2.0","id":999,"result":{}}"#)
        .await;
    let output = rig.drained_output();
    assert!(
        output.contains("JSON-RPC request missing method"),
        "unknown response ids must stay a protocol violation, got: {output}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn session_cancel_leaves_other_sessions_elicitation_pending() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    // Two sessions, each with a pending elicitation and an asserting daemon.
    let (reader_a, writer_a) = spawn_asserting_daemon("dec-a", DecisionChoice::Dismissed);
    let session_a = Arc::new(DaemonSession::new(
        "session-a".into(),
        reader_a,
        writer_a,
        10,
    ));
    session_a.prompt_running.store(true, Ordering::SeqCst);
    let (reader_b, writer_b) = spawn_asserting_daemon("dec-b", DecisionChoice::Option { index: 2 });
    let session_b = Arc::new(DaemonSession::new(
        "session-b".into(),
        reader_b,
        writer_b,
        10,
    ));
    session_b.prompt_running.store(true, Ordering::SeqCst);
    {
        let mut sessions = rig.runtime.sessions.lock().await;
        sessions.insert("session-a".into(), Arc::clone(&session_a));
        sessions.insert("session-b".into(), Arc::clone(&session_b));
    }

    let runtime = rig.runtime.clone();
    let runtime_for_b = rig.runtime.clone();
    let epoch_a = runtime.session_cancel_epoch("session-a").await;
    let epoch_b = runtime_for_b.session_cancel_epoch("session-b").await;
    let forward_a = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session_a,
                "dec-a".into(),
                "Deploy A?".into(),
                "tool-1".into(),
                decision_options(),
                epoch_a,
            )
            .await
    });
    let forward_b = tokio::spawn(async move {
        runtime_for_b
            .handle_decision_request(
                &session_b,
                "dec-b".into(),
                "Deploy B?".into(),
                "tool-1".into(),
                decision_options(),
                epoch_b,
            )
            .await
    });

    let elicitation_a = rig.await_elicitation_for("session-a").await;
    assert_eq!(elicitation_a["params"]["sessionId"], "session-a");
    let elicitation_b = rig.await_elicitation_for("session-b").await;
    assert_eq!(elicitation_b["params"]["sessionId"], "session-b");

    // Cancelling session A dismisses only its elicitation.
    rig.runtime
        .handle_session_cancel(JsonRpcMessage::from_request_parts(
            Some(json!(2)),
            "session/cancel",
            json!({"sessionId": "session-a"}),
        ))
        .await
        .unwrap();

    // Session B's client still holds the form: its answer must resolve
    // normally, carrying the chosen option to B's daemon decision.
    let reply_id = elicitation_b["id"].clone();
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"answer":"No"}}}}}}"#
    ))
    .await;

    tokio::time::timeout(Duration::from_secs(5), forward_a)
        .await
        .expect("cancelled elicitation must resolve, not hang")
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), forward_b)
        .await
        .expect("session-b elicitation must survive session-a cancel")
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn decision_spawned_before_cancel_never_elicits_after_it() {
    // Regression (PR review id 4899506120): the event loop captures the
    // session's cancel epoch before spawning the forwarding task. If a
    // session/cancel or turn teardown lands before that task reaches
    // registration, the stale epoch is refused: the client never sees the
    // elicitation and the daemon decision is answered dismissed instead of
    // hanging on a question that can no longer matter.
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    // The epoch the spawn would capture, then the cancel bumps it before the
    // task runs.
    let stale_epoch = rig.runtime.session_cancel_epoch("session-1").await;
    rig.runtime.cancel_pending_requests("session-1").await;

    let runtime = rig.runtime.clone();
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
                stale_epoch,
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("stale-epoch decision must resolve, not hang")
        .unwrap()
        .unwrap();
    let output = rig.drained_output();
    assert!(
        !output.contains("elicitation/create"),
        "a decision spawned before the cancel must not elicit after it, got: {output}"
    );
}

/// Two options sharing a label must stay distinguishable: the schema consts
/// get `label (2)` for the second, and an accepted suffixed answer maps back
/// to the second option rather than the first.
#[cfg(unix)]
#[tokio::test]
async fn duplicate_labels_stay_submittable() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let options = vec![
        DecisionOption {
            label: "Deploy".into(),
            detail: Some("blue-green".into()),
        },
        DecisionOption {
            label: "Deploy".into(),
            detail: Some("rolling".into()),
        },
    ];
    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Option { index: 2 });
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Which deploy?".into(),
                "tool-1".into(),
                options,
                epoch,
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let answer = &elicitation["params"]["requestedSchema"]["properties"]["answer"];
    assert_eq!(answer["oneOf"][0]["const"], "Deploy");
    assert_eq!(answer["oneOf"][1]["const"], "Deploy (2)");
    assert_eq!(
        answer["oneOf"][2]["not"]["enum"],
        json!(["Deploy", "Deploy (2)"])
    );

    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{{"action":"accept","content":{{"answer":"Deploy (2)"}}}}}}"#,
        elicitation["id"]
    ))
    .await;

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("decision forwarding timed out")
        .unwrap()
        .unwrap();
}

/// A literal `label (2)` option must not collide with the suffixed const of
/// a repeated `label` option: consts stay unique and each suffixed answer
/// maps back to the option it was generated for.
#[cfg(unix)]
#[tokio::test]
async fn literal_suffixed_label_does_not_collide() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let options = vec![
        DecisionOption {
            label: "Deploy".into(),
            detail: None,
        },
        DecisionOption {
            label: "Deploy".into(),
            detail: None,
        },
        DecisionOption {
            label: "Deploy (2)".into(),
            detail: None,
        },
    ];
    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Option { index: 3 });
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Which deploy?".into(),
                "tool-1".into(),
                options,
                epoch,
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let answer = &elicitation["params"]["requestedSchema"]["properties"]["answer"];
    assert_eq!(answer["oneOf"][0]["const"], "Deploy");
    assert_eq!(answer["oneOf"][1]["const"], "Deploy (2)");
    assert_eq!(answer["oneOf"][2]["const"], "Deploy (2) (2)");

    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{{"action":"accept","content":{{"answer":"Deploy (2) (2)"}}}}}}"#,
        elicitation["id"]
    ))
    .await;

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("decision forwarding timed out")
        .unwrap()
        .unwrap();
}

/// A daemon-side task that acknowledges one decision response with a bare
/// `Done { id }` and then keeps the socket open, so a later question on the
/// same session stays pending.
fn spawn_acking_daemon() -> (crate::transport::ReadHalf, crate::transport::WriteHalf) {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let (peer_reader, mut peer_writer) = peer.into_split();
    tokio::spawn(async move {
        let mut reader = BufReader::new(peer_reader);
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        let request: Request = serde_json::from_str(&line).unwrap();
        let Request::DecisionResponse { id, .. } = request else {
            panic!("expected decision response, got: {line}");
        };
        let done = json!({"type": "done", "id": id});
        peer_writer
            .write_all(format!("{done}\n").as_bytes())
            .await
            .unwrap();
        std::future::pending::<()>().await;
    });
    (reader, writer)
}

/// The daemon acknowledges our `decision_response` with a bare `Done { id }`.
/// That is not a turn end: a question already pending on the same session
/// must survive it, while a real turn end still retires pending questions.
#[cfg(unix)]
#[tokio::test]
async fn decision_ack_done_keeps_a_pending_question_alive() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let (reader, writer) = spawn_acking_daemon();
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));
    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let session_for_answer = Arc::clone(&session);
    let answered = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session_for_answer,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
                epoch,
            )
            .await
    });
    let elicitation = rig.await_elicitation_for("session-1").await;
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{{"action":"accept","content":{{"answer":"Yes"}}}}}}"#,
        elicitation["id"]
    ))
    .await;
    tokio::time::timeout(Duration::from_secs(5), answered)
        .await
        .expect("first decision timed out")
        .unwrap()
        .unwrap();
    let ack_id = {
        let acks = session.idle.decision_ack_ids.lock().await;
        assert_eq!(acks.len(), 1, "the answer's request id must be tracked");
        *acks.iter().next().expect("one tracked ack id")
    };

    // Second question on the same session: still pending when the
    // acknowledgment arrives.
    let runtime2 = rig.runtime.clone();
    let session_for_spawn = Arc::clone(&session);
    let epoch2 = runtime2.session_cancel_epoch("session-1").await;
    let pending = tokio::spawn(async move {
        runtime2
            .handle_decision_request(
                &session_for_spawn,
                "dec-2".into(),
                "Ask again?".into(),
                "tool-2".into(),
                decision_options(),
                epoch2,
            )
            .await
    });
    let elicitation2 = rig.await_elicitation_for("session-1").await;

    let mut mapper = rig.runtime.event_mapper(&session);
    rig.runtime
        .write_idle_event(&session, &mut mapper, ServerEvent::Done { id: ack_id })
        .await
        .unwrap();

    // The form is still answerable: the client's reply reaches the daemon.
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{{"action":"accept","content":{{"answer":"No"}}}}}}"#,
        elicitation2["id"]
    ))
    .await;
    tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("the acknowledged Done must not dismiss a pending question")
        .unwrap()
        .unwrap();
}

/// A `Done` that is not an acknowledgment is a turn end and retires the
/// session's pending questions without a client reply.
#[cfg(unix)]
#[tokio::test]
async fn turn_end_done_retires_pending_questions() {
    let mut rig = rig();
    rig.initialize(json!({"elicitation": {"form": {}}})).await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));
    let runtime = rig.runtime.clone();
    let epoch = runtime.session_cancel_epoch("session-1").await;
    let session_for_spawn = Arc::clone(&session);
    let pending = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session_for_spawn,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
                epoch,
            )
            .await
    });
    let _ = rig.await_elicitation_for("session-1").await;

    let mut mapper = rig.runtime.event_mapper(&session);
    rig.runtime
        .write_idle_event(&session, &mut mapper, ServerEvent::Done { id: 9_999 })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("a turn end must retire pending questions")
        .unwrap()
        .unwrap();
}
