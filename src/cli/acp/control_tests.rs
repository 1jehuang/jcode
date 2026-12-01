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

fn route(provider: &str) -> Value {
    json!({"model":"shared","provider":provider,"api_method":"openai-compatible","available":true,"detail":""})
}

/// Model options in the next `config_option_update`, as (value, name).
async fn next_model_options(
    capture: &mut BufReader<tokio::io::DuplexStream>,
) -> Vec<(String, String)> {
    let mut line = String::new();
    capture.read_line(&mut line).await.unwrap();
    let update: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        update["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    update["params"]["update"]["configOptions"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["value"].as_str().unwrap().into(),
                o["name"].as_str().unwrap().into(),
            )
        })
        .collect()
}

fn has_route(options: &[(String, String)], label: &str) -> bool {
    options
        .iter()
        .any(|(value, name)| value.starts_with("jcode-route:") && name == label)
}

/// A session that knows `shared` through OpenAI, and the update forwarder's mapper.
async fn routed_session(session: &DaemonSession) -> EventMapper {
    *session.ui_state.lock().await = SessionUiState::from_history_fields(
        Some("OpenAI".into()),
        Some("shared".into()),
        vec!["shared".into()],
        vec![serde_json::from_value(route("OpenAI")).unwrap()],
        None,
    );
    EventMapper::new("fixture".into(), AcpProfile::Standard)
}

fn models_updated(routes: Vec<Value>) -> ServerEvent {
    serde_json::from_value(json!({"type":"available_models_updated",
        "available_models":["shared"],"available_model_routes":routes}))
    .unwrap()
}

/// Every request the session sent until it closed its socket.
async fn requests_until_closed(read: crate::transport::ReadHalf) -> Vec<Request> {
    let mut read = BufReader::new(read);
    let mut requests = Vec::new();
    let mut line = String::new();
    while read.read_line(&mut line).await.unwrap() > 0 {
        requests.push(serde_json::from_str(&line).unwrap());
        line.clear();
    }
    requests
}

#[tokio::test]
async fn slim_models_update_fetches_full_catalog_once_and_pushes_new_provider_routes() {
    let (runtime, session, daemon, capture) = fixture();
    let mut capture = BufReader::new(capture);
    let mut mapper = routed_session(&session).await;
    for _ in 0..2 {
        runtime
            .forward_daemon_event(&session, &mut mapper, models_updated(vec![]))
            .await
            .unwrap();
        assert!(has_route(
            &next_model_options(&mut capture).await,
            "shared (OpenAI, openai-compatible)"
        ));
    }
    let (read, mut write) = daemon.into_split();
    let peer = tokio::spawn(async move {
        let mut read = BufReader::new(read);
        let mut line = String::new();
        read.read_line(&mut line).await.unwrap();
        let Request::GetModelCatalog { id: fetch, .. } = serde_json::from_str(&line).unwrap()
        else {
            panic!("expected a catalog fetch, got {line}")
        };
        line.clear();
        read.read_line(&mut line).await.unwrap();
        let Request::GetHistory { id: control } = serde_json::from_str(&line).unwrap() else {
            panic!("expected the pending control request, got {line}")
        };
        // The fetch reply lands while another control request owns the wire.
        emit(
            &mut write,
            json!({"type":"history","id":fetch,"session_id":"fixture","messages":[],
            "provider_name":"OpenAI","provider_model":"shared","available_models":["shared"],
            "available_model_routes":[route("OpenAI"), route("NewGateway")]}),
        )
        .await;
        emit(
            &mut write,
            json!({"type":"history","id":control,"session_id":"fixture","messages":[]}),
        )
        .await;
        requests_until_closed(read.into_inner()).await
    });
    request_history(&session).await.unwrap();
    let deferred = session.read_event().await.unwrap();
    runtime
        .forward_daemon_event(&session, &mut mapper, deferred)
        .await
        .unwrap();
    let options = next_model_options(&mut capture).await;
    assert!(
        has_route(&options, "shared (NewGateway, openai-compatible)"),
        "{options:?}"
    );
    assert!(has_route(&options, "shared (OpenAI, openai-compatible)"));
    drop(session);
    assert!(
        peer.await.unwrap().is_empty(),
        "the second slim update must not fetch again"
    );
}

#[tokio::test]
async fn models_update_with_routes_does_not_fetch_catalog() {
    let (runtime, session, daemon, capture) = fixture();
    let mut capture = BufReader::new(capture);
    let mut mapper = routed_session(&session).await;
    runtime
        .forward_daemon_event(
            &session,
            &mut mapper,
            models_updated(vec![route("NewGateway")]),
        )
        .await
        .unwrap();
    assert!(has_route(
        &next_model_options(&mut capture).await,
        "shared (NewGateway, openai-compatible)"
    ));
    drop(session);
    let (read, _write) = daemon.into_split();
    assert!(requests_until_closed(read).await.is_empty());
}

#[tokio::test]
async fn failed_catalog_fetch_keeps_known_routes_and_allows_another() {
    let (runtime, session, daemon, capture) = fixture();
    let mut capture = BufReader::new(capture);
    let mut mapper = routed_session(&session).await;
    let (read, _write) = daemon.into_split();
    runtime
        .forward_daemon_event(&session, &mut mapper, models_updated(vec![]))
        .await
        .unwrap();
    assert!(has_route(
        &next_model_options(&mut capture).await,
        "shared (OpenAI, openai-compatible)"
    ));
    let mut read = BufReader::new(read);
    let mut line = String::new();
    read.read_line(&mut line).await.unwrap();
    let Request::GetModelCatalog { id, .. } = serde_json::from_str(&line).unwrap() else {
        panic!("expected a catalog fetch, got {line}")
    };
    let failed: ServerEvent =
        serde_json::from_value(json!({"type":"error","id":id,"message":"catalog failed"})).unwrap();
    runtime
        .forward_daemon_event(&session, &mut mapper, failed)
        .await
        .unwrap();
    assert!(
        session
            .ui_state
            .lock()
            .await
            .model_choices()
            .iter()
            .any(|(_, name)| name == "shared (OpenAI, openai-compatible)")
    );
    runtime
        .forward_daemon_event(&session, &mut mapper, models_updated(vec![]))
        .await
        .unwrap();
    line.clear();
    read.read_line(&mut line).await.unwrap();
    assert!(matches!(
        serde_json::from_str(&line).unwrap(),
        Request::GetModelCatalog { id: next, .. } if next != id
    ));
}
