use super::bash_completion::NoRequestProvider;
use super::*;

#[cfg(unix)]
#[tokio::test]
async fn remote_explicit_timeout_hands_off_one_outer_task_with_zero_auto_budget() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let directory = tempfile::tempdir().unwrap();
    let session = format!(
        "remote-deadline-{}",
        directory.path().file_name().unwrap().to_string_lossy()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let worker_session = session.clone();
    let worker_dir = directory.path().to_owned();
    let worker = tokio::spawn(async move {
        crate::tool::remote_exec::connect_worker_to_gateway(
            &address,
            &worker_session,
            "private-test-grant",
            Some(&worker_dir),
        )
        .await
    });
    let worker = tokio_util::task::AbortOnDropHandle::new(worker);
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = tokio::io::BufReader::new(stream);
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
    }
    reader
        .get_mut()
        .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
        .await
        .unwrap();
    let (read, write) = tokio::io::split(reader);
    crate::tool::remote_exec::attach_session_worker_stream(
        &session,
        read,
        write,
        Some(directory.path().to_owned()),
    )
    .await;
    let registry = Registry::new(Arc::new(NoRequestProvider)).await;
    let ctx = ToolContext {
        session_id: session.clone(),
        message_id: "message".into(),
        tool_call_id: "remote-deadline".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let call = execute_with_background_budget(
        registry,
        "bash".into(),
        serde_json::json!({
            "command": "printf '%s' \"$$\" > child-pid; while ! test -f release; do sleep .02; done; printf remote-timeout-result",
            "timeout": 20, "notify": false, "wake": false,
        }),
        ctx,
        Duration::ZERO,
    );
    tokio::pin!(call);
    let handoff = tokio::time::timeout(Duration::from_secs(2), &mut call).await;
    let before_release = crate::background::global()
        .list()
        .await
        .into_iter()
        .filter(|task| task.session_id == session)
        .collect::<Vec<_>>();
    let pid = tokio::fs::read_to_string(directory.path().join("child-pid"))
        .await
        .unwrap();
    let alive_before_release = crate::platform::is_process_running(pid.trim().parse().unwrap());
    // Release even the published implementation that ignores this deadline.
    tokio::fs::write(directory.path().join("release"), "ready")
        .await
        .unwrap();
    if handoff.is_err() {
        let _ = (&mut call).await;
    }
    let output = handoff.map(|result| result.unwrap().output);
    let id = output
        .as_ref()
        .ok()
        .and_then(|text| text.split("task_id: ").nth(1))
        .and_then(|text| text.split(')').next())
        .map(str::to_owned);
    if let Some(id) = &id {
        let done = crate::background::global()
            .wait(id, Duration::from_secs(5), false)
            .await
            .unwrap();
        assert_eq!(
            done.task.status,
            crate::bus::BackgroundTaskStatus::Completed
        );
        let text = crate::background::global().output(id).await.unwrap();
        assert!(text.contains("remote-timeout-result"));
        assert!(
            !text.contains("continuing in background"),
            "worker must not create an inner task"
        );
    }
    worker.abort();
    crate::tool::remote_exec::unregister_session_worker(&session).await;
    assert!(
        output.is_ok(),
        "remote explicit deadline ignored with zero automatic budget"
    );
    assert!(
        alive_before_release,
        "timeout must keep the actual command running"
    );
    assert_eq!(
        before_release.len(),
        1,
        "exactly one outer task owns the command"
    );
    assert_eq!(Some(&before_release[0].task_id), id.as_ref());
    assert_eq!(
        before_release[0].status,
        crate::bus::BackgroundTaskStatus::Running
    );
    assert_eq!(
        crate::background::global()
            .list()
            .await
            .iter()
            .filter(|task| task.session_id == session)
            .count(),
        1
    );
}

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
