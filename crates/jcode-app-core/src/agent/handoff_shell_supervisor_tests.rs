use super::bash_completion::NoRequestProvider;
use super::*;

#[cfg(unix)]
#[tokio::test]
async fn reload_persistable_self_signal_stops_before_late_side_effect() {
    check_self_signal(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn reload_persistable_shell_initializes_environment_once() {
    let directory = tempfile::tempdir().unwrap();
    let session = format!(
        "shell-init-{}",
        directory.path().file_name().unwrap().to_string_lossy()
    );
    let init = directory.path().join("init.sh");
    let trace = directory.path().join("trace");
    std::fs::write(&init, "printf 'initialized\\n' >> \"$INIT_TRACE\"\n").unwrap();
    crate::session_env::set_session_env(
        &session,
        std::collections::HashMap::from([
            ("BASH_ENV".into(), init.to_string_lossy().into_owned()),
            ("INIT_TRACE".into(), trace.to_string_lossy().into_owned()),
        ]),
    )
    .unwrap();
    let registry = Registry::new(Arc::new(NoRequestProvider)).await;
    let ctx = ToolContext {
        session_id: session.clone(),
        message_id: "message".into(),
        tool_call_id: "shell-init".into(),
        working_dir: Some(directory.path().to_owned()),
        stdin_request_tx: None,
        graceful_shutdown_signal: Some(InterruptSignal::new()),
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let result = registry
        .execute(
            "bash",
            serde_json::json!({"command":"printf command-result; exit 9"}),
            ctx,
        )
        .await;
    crate::session_env::remove_session_env(&session);
    let output = result.unwrap().output;
    assert!(output.contains("command-result"));
    assert!(output.contains("--- Command finished with exit code: 9 ---"));
    assert_eq!(
        std::fs::read_to_string(trace).unwrap().lines().count(),
        1,
        "shell initialization must run once"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn outer_owned_reload_persistable_self_signal_stops_before_late_side_effect() {
    check_self_signal(true).await;
}

#[cfg(unix)]
async fn check_self_signal(outer: bool) {
    let directory = tempfile::tempdir().unwrap();
    let registry = Registry::new(Arc::new(NoRequestProvider)).await;
    let ctx = ToolContext {
        session_id: format!(
            "self-signal-{}",
            directory.path().file_name().unwrap().to_string_lossy()
        ),
        message_id: "message".into(),
        tool_call_id: "self-signal".into(),
        working_dir: Some(directory.path().to_owned()),
        stdin_request_tx: None,
        graceful_shutdown_signal: Some(InterruptSignal::new()),
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let call = registry.execute("bash", serde_json::json!({
        "command": "printf '%s' \"$$\" > command-pid; kill -TERM $$; sleep .2; printf late > late-marker",
        "timeout": 5_000,
    }), ctx);
    let result = if outer {
        crate::tool::handoff::scope(call).await
    } else {
        call.await
    }
    .unwrap();
    assert_ne!(
        result.metadata.as_ref().and_then(|m| m.get("background")),
        Some(&serde_json::json!(true))
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !directory.path().join("late-marker").exists(),
        "finished reload-persistable command continued changing files, outer={outer}"
    );
    let pid: u32 = std::fs::read_to_string(directory.path().join("command-pid"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        !crate::platform::is_process_running(pid),
        "the supplied shell must have exited"
    );
}
