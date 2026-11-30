//! Purpose: Exercise ACP control cancellation, event preservation and output cleanup.
//! Invariants: Protocol fixtures use private streams and never contact a daemon or provider.
//! Outbound module/file tree:
//! src/cli/acp/control_tests.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tokio [test]
//! ├── src/cli/acp.rs
//! └── src/cli/acp/control.rs
use super::*;
use std::time::Duration;

fn fixture() -> (
    AcpRuntime,
    Arc<DaemonSession>,
    crate::transport::Stream,
    tokio::io::DuplexStream,
) {
    let (client, daemon) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let mut session = DaemonSession::new("fixture".into(), reader, writer, 1);
    session.control_timeout = Duration::from_millis(100);
    let session = Arc::new(session);
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (output, capture) = tokio::io::duplex(65536);
    runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
    (runtime, session, daemon, capture)
}

async fn emit(writer: &mut WriteHalf, event: Value) {
    writer
        .write_all(format!("{event}\n").as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn actual_catalog_prompt_cancel_before_ack_cleans_up_and_reports_cancelled() {
    let (runtime, session, daemon, capture) = fixture();
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    session.prompt_running.store(true, Ordering::SeqCst);
    let owner = runtime.clone();
    let prompt = session.clone();
    let task = tokio::spawn(async move {
        owner
            .run_prompt(json!(1), prompt, "/models".into(), vec![], None)
            .await
    });
    let (read, _write) = daemon.into_split();
    let mut read = BufReader::new(read);
    let mut line = String::new();
    read.read_line(&mut line).await.unwrap();
    assert!(matches!(
        serde_json::from_str::<Request>(&line).unwrap(),
        Request::GetModelCatalog { .. }
    ));
    runtime
        .handle_session_cancel(JsonRpcMessage {
            id: None,
            method: Some("session/cancel".into()),
            params: json!({"sessionId":"fixture"}),
        })
        .await
        .unwrap();
    task.await.unwrap().unwrap();
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    let mut output = BufReader::new(capture);
    line.clear();
    output.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["stopReason"],
        "cancelled"
    );
}

#[tokio::test]
async fn actual_effort_prompt_timeout_releases_admission() {
    let (runtime, session, _daemon, _capture) = fixture();
    session.prompt_running.store(true, Ordering::SeqCst);
    let error = runtime
        .run_prompt(
            json!(1),
            session.clone(),
            "/effort high".into(),
            vec![],
            None,
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("timed out"));
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(session.active_prompt_id.lock().unwrap().is_none());
}

#[tokio::test]
async fn catalog_wait_preserves_unrelated_history_turn_and_other_request_errors() {
    let (_runtime, session, daemon, _capture) = fixture();
    let (read, mut write) = daemon.into_split();
    let peer = tokio::spawn(async move {
        let mut read = BufReader::new(read);
        let mut line = String::new();
        read.read_line(&mut line).await.unwrap();
        let Request::GetModelCatalog { id, .. } = serde_json::from_str(&line).unwrap() else {
            panic!()
        };
        emit(&mut write, json!({"type":"text_delta","text":"preserved"})).await;
        emit(
            &mut write,
            json!({"type":"error","id":999,"message":"other owner"}),
        )
        .await;
        emit(
            &mut write,
            json!({"type":"history","id":998,"session_id":"other","messages":[]}),
        )
        .await;
        emit(
            &mut write,
            json!({"type":"history","id":id,"session_id":"fixture","messages":[]}),
        )
        .await;
    });
    request_model_catalog(&session).await.unwrap();
    assert!(
        matches!(session.read_event().await.unwrap(), ServerEvent::TextDelta { text } if text == "preserved")
    );
    assert!(matches!(
        session.read_event().await.unwrap(),
        ServerEvent::Error { id: 999, .. }
    ));
    assert!(matches!(
        session.read_event().await.unwrap(),
        ServerEvent::History { id: 998, .. }
    ));
    peer.await.unwrap();
}

#[tokio::test]
async fn broken_output_in_ordinary_prompt_releases_state_and_accepts_fresh_prompt() {
    let (runtime, session, daemon, capture) = fixture();
    drop(capture);
    let (read, mut write) = daemon.into_split();
    let peer = tokio::spawn(async move {
        let mut read = BufReader::new(read);
        let mut line = String::new();
        read.read_line(&mut line).await.unwrap();
        assert!(matches!(
            serde_json::from_str::<Request>(&line).unwrap(),
            Request::Message { .. }
        ));
        emit(
            &mut write,
            json!({"type":"text_delta","text":"output closed"}),
        )
        .await;
    });
    session.prompt_running.store(true, Ordering::SeqCst);
    assert!(
        runtime
            .run_prompt(
                json!(1),
                session.clone(),
                "fixture prompt".into(),
                vec![],
                None
            )
            .await
            .is_err()
    );
    peer.await.unwrap();
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(session.active_prompt_id.lock().unwrap().is_none());
    assert!(
        session
            .prompt_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    );
    assert!(
        runtime
            .run_prompt(json!(2), session.clone(), "/model".into(), vec![], None)
            .await
            .is_err()
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));
}
