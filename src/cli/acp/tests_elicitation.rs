//! ACP elicitation/create forwarding of daemon `ask_user` decisions.

use super::session::DaemonSession;
use super::*;
use crate::protocol::{DecisionChoice, DecisionOption};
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
}

fn rig() -> ElicitationRig {
    let (buffer_tx, buffer_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let captured = tokio::io::BufWriter::new(CaptureWriter { tx: buffer_tx });
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime.stdout = Arc::new(Mutex::new(Box::new(captured) as _));
    ElicitationRig { runtime, buffer_rx }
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
            .handle_message(JsonRpcMessage {
                id: Some(json!(1)),
                method: Some("initialize".to_string()),
                params: json!({"clientCapabilities": client_capabilities}),
            })
            .await
            .unwrap();
    }

    /// Wait until the runtime wrote an `elicitation/create` to the client and
    /// return its full JSON-RPC line.
    async fn await_elicitation(&mut self) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let output = self.drained_output();
            for line in output.lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line)
                    && value["method"] == "elicitation/create"
                {
                    return value;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "elicitation/create never reached the client, output so far: {output}"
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
        let mut rig = rig();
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
            decision_options(),
            "ask-1".into(),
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
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                decision_options(),
                "ask-1".into(),
            )
            .await
    });

    let elicitation = rig.await_elicitation().await;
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
    assert!(serde_json::to_string(schema).unwrap().find("x-").is_none());

    // The client accepts the first option.
    rig.runtime
        .handle_message(JsonRpcMessage {
            id: Some(elicitation["id"].clone()),
            method: None,
            params: json!({"result": {"action": "accept", "content": {"answer": "Yes"}}}),
        })
        .await
        .unwrap();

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
        (json!({"result": {"action": "decline"}}), false),
        (json!({"result": {"action": "cancel"}}), false),
        (
            json!({"error": {"code": -32601, "message": "Unsupported ACP method"}}),
            true,
        ),
    ];
    for (client_reply, is_error) in cases {
        let mut rig = rig();
        rig.initialize(json!({"elicitation": {"form": {}}})).await;

        let (reader, writer) = spawn_asserting_daemon("dec-1", DecisionChoice::Dismissed);
        let session = Arc::new(DaemonSession::new("session-1".into(), reader, writer, 10));

        let runtime = rig.runtime.clone();
        let forward = tokio::spawn(async move {
            runtime
                .handle_decision_request(
                    &session,
                    "dec-1".into(),
                    "Deploy now?".into(),
                    decision_options(),
                    "ask-1".into(),
                )
                .await
        });

        let elicitation = rig.await_elicitation().await;
        let mut params = json!({});
        if is_error {
            params["error"] = client_reply["error"].clone();
        } else {
            params["result"] = client_reply["result"].clone();
        }
        rig.runtime
            .handle_message(JsonRpcMessage {
                id: Some(elicitation["id"].clone()),
                method: None,
                params,
            })
            .await
            .unwrap();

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
    let forward = tokio::spawn(async move {
        runtime
            .handle_decision_request(
                &session,
                "dec-1".into(),
                "Deploy now?".into(),
                decision_options(),
                "ask-1".into(),
            )
            .await
    });

    let _ = rig.await_elicitation().await;

    rig.runtime
        .handle_session_cancel(JsonRpcMessage {
            id: Some(json!(2)),
            method: Some("session/cancel".to_string()),
            params: json!({"sessionId": "session-1"}),
        })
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
    assert!(
        ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"elicitation": {"form": {}}}
        }))
        .elicitation_form
    );
    assert!(!ClientCapabilities::from_params(&json!({})).elicitation_form);
    assert!(
        !ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"elicitation": null}
        }))
        .elicitation_form
    );
    assert!(
        !ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"elicitation": {"form": null}}
        }))
        .elicitation_form
    );
}

#[tokio::test]
async fn unknown_response_id_still_fails_loudly() {
    let mut rig = rig();
    rig.initialize(json!({})).await;
    rig.runtime
        .handle_message(JsonRpcMessage {
            id: Some(json!(999)),
            method: None,
            params: json!({"result": {}}),
        })
        .await
        .unwrap();
    let output = rig.drained_output();
    assert!(
        output.contains("JSON-RPC request missing method"),
        "unknown response ids must stay a protocol violation, got: {output}"
    );
}
