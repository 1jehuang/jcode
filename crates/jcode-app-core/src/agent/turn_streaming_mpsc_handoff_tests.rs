use super::*;

#[tokio::test(start_paused = true)]
async fn configured_streaming_budget_and_disabled_handoff() {
    for budget in [Duration::from_millis(25), Duration::from_secs(12)] {
        let bg = InterruptSignal::new();
        let shutdown = InterruptSignal::new();
        let start = tokio::time::Instant::now();
        assert!(wait_for_tool_handoff(&bg, &shutdown, true, budget).await);
        assert_eq!(start.elapsed(), budget);
    }
    for shutdown_requested in [false, true] {
        let bg = InterruptSignal::new();
        let shutdown = InterruptSignal::new();
        tokio::select! {
            biased;
            _ = wait_for_tool_handoff(&bg, &shutdown, true, Duration::ZERO) => {
                panic!("zero budget should disable automatic handoff");
            }
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
        if shutdown_requested {
            shutdown.fire();
        } else {
            bg.fire();
        }
        assert!(!wait_for_tool_handoff(&bg, &shutdown, true, Duration::ZERO).await);
    }
}

#[tokio::test(start_paused = true)]
async fn sdk_dispatch_cannot_be_backgrounded_before_its_receipt() {
    use crate::protocol::{SessionToolConfig, SessionToolDefinition};
    use crate::tool::{remote_exec::UnknownToolOutcome, sdk};
    let session = "callback-receipt-budget";
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    sdk::configure(
        session,
        session,
        SessionToolConfig {
            custom: vec![SessionToolDefinition {
                name: "bg".into(),
                description: "sdk override".into(),
                parameters: serde_json::json!({}),
            }],
            ..Default::default()
        },
        tx,
    )
    .unwrap();
    assert!(requires_receipt(session, "functions.bg"));
    for tool in ["functions.file_write", "Bash", "batch", "codemode"] {
        assert!(requires_receipt("tenant::child", tool));
    }
    let ctx = ToolContext {
        session_id: session.into(),
        message_id: "message".into(),
        tool_call_id: "sdk-budget".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        decision_request_tx: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    for action in ["status", "wait"] {
        let queue = SoftInterruptQueue::default();
        let work = execute_with_background_budget(
            Registry::empty(),
            "functions.bg".into(),
            serde_json::json!({"action":action}),
            ctx.clone(),
            queue.clone(),
            Duration::from_millis(1),
        );
        tokio::pin!(work);
        let event = tokio::select! {
            result = &mut work => panic!("unexpected early handoff: {result:?}"),
            event = rx.recv() => event.unwrap(),
        };
        let ServerEvent::ToolCall { call_id, .. } = event else {
            panic!()
        };
        queue
            .lock()
            .unwrap()
            .push(interleave(SoftInterruptSource::User));
        crate::wait_registry::notify_user_input(session);
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(futures::poll!(&mut work).is_pending());
        if action == "status" {
            sdk::complete(session, session, &call_id, "settled".into(), None).unwrap();
            assert_eq!(work.await.unwrap().output, "settled");
        } else {
            drop(sdk::ConnectionGuard(session.into()));
            assert!(work.await.unwrap_err().is::<UnknownToolOutcome>());
        }
    }
    sdk::remove_session(session);
}

#[tokio::test(start_paused = true)]
async fn callback_paths_honor_custom_and_disabled_budgets() {
    // SDK and nonstreaming calls share execute_with_background_budget.
    for (budget, action, backgrounded) in [
        (Duration::from_millis(1250), "status", true),
        (Duration::from_secs(12), "status", false),
        (Duration::ZERO, "status", false),
        (Duration::from_millis(10), "wait", false),
    ] {
        let registry = Registry::empty();
        registry.register("bg".into(), Arc::new(WaitProbe)).await;
        let ctx = ToolContext {
            session_id: format!("configured-handoff-{action}-{}", budget.as_millis()),
            message_id: "message".into(),
            tool_call_id: "configured-probe".into(),
            working_dir: None,
            stdin_request_tx: None,
            decision_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::Direct,
        };
        let start = tokio::time::Instant::now();
        let result = execute_with_background_budget(
            registry,
            "bg".into(),
            serde_json::json!({"action": action, "intent": "Run  parser\ntests"}),
            ctx,
            Default::default(),
            budget,
        )
        .await
        .unwrap();
        if backgrounded {
            assert_eq!(start.elapsed(), budget);
            assert!(result.output.contains("automatically after 1.25 seconds"));
            assert!(result.output.contains("task_id:"));
            let task_id = result
                .output
                .split("task_id: ")
                .nth(1)
                .unwrap()
                .split(')')
                .next()
                .unwrap();
            let finished = crate::background::global()
                .wait(task_id, Duration::from_secs(30), false)
                .await
                .unwrap();
            assert_eq!(
                finished.task.status,
                crate::bus::BackgroundTaskStatus::Completed
            );
            // The intent names the task, so waits do not read "Waiting for bg".
            assert_eq!(
                finished.task.display_name.as_deref(),
                Some("Run parser tests")
            );
            assert_eq!(
                crate::background::global().output(task_id).await.unwrap(),
                "wait finished"
            );
        } else {
            assert_eq!(start.elapsed(), Duration::from_secs(8));
            assert_eq!(result.output, "wait finished");
        }
    }
}

struct WaitProbe;

#[tokio::test(start_paused = true)]
async fn ask_user_waits_past_budget_and_returns_its_answer() {
    let registry = Registry::empty();
    registry
        .register("ask_user".into(), Arc::new(WaitProbe))
        .await;
    let ctx = ToolContext {
        session_id: "foreground-ask-user-probe".into(),
        message_id: "message".into(),
        tool_call_id: "ask-user-probe".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::Direct,
    };
    let start = tokio::time::Instant::now();
    let result = execute_with_background_budget(
        registry,
        "ask_user".into(),
        serde_json::json!({"question": "Continue?"}),
        ctx,
        Arc::new(std::sync::Mutex::new(vec![interleave(
            SoftInterruptSource::User,
        )])),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(8));
    assert_eq!(result.output, "wait finished");
}

#[tokio::test(start_paused = true)]
async fn streaming_ask_user_wait_is_not_automatically_backgrounded() {
    for input in [
        serde_json::json!({}),
        serde_json::json!({"action": "choose"}),
    ] {
        assert!(!auto_background_allowed("ask_user", &input));
        let bg = InterruptSignal::new();
        let shutdown = InterruptSignal::new();
        tokio::select! {
            biased;
            _ = wait_for_tool_handoff(&bg, &shutdown, auto_background_allowed("ask_user", &input), Duration::from_secs(3)) => {
                panic!("human decision was automatically backgrounded");
            }
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
        shutdown.fire();
        assert!(!wait_for_tool_handoff(&bg, &shutdown, false, Duration::from_secs(3)).await);
    }
}

#[async_trait::async_trait]
impl crate::tool::Tool for WaitProbe {
    fn name(&self) -> &str {
        "bg"
    }
    fn description(&self) -> &str {
        "Wait probe"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(
        &self,
        _: serde_json::Value,
        _: ToolContext,
    ) -> Result<crate::tool::ToolOutput> {
        tokio::time::sleep(Duration::from_secs(8)).await;
        Ok(crate::tool::ToolOutput::new("wait finished"))
    }
}

#[tokio::test(start_paused = true)]
async fn nonstreaming_background_wait_returns_original_result_after_budget() {
    let registry = Registry::empty();
    registry.register("bg".into(), Arc::new(WaitProbe)).await;
    let ctx = ToolContext {
        session_id: "foreground-wait-probe".into(),
        message_id: "message".into(),
        tool_call_id: "wait-probe".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::Direct,
    };
    let start = tokio::time::Instant::now();
    let result = execute_with_background(
        registry,
        "bg".into(),
        serde_json::json!({"action":"wait"}),
        ctx,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.output, "wait finished");
    assert_eq!(start.elapsed(), Duration::from_secs(8));
}

#[tokio::test(start_paused = true)]
async fn background_wait_is_not_automatically_backgrounded() {
    let input = serde_json::json!({"action": "wait", "task_id": "task"});
    assert!(!auto_background_allowed("bg", &input));
    assert!(auto_background_allowed(
        "bg",
        &serde_json::json!({"action": "status"})
    ));
    assert!(auto_background_allowed("bash", &input));
    let bg = InterruptSignal::new();
    let shutdown = InterruptSignal::new();
    tokio::select! {
        biased;
        _ = wait_for_tool_handoff(&bg, &shutdown, auto_background_allowed("bg", &input), Duration::from_secs(3)) => {
            panic!("bg wait was backgrounded while waiting for its dependency");
        }
        _ = tokio::time::sleep(Duration::from_secs(30)) => {}
    }
    // Reloads still interrupt a wait safely, without waiting for its deadline.
    shutdown.fire();
    assert!(!wait_for_tool_handoff(&bg, &shutdown, false, Duration::from_secs(3)).await);
}

#[tokio::test(start_paused = true)]
async fn slow_tool_handoff_occurs_after_three_seconds_without_cancelling_work() {
    let bg = InterruptSignal::new();
    let shutdown = InterruptSignal::new();
    let mut work = tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        42
    });
    let start = tokio::time::Instant::now();
    tokio::select! {
        biased;
        _ = &mut work => panic!("slow work completed before handoff"),
        automatic = wait_for_tool_handoff(&bg, &shutdown, true, Duration::from_secs(3)) => assert!(automatic),
    }
    assert_eq!(start.elapsed(), Duration::from_secs(3));
    assert!(!work.is_finished());
    assert_eq!(work.await.unwrap(), 42);
}

#[tokio::test(start_paused = true)]
async fn fast_tool_finishes_in_foreground() {
    let bg = InterruptSignal::new();
    let shutdown = InterruptSignal::new();
    tokio::select! {
        biased;
        _ = tokio::time::sleep(Duration::from_secs(1)) => {},
        _ = wait_for_tool_handoff(&bg, &shutdown, true, Duration::from_secs(3)) => panic!("fast tool backgrounded"),
    }
}

#[tokio::test(start_paused = true)]
async fn manual_background_and_shutdown_do_not_wait_for_budget() {
    for shutdown_requested in [false, true] {
        let bg = InterruptSignal::new();
        let shutdown = InterruptSignal::new();
        if shutdown_requested {
            shutdown.fire();
        } else {
            bg.fire();
        }
        let start = tokio::time::Instant::now();
        assert!(!wait_for_tool_handoff(&bg, &shutdown, true, Duration::from_secs(3)).await);
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}

fn interleave(source: SoftInterruptSource) -> SoftInterruptMessage {
    SoftInterruptMessage {
        content: "respond now".into(),
        images: vec![],
        urgent: false,
        source,
        client_id: Some("asap-1".into()),
    }
}

#[cfg(unix)]
async fn check_bash_handoff(explicit: bool, persist: bool) {
    let registry = Registry::empty();
    registry
        .register("bash".into(), Arc::new(crate::tool::bash::BashTool::new()))
        .await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ToolContext {
        session_id: format!("bash-handoff-{}", uuid::Uuid::new_v4()),
        message_id: "message".into(),
        tool_call_id: "command".into(),
        working_dir: Some(dir.path().to_owned()),
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: persist.then(InterruptSignal::new),
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let queue = SoftInterruptQueue::default();
    if explicit {
        queue
            .lock()
            .unwrap()
            .push(interleave(SoftInterruptSource::User));
    }
    // The command outlives both the agent budget and Bash's foreground timeout.
    // An explicit background timeout would be a hard limit, so omit it there.
    let input = serde_json::json!({
        "command": "echo once >> launches; sleep 0.35; echo original-output; (exit 7)",
        "intent": "Check a local command",
        "run_in_background": explicit,
        "timeout": (!explicit).then_some(100),
        "wake": true,
    });
    let result = execute_with_background_budget(
        registry,
        if explicit { "functions.Bash" } else { "bash" }.into(),
        input,
        ctx,
        queue.clone(),
        Duration::from_millis(5),
    )
    .await
    .unwrap();
    assert_eq!(has_user_prompt(&queue), explicit);
    let metadata = result.metadata.expect("Bash returned its own task");
    let id = metadata["task_id"].as_str().unwrap();
    let manager = crate::background::global();
    let saved = manager
        .wait(id, Duration::from_secs(10), false)
        .await
        .unwrap()
        .task;
    let output = manager.output(id).await.unwrap();
    let _ = std::fs::remove_file(manager.output_path_for(id));
    let _ = std::fs::remove_file(manager.status_path_for(id));
    assert!(result.output.contains(id));
    if !explicit {
        assert!(result.output.contains("automatically after 0.005 seconds"));
    }
    assert_eq!(saved.detached, persist);
    assert_eq!(saved.exit_code, Some(7), "{saved:?}: {output}");
    assert!(!saved.outcome_unknown() && saved.wake && saved.notify);
    assert!(output.contains("original-output"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("launches")).unwrap(),
        "once\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn queued_prompt_keeps_explicit_bash_handoff() {
    check_bash_handoff(true, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn agent_budget_keeps_bash_handoff_past_its_timeout() {
    for persist in [false, true] {
        check_bash_handoff(false, persist).await;
    }
}

#[tokio::test(start_paused = true)]
async fn reload_still_bounds_an_in_flight_bash_handoff() {
    let shutdown = InterruptSignal::new();
    let mut work = ToolHandle::new(tokio::spawn(std::future::pending()));
    let wait = join_bash_handoff(&mut work, &shutdown);
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());
    shutdown.fire();
    let start = tokio::time::Instant::now();
    assert!(wait.await.is_none());
    assert_eq!(start.elapsed(), Duration::from_millis(750));
}

#[tokio::test(start_paused = true)]
async fn asap_hands_off_live_work_and_leaves_input_for_injection() {
    let session = "asap-handoff-live";
    let queue = SoftInterruptQueue::default();
    let registry = Registry::empty();
    registry.register("bg".into(), Arc::new(WaitProbe)).await;
    let ctx = ToolContext {
        session_id: session.into(),
        message_id: "message".into(),
        tool_call_id: "live-probe".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        decision_request_tx: None,
        execution_mode: ToolExecutionMode::Direct,
    };
    let work = execute_with_background_budget(
        registry,
        "bg".into(),
        serde_json::json!({"action":"status"}),
        ctx,
        queue.clone(),
        Duration::ZERO,
    );
    tokio::pin!(work);
    assert!(futures::poll!(&mut work).is_pending());
    tokio::time::sleep(Duration::from_millis(10)).await;
    queue
        .lock()
        .unwrap()
        .push(interleave(SoftInterruptSource::BackgroundTask));
    crate::wait_registry::notify_user_input(session);
    assert!(futures::poll!(&mut work).is_pending());
    queue
        .lock()
        .unwrap()
        .push(interleave(SoftInterruptSource::User));
    crate::wait_registry::notify_user_input(session);
    let result = tokio::time::timeout(Duration::from_millis(50), work)
        .await
        .unwrap()
        .unwrap();
    assert!(result.output.contains(PROMPT_REASON));
    assert_eq!(queue.lock().unwrap().len(), 2);
    let id = result
        .output
        .split_once("task_id: ")
        .unwrap()
        .1
        .split_once(')')
        .unwrap()
        .0;
    let bg = crate::background::global();
    bg.wait(id, Duration::from_secs(10), false).await.unwrap();
    assert_eq!(bg.output(id).await.unwrap(), "wait finished");
}

#[tokio::test(start_paused = true)]
async fn asap_already_queued_releases_wait_without_nesting_a_task() {
    let registry = Registry::empty();
    registry.register("bg".into(), Arc::new(WaitProbe)).await;
    let queue = SoftInterruptQueue::default();
    queue
        .lock()
        .unwrap()
        .push(interleave(SoftInterruptSource::User));
    let ctx = ToolContext {
        session_id: "asap-wait".into(),
        message_id: "message".into(),
        tool_call_id: "wait-probe".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        decision_request_tx: None,
        execution_mode: ToolExecutionMode::Direct,
    };
    let result = execute_with_background(
        registry,
        "bg".into(),
        serde_json::json!({"action":"wait"}),
        ctx,
        queue,
    )
    .await
    .unwrap();
    assert!(result.output.contains("Wait ended"));
    assert!(!result.output.contains("task_id:"));
}
