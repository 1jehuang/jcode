//! Purpose: Verify ACP control frame recovery and close semantics.
//! Invariants: Fixtures use private daemon streams with no external effects.
//! Outbound module/file tree:
//! src/cli/acp/control_edge_tests.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tokio [test]
//! ├── src/cli/acp.rs
//! └── src/cli/acp/control.rs
use super::*;
use std::time::Duration;

#[tokio::test]
async fn timeout_keeps_partial_daemon_frame_for_next_reader() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let mut session = DaemonSession::new("fixture".into(), reader, writer, 1);
    session.control_timeout = Duration::from_millis(30);
    let (_, mut writer) = peer.into_split();
    writer
        .write_all(b"{\"type\":\"text_delta\",\"text\":\"half")
        .await
        .unwrap();
    assert!(
        wait_for_effort_changed(&session, 1)
            .await
            .unwrap_err()
            .to_string()
            .contains("timed out")
    );
    writer.write_all(b" frame\"}\n").await.unwrap();
    assert!(
        matches!(session.read_event().await.unwrap(), ServerEvent::TextDelta { text } if text == "half frame")
    );
}

#[tokio::test]
async fn model_acknowledgement_preserves_mutation_when_cancel_arrives_after_reply() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("fixture".into(), reader, writer, 1);
    let (_, mut writer) = peer.into_split();
    let event = json!({"type":"model_changed","id":1,"model":"applied-model","provider_name":"openai","error":null});
    writer
        .write_all(format!("{event}\n").as_bytes())
        .await
        .unwrap();
    wait_for_model_changed(&session, 1).await.unwrap();
    session.cancel_requested.store(true, Ordering::SeqCst);
    session.cancel_notify.notify_waiters();
    assert_eq!(
        session.ui_state.lock().await.model.as_deref(),
        Some("applied-model")
    );
}

#[tokio::test]
async fn session_close_wakes_catalog_prompt_and_releases_reader() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("fixture".into(), reader, writer, 1));
    session.prompt_running.store(true, Ordering::SeqCst);
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime.stdout = Arc::new(Mutex::new(Box::new(tokio::io::sink())));
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    let owner = runtime.clone();
    let prompt = session.clone();
    let task = tokio::spawn(async move {
        owner
            .run_prompt(json!(1), prompt, "/models".into(), vec![], None)
            .await
    });
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    runtime
        .handle_session_close(JsonRpcMessage {
            id: Some(json!(2)),
            method: Some("session/close".into()),
            params: json!({"sessionId":"fixture"}),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(session.reader.try_lock().is_ok());
    assert!(!runtime.sessions.lock().await.contains_key("fixture"));
}
