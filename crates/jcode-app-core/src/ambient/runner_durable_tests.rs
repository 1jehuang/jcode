//! Purpose: Exercise real scheduled runner retry and visible cancellation receipts.
//! Invariants: Tests use an isolated home, runtime, socket and no user sessions.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/runner_durable_tests.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/runner.rs
//! ├── crates/jcode-app-core/src/ambient/runner_tests.rs
//! ├── crates/jcode-app-core/src/tool/ambient.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── external: chrono [test]
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: tokio [test]
use super::*;
use crate::ambient::{AmbientManager, DeliveryState, ScheduleRequest};

#[cfg(unix)]
#[tokio::test]
async fn accepted_notification_without_done_has_deadline() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let socket = temp.path().join("stalled.sock");
    let _socket = EnvVarGuard::set_path("JCODE_SOCKET", &socket);
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut request = String::new();
        BufReader::new(read).read_line(&mut request).await.unwrap();
        assert!(request.contains("notify_session"));
        write
            .write_all(b"{\"type\":\"ack\",\"id\":1}\n")
            .await
            .unwrap();
        std::future::pending::<()>().await;
    });
    let runner = AmbientRunnerHandle::new(Arc::new(crate::safety::SafetySystem::new()));
    let start = std::time::Instant::now();
    let error = runner
        .notify_live_session_with_timeout("fixture", "wake", Duration::from_millis(40))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outcome uncertain"), "{error:#}");
    assert!(start.elapsed() < Duration::from_secs(1));
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_delivery_requeues_and_list_exposes_uncertain_and_cancelled() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let _runtime = EnvVarGuard::set_path("JCODE_RUNTIME_DIR", temp.path());
    let socket = temp.path().join("absent.sock");
    let _socket = EnvVarGuard::set_path("JCODE_SOCKET", &socket);
    let _test = EnvVarGuard::set_path("JCODE_TEST_SESSION", std::path::Path::new("1"));
    let mut manager = AmbientManager::new().unwrap();
    let id = manager
        .schedule(ScheduleRequest {
            wake_in_minutes: None,
            wake_at: Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
            context: "isolated delivery failure".into(),
            priority: Priority::Normal,
            target: ScheduleTarget::Session {
                session_id: "missing-fixture-session".into(),
            },
            created_by_session: "fixture-owner".into(),
            working_dir: Some(temp.path().display().to_string()),
            task_description: None,
            relevant_files: vec![],
            git_branch: None,
            additional_context: None,
        })
        .unwrap();
    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let runner = AmbientRunnerHandle::new(Arc::new(crate::safety::SafetySystem::new()));
    runner.deliver_ready_direct_items(&provider).await.unwrap();
    assert_eq!(AmbientManager::new().unwrap().queue().len(), 1);
    assert!(matches!(
        manager.queue_mut().delivery_states().unwrap()[0].1,
        DeliveryState::Retry { .. }
    ));
    assert!(runner.queue_json().await.contains("retry"));
    use crate::tool::Tool;
    let tool = crate::tool::ambient::ScheduleTool::new();
    let context = |owner: &str| crate::tool::ToolContext {
        session_id: owner.into(),
        message_id: "fixture-message".into(),
        tool_call_id: "fixture-call".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    };
    let visible = tool
        .execute(
            serde_json::json!({"action":"list"}),
            context("fixture-owner"),
        )
        .await
        .unwrap();
    assert!(visible.output.contains(&id));
    let hidden = tool
        .execute(
            serde_json::json!({"action":"list"}),
            context("another-owner"),
        )
        .await
        .unwrap();
    assert!(!hidden.output.contains(&id));
    assert!(!hidden.output.contains("isolated delivery failure"));
    manager.cancel_schedule(&id).unwrap().unwrap();
    assert!(runner.queue_json().await.contains("cancelled"));
    assert!(AmbientManager::new().unwrap().queue().is_empty());
}
