//! Purpose: Exercise concurrent ACP control and cancellation dispatch.
//! Invariants: Requests are serialized on private fixture streams without a live daemon.
//! Outbound module/file tree:
//! src/cli/acp/control_dispatch_tests.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tokio [test]
//! ├── src/cli/acp.rs
//! └── src/cli/acp/control.rs
use super::*;

#[tokio::test]
async fn configuration_dispatch_keeps_input_available_for_cancel() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("fixture".into(), reader, writer, 1));
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (output, capture) = tokio::io::duplex(65536);
    runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    runtime.handle_message(JsonRpcMessage::parse(r#"{"jsonrpc":"2.0","id":1,"method":"session/set_reasoning_effort","params":{"sessionId":"fixture","effort":"high"}}"#).unwrap()).await.unwrap();
    let (read, _write) = peer.into_split();
    let mut read = BufReader::new(read);
    let mut line = String::new();
    read.read_line(&mut line).await.unwrap();
    assert!(matches!(
        serde_json::from_str::<Request>(&line).unwrap(),
        Request::SetReasoningEffort { .. }
    ));
    runtime
        .handle_message(
            JsonRpcMessage::parse(
                r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"fixture"}}"#,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut capture = BufReader::new(capture);
    line.clear();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        capture.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 1);
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cancelled")
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancel_immediately_after_prompt_dispatch_is_not_reset_by_spawned_task() {
    let (client, _peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("fixture".into(), reader, writer, 1));
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (output, capture) = tokio::io::duplex(65536);
    runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    runtime.handle_session_prompt(JsonRpcMessage::parse(r#"{"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"sessionId":"fixture","prompt":[{"type":"text","text":"/models"}]}}"#).unwrap()).await.unwrap();
    runtime
        .handle_session_cancel(JsonRpcMessage {
            id: None,
            method: Some("session/cancel".into()),
            params: json!({"sessionId":"fixture"}),
        })
        .await
        .unwrap();
    let mut capture = BufReader::new(capture);
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        capture.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["stopReason"],
        "cancelled"
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));
}
