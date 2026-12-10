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

async fn rig() -> ElicitationRig {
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

    async fn initialize(&self, params: Value) {
        self.runtime
            .handle_message(JsonRpcMessage::from_request_parts(
                Some(json!(1)),
                "initialize",
                params,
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
        (
            json!({"clientCapabilities": {"elicitation": {"form": {}}}}),
            true,
        ),
        // ACP v2 clients may declare capabilities instead of
        // clientCapabilities.
        (json!({"capabilities": {"elicitation": {"form": {}}}}), true),
        (json!({}), false),
    ] {
        let rig = rig().await;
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
    let mut rig = rig().await;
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
async fn decision_forwards_as_question_form_and_accept_maps_to_option() {
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Option { index: 1 });
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let params = &elicitation["params"];
    assert_eq!(params["sessionId"], "session-1");
    assert_eq!(params["toolCallId"], "tool-1");
    assert_eq!(params["mode"], "form");
    assert_eq!(params["message"], "Deploy now?");
    let schema = &params["requestedSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["question_0"]));
    let choice_field = &schema["properties"]["question_0"];
    assert_eq!(choice_field["type"], "string");
    assert_eq!(choice_field["title"], "Deploy now?");
    assert_eq!(choice_field["oneOf"][0]["const"], "Yes");
    assert_eq!(choice_field["oneOf"][0]["title"], "Yes");
    assert_eq!(
        choice_field["oneOf"][0]["description"],
        "ships to production"
    );
    assert_eq!(choice_field["oneOf"][1]["const"], "No");
    assert!(choice_field["oneOf"][1].get("description").is_none());
    // The custom-answer path: a schema-following client can select "Other"
    // in the choice field and write the free-form text next to it.
    assert_eq!(choice_field["oneOf"][2]["const"], "Other");
    assert_eq!(choice_field["oneOf"][2]["title"], "Other");
    let custom_field = &schema["properties"]["question_0_custom"];
    assert_eq!(custom_field["type"], "string");
    assert_eq!(custom_field["title"], "Other");
    assert!(serde_json::to_string(schema).unwrap().find("x-").is_none());

    // The client accepts the first option, over the wire.
    let reply_id = elicitation["id"].clone();
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"question_0":"Yes"}}}}}}"#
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
async fn accept_custom_text_maps_to_free_form_answer() {
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

    let (reader, writer) = spawn_asserting_daemon(
        "dec-1",
        DecisionChoice::Text {
            text: "ship on Friday".into(),
        },
    );
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let reply_id = elicitation["id"].clone();
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"question_0":"Other","question_0_custom":"ship on Friday"}}}}}}"#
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
async fn custom_text_wins_over_a_listed_choice() {
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

    // A client that fills both rows (e.g. prefill UIs) must deliver its
    // written text, not the listed label it also left selected.
    let (reader, writer) = spawn_asserting_daemon(
        "dec-1",
        DecisionChoice::Text {
            text: "ship on Friday".into(),
        },
    );
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

    let runtime = rig.runtime.clone();
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let reply_id = elicitation["id"].clone();
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"question_0":"Yes","question_0_custom":"ship on Friday"}}}}}}"#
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
async fn decline_cancel_and_error_paths_answer_dismissed() {
    let cases = [
        r#"{"action":"decline"}"#,
        r#"{"action":"cancel"}"#,
        "__error__",
    ];
    for client_reply in cases {
        let mut rig = rig().await;
        rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
            .await;

        let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
        let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

        let runtime = rig.runtime.clone();
        let forward = tokio::spawn(async move {
            runtime
                .handle_decision_request(
                    &session,
                    "dec-1".into(),
                    "Deploy now?".into(),
                    "tool-1".into(),
                    decision_options(),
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
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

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
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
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

    // The spec-mandated $/cancel_request reaches the client before the
    // daemon's Dismissed answer resolves the waiter.
    let output = rig.drained_output();
    assert!(
        output.contains("$/cancel_request"),
        "cancel must announce $/cancel_request, got: {output}"
    );

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("pending elicitation must not hang the turn")
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn late_client_response_after_cancel_is_ignored() {
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));
    session.prompt_running.store(true, Ordering::SeqCst);
    rig.runtime
        .sessions
        .lock()
        .await
        .insert("session-1".into(), Arc::clone(&session));

    let runtime = rig.runtime.clone();
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
            )
            .await
    });

    let elicitation = rig.await_elicitation_for("session-1").await;
    let reply_id = elicitation["id"].clone();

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
        .expect("cancelled elicitation must resolve, not hang")
        .unwrap()
        .unwrap();

    // The client answers after cancellation: consumed silently, no error.
    rig.client_says(&format!(
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"cancel"}}}}"#
    ))
    .await;
    let output = rig.drained_output();
    assert!(
        !output.contains("missing method"),
        "late answer to a cancelled request must not be rejected, got: {output}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn session_close_cancels_pending_elicitation() {
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

    let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
    let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));
    session.prompt_running.store(true, Ordering::SeqCst);
    rig.runtime
        .sessions
        .lock()
        .await
        .insert("session-1".into(), Arc::clone(&session));

    let runtime = rig.runtime.clone();
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                "tool-1".into(),
                decision_options(),
            )
            .await
    });

    let _ = rig.await_elicitation_for("session-1").await;

    rig.runtime
        .handle_session_close(JsonRpcMessage::from_request_parts(
            Some(json!(2)),
            "session/close",
            json!({"sessionId": "session-1"}),
        ))
        .await
        .unwrap();

    let output = rig.drained_output();
    assert!(
        output.contains("$/cancel_request"),
        "session/close must cancel pending elicitations, got: {output}"
    );

    tokio::time::timeout(Duration::from_secs(5), forward)
        .await
        .expect("close must resolve the pending elicitation")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn unknown_response_id_still_fails_loudly() {
    let mut rig = rig().await;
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
    let mut rig = rig().await;
    rig.initialize(json!({"clientCapabilities": {"elicitation": {"form": {}}} }))
        .await;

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
    let forward_a = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session_a,
                "dec-a".into(),
                "Deploy A?".into(),
                "tool-a".into(),
                decision_options(),
            )
            .await
    });
    let forward_b = tokio::spawn(async move {
        runtime_for_b
            .handle_decision_request(
                &session_b,
                "dec-b".into(),
                "Deploy B?".into(),
                "tool-b".into(),
                decision_options(),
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
        r#"{{"jsonrpc":"2.0","id":{reply_id},"result":{{"action":"accept","content":{{"question_0":"No"}}}}}}"#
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
