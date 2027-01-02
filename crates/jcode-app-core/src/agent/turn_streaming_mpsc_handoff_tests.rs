use super::*;

#[cfg(unix)]
#[path = "handoff_deadline_cleanup_tests.rs"]
mod deadline_cleanup;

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
        // Adoption can wait on the shared manager's lock, held by a parallel
        // test. A paused clock would jump to a probe timer meanwhile.
        let release = Arc::new(tokio::sync::Notify::new());
        if backgrounded {
            let probe = GatedProbe(Arc::clone(&release));
            registry.register("bg".into(), Arc::new(probe)).await;
        } else {
            registry.register("bg".into(), Arc::new(WaitProbe)).await;
        }
        let ctx = ToolContext {
            session_id: format!("configured-handoff-{action}-{}", budget.as_millis()),
            message_id: "message".into(),
            tool_call_id: "configured-probe".into(),
            working_dir: None,
            stdin_request_tx: None,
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
            release.notify_one();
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

/// A [`WaitProbe`] that finishes when released instead of on a timer.
struct GatedProbe(Arc<tokio::sync::Notify>);

#[async_trait::async_trait]
impl crate::tool::Tool for GatedProbe {
    fn name(&self) -> &str {
        "bg"
    }
    fn description(&self) -> &str {
        "Gated wait probe"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(
        &self,
        _: serde_json::Value,
        _: ToolContext,
    ) -> Result<crate::tool::ToolOutput> {
        self.0.notified().await;
        Ok(crate::tool::ToolOutput::new("wait finished"))
    }
}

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

#[cfg(unix)]
#[tokio::test]
async fn handoff_preserves_shell_delivery_and_ignores_other_tools_flags() {
    for (name, input, expected) in [
        (
            "bash",
            serde_json::json!({"command": "sleep 30"}),
            (true, true),
        ),
        (
            "functions.shell",
            serde_json::json!({"command": "sleep 30", "wake": false}),
            (true, false),
        ),
        (
            "Bash",
            serde_json::json!({"command": "sleep 30", "notify": false, "wake": null}),
            (false, false),
        ),
        (
            "remote_exec",
            serde_json::json!({"notify": false}),
            (false, false),
        ),
        (
            "communicate",
            serde_json::json!({"notify": false, "wake": false}),
            (true, true),
        ),
    ] {
        let registry = Registry::empty();
        let resolved = Registry::resolve_tool_name(name);
        // Bash promotes its own process, so only the real tool can answer.
        let tool: Arc<dyn crate::tool::Tool> = if resolved == "bash" {
            Arc::new(crate::tool::bash::BashTool::new())
        } else {
            Arc::new(WaitProbe)
        };
        registry.register(resolved.into(), tool).await;
        let ctx = ToolContext {
            session_id: format!("handoff-delivery-{name}"),
            message_id: "message".into(),
            tool_call_id: "delivery-probe".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::Direct,
        };
        let result = execute_with_background_budget(
            registry,
            name.into(),
            input,
            ctx,
            Default::default(),
            Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert!(
            result
                .output
                .contains(crate::tool::background_delivery_notice(expected.1))
        );
        let task_id = result
            .output
            .split("task_id: ")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap();
        let status = crate::background::global().status(task_id).await.unwrap();
        assert_eq!((status.notify, status.wake), expected, "{name}");
        crate::background::global().cancel(task_id).await.unwrap();
    }
}

#[cfg(unix)]
mod bash_completion {
    use super::*;

    #[tokio::test]
    async fn cancelling_outer_owned_detached_bash_stops_the_actual_command() {
        check_cancelled_shell(true).await;
    }

    #[tokio::test]
    async fn cancelling_outer_owned_piped_bash_stops_the_actual_command() {
        check_cancelled_shell(false).await;
    }

    async fn check_cancelled_shell(detached: bool) {
        let directory = tempfile::tempdir().unwrap();
        let started = directory.path().join("started");
        let release = directory.path().join("release");
        let changed = directory.path().join("changed-after-cancel");
        let session = format!(
            "cancel-detached-{}",
            directory.path().file_name().unwrap().to_string_lossy()
        );
        let registry = Registry::new(Arc::new(NoRequestProvider)).await;
        let ctx = ToolContext {
            session_id: session.clone(),
            message_id: "message".into(),
            tool_call_id: "cancel-detached".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: detached.then(InterruptSignal::new),
            execution_mode: if detached {
                ToolExecutionMode::AgentTurn
            } else {
                ToolExecutionMode::Direct
            },
        };
        let output = execute_with_background_budget(registry, "bash".into(), serde_json::json!({
            "command": format!("printf '%s' \"$$\" > '{}'; while [ ! -f '{}' ]; do sleep 0.02; done; printf late > '{}'",
                started.display(), release.display(), changed.display()),
            "timeout": 80,
        }), ctx, Default::default(), Duration::from_millis(20)).await.unwrap();
        let id = output
            .output
            .split("task_id: ")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("detached shell reaches its real command");
        let pid: u32 = std::fs::read_to_string(&started).unwrap().parse().unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            crate::background::global()
                .list()
                .await
                .iter()
                .filter(|task| task.session_id == session)
                .count(),
            1
        );
        assert!(crate::background::global().cancel(id).await.unwrap());
        let stopped = tokio::time::timeout(Duration::from_secs(2), async {
            while crate::platform::is_process_running(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok();
        // Always stop the owned fixture when exercising the original broken code.
        if !stopped {
            let _ = jcode_sys::kill(pid as i32, libc::SIGKILL);
            let _ = crate::platform::try_reap_child_process(pid);
        }
        std::fs::write(&release, "ready").unwrap();
        assert!(
            stopped,
            "bg cancel returned while its shell was still running"
        );
        assert!(
            !changed.exists(),
            "a cancelled command must not keep changing files"
        );
        assert_eq!(
            crate::background::global().status(id).await.unwrap().status,
            crate::bus::BackgroundTaskStatus::Failed
        );
    }

    #[tokio::test]
    async fn outer_owned_detached_bash_survives_its_persisted_reload_handoff() {
        let directory = tempfile::tempdir().unwrap();
        let started = directory.path().join("started");
        let release = directory.path().join("release");
        let signal = InterruptSignal::new();
        let ctx = ToolContext {
            session_id: format!(
                "reload-detached-{}",
                directory.path().file_name().unwrap().to_string_lossy()
            ),
            message_id: "message".into(),
            tool_call_id: "reload-detached".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: Some(signal.clone()),
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        let registry = Registry::new(Arc::new(NoRequestProvider)).await;
        let call = crate::tool::handoff::scope(registry.execute("bash", serde_json::json!({
            "command": format!("printf started > '{}'; while [ ! -f '{}' ]; do sleep 0.02; done; printf survived-reload", started.display(), release.display()),
            "timeout": 80,
        }), ctx));
        tokio::pin!(call);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                tokio::select! {
                    result = &mut call => panic!("shell exited before reload: {result:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => if started.exists() { break; },
                }
            }
        }).await.unwrap();
        signal.fire();
        let result = tokio::time::timeout(Duration::from_secs(3), call)
            .await
            .unwrap()
            .unwrap();
        let metadata = result.metadata.unwrap();
        assert_eq!(metadata["reload_persisted"], true);
        let id = metadata["task_id"].as_str().unwrap();
        std::fs::write(&release, "ready").unwrap();
        let done = crate::background::global()
            .wait(id, Duration::from_secs(5), false)
            .await
            .unwrap();
        assert_eq!(
            done.task.status,
            crate::bus::BackgroundTaskStatus::Completed
        );
        assert!(
            crate::background::global()
                .output(id)
                .await
                .unwrap()
                .contains("survived-reload")
        );
    }

    #[tokio::test]
    async fn bash_outer_handoff_publishes_one_final_completion() {
        check_bash_outer_completion(false).await;
    }

    #[tokio::test]
    async fn reload_persistable_bash_outer_handoff_publishes_one_final_completion() {
        check_bash_outer_completion(true).await;
    }

    async fn check_bash_outer_completion(reload_persistable: bool) {
        for silent in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let release = directory.path().join("release");
            let session = format!(
                "bash-outer-{}-{silent}",
                directory.path().file_name().unwrap().to_string_lossy()
            );
            let expected = "one final shell result";
            let registry = Registry::new(Arc::new(NoRequestProvider)).await;
            let ctx = ToolContext {
                session_id: session.clone(),
                message_id: "message".into(),
                tool_call_id: "single-shell-completion".into(),
                working_dir: None,
                stdin_request_tx: None,
                graceful_shutdown_signal: reload_persistable.then(InterruptSignal::new),
                execution_mode: if reload_persistable {
                    ToolExecutionMode::AgentTurn
                } else {
                    ToolExecutionMode::Direct
                },
            };
            let mut input = serde_json::json!({
                "command": format!(
                    "while [ ! -f '{}' ]; do sleep 0.02; done; printf '{expected}'",
                    release.display()
                ),
                "timeout": 80,
            });
            if silent {
                input["notify"] = false.into();
                input["wake"] = false.into();
            }
            let mut bus = crate::bus::Bus::global().subscribe();
            let handoff = execute_with_background_budget(
                registry,
                "bash".into(),
                input,
                ctx,
                Default::default(),
                Duration::from_millis(20),
            )
            .await
            .unwrap();
            let task_id = handoff
                .output
                .split("task_id: ")
                .nth(1)
                .unwrap()
                .split(')')
                .next()
                .unwrap();
            // Hold the subprocess past its own timeout after the outer handoff.
            // It cannot finish early because only this test releases it.
            tokio::time::sleep(Duration::from_millis(200)).await;
            tokio::fs::write(&release, "ready").await.unwrap();
            let completed = crate::background::global()
                .wait(task_id, Duration::from_secs(10), false)
                .await
                .unwrap();
            let mut completions = Vec::new();
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let crate::bus::BusEvent::BackgroundTaskCompleted(event) =
                        bus.recv().await.unwrap()
                        && event.session_id == session
                    {
                        let final_result = event.output_preview.contains(expected);
                        completions.push(event);
                        if final_result {
                            break;
                        }
                    }
                }
            })
            .await
            .expect("the shell must publish its actual final result");
            while let Ok(event) = bus.try_recv() {
                if let crate::bus::BusEvent::BackgroundTaskCompleted(event) = event
                    && event.session_id == session
                {
                    completions.push(event);
                }
            }
            assert_eq!(
                completions.len(),
                1,
                "duplicate shell completions: {completions:?}"
            );
            let event = &completions[0];
            assert_eq!(event.task_id, task_id);
            assert_eq!((event.notify, event.wake), (!silent, !silent));
            assert_eq!(
                completed.task.status,
                crate::bus::BackgroundTaskStatus::Completed
            );
            let output = crate::background::global().output(task_id).await.unwrap();
            assert!(
                output.contains(expected),
                "the outer task lost the shell result: {output}"
            );
            assert!(
                !output.contains("continuing in background"),
                "outer completion contains a nested handoff: {output}"
            );
            let tasks = crate::background::global().list().await;
            assert_eq!(
                tasks
                    .iter()
                    .filter(|task| task.session_id == session)
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn outer_owned_bash_reports_progress_before_completion() {
        check_outer_owned_progress(false).await;
    }

    #[tokio::test]
    async fn outer_owned_reload_persistable_bash_reports_progress_before_completion() {
        check_outer_owned_progress(true).await;
    }

    async fn check_outer_owned_progress(reload_persistable: bool) {
        let directory = tempfile::tempdir().unwrap();
        let checkpoint = directory.path().join("checkpoint");
        let finish = directory.path().join("finish");
        let session = format!(
            "bash-progress-{}",
            directory.path().file_name().unwrap().to_string_lossy()
        );
        let registry = Registry::new(Arc::new(NoRequestProvider)).await;
        let ctx = ToolContext {
            session_id: session.clone(),
            message_id: "message".into(),
            tool_call_id: "progress".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: reload_persistable.then(InterruptSignal::new),
            execution_mode: if reload_persistable {
                ToolExecutionMode::AgentTurn
            } else {
                ToolExecutionMode::Direct
            },
        };
        let input = serde_json::json!({
            "command":format!(
                "printf '%s\n' 'JCODE_PROGRESS {{\"percent\":25,\"message\":\"outer-progress\"}}'; while [ ! -f '{}' ]; do sleep 0.02; done; printf '%s\n' 'JCODE_CHECKPOINT {{\"message\":\"outer-checkpoint\"}}'; while [ ! -f '{}' ]; do sleep 0.02; done; printf final-result",
                checkpoint.display(), finish.display()
            ),
            "timeout":80,
        });
        let mut bus = crate::bus::Bus::global().subscribe();
        let handoff = execute_with_background_budget(
            registry,
            "bash".into(),
            input,
            ctx,
            Default::default(),
            Duration::from_millis(20),
        )
        .await
        .unwrap();
        let task_id = handoff
            .output
            .split("task_id: ")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap();
        let observation =
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    let event = bus.recv().await.map_err(|error| error.to_string())?;
                    match event {
                        crate::bus::BusEvent::BackgroundTaskProgress(event)
                            if event.session_id == session =>
                        {
                            if event.task_id != task_id {
                                return Err("progress attached to a different task".to_string());
                            }
                            match event.progress.message.as_deref() {
                                Some("outer-progress") => {
                                    if event.progress.percent != Some(25.0) {
                                        return Err("wrong progress percentage".into());
                                    }
                                    tokio::fs::write(&checkpoint, "ready")
                                        .await
                                        .map_err(|error| error.to_string())?;
                                }
                                Some("outer-checkpoint") => break,
                                _ => {}
                            }
                        }
                        crate::bus::BusEvent::BackgroundTaskCompleted(event)
                            if event.session_id == session =>
                        {
                            return Err("task completed before live progress arrived".to_string());
                        }
                        _ => {}
                    }
                }
                let status = crate::background::global()
                    .status(task_id)
                    .await
                    .ok_or("missing task status")?;
                if status.status != crate::bus::BackgroundTaskStatus::Running {
                    return Err("progress arrived after completion".into());
                }
                if !status.event_history.iter().any(|event| {
                    event.kind == crate::background::BackgroundTaskEventKind::Checkpoint
                }) {
                    return Err("checkpoint was not persisted to the outer task".into());
                }
                Ok::<(), String>(())
            })
            .await;
        // Release the real process even when the original code times out above.
        tokio::fs::write(&checkpoint, "ready").await.unwrap();
        tokio::fs::write(&finish, "ready").await.unwrap();
        let completed = crate::background::global()
            .wait(task_id, Duration::from_secs(10), false)
            .await
            .unwrap();
        assert_eq!(
            completed.task.status,
            crate::bus::BackgroundTaskStatus::Completed
        );
        assert!(
            crate::background::global()
                .output(task_id)
                .await
                .unwrap()
                .contains("final-result")
        );
        let tasks = crate::background::global().list().await;
        assert_eq!(
            tasks
                .iter()
                .filter(|task| task.session_id == session)
                .count(),
            1
        );
        assert!(
            matches!(observation, Ok(Ok(()))),
            "outer task did not receive live progress and checkpoint: {observation:?}"
        );
    }

    #[tokio::test]
    async fn explicit_shell_timeout_hands_off_with_zero_outer_budget() {
        check_explicit_timeout(false).await;
    }

    #[tokio::test]
    async fn explicit_detached_timeout_hands_off_with_zero_outer_budget() {
        check_explicit_timeout(true).await;
    }

    async fn check_explicit_timeout(detached: bool) {
        let directory = tempfile::tempdir().unwrap();
        let release = directory.path().join("release");
        let session = format!(
            "explicit-timeout-bash-{}",
            directory.path().file_name().unwrap().to_string_lossy()
        );
        let registry = Registry::new(Arc::new(NoRequestProvider)).await;
        let ctx = ToolContext {
            session_id: session.clone(),
            message_id: "message".into(),
            tool_call_id: "explicit-timeout".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: detached.then(InterruptSignal::new),
            execution_mode: if detached {
                ToolExecutionMode::AgentTurn
            } else {
                ToolExecutionMode::Direct
            },
        };
        let input = serde_json::json!({
            "command": format!("while [ ! -f '{}' ]; do sleep 0.02; done; printf explicit-timeout-result", release.display()),
            "timeout": 20,
        });
        let call = execute_with_background_budget(
            registry,
            "bash".into(),
            input,
            ctx,
            Default::default(),
            Duration::ZERO,
        );
        tokio::pin!(call);
        let handoff = tokio::time::timeout(Duration::from_secs(2), &mut call).await;
        // Release the subprocess even when the old executor ignores its deadline.
        tokio::fs::write(&release, "ready").await.unwrap();
        if handoff.is_err() {
            let _ = (&mut call).await;
        }
        let output = handoff
            .expect("explicit shell deadline ignored when outer budget is zero")
            .unwrap()
            .output;
        let id = output
            .split("task_id: ")
            .nth(1)
            .expect("outer executor owns the timeout handoff")
            .split(')')
            .next()
            .unwrap();
        let done = crate::background::global()
            .wait(id, Duration::from_secs(10), false)
            .await
            .unwrap();
        assert_eq!(
            done.task.status,
            crate::bus::BackgroundTaskStatus::Completed
        );
        assert!(
            crate::background::global()
                .output(id)
                .await
                .unwrap()
                .contains("explicit-timeout-result")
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

    pub(super) struct NoRequestProvider;

    #[async_trait::async_trait]
    impl Provider for NoRequestProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            anyhow::bail!("shell handoff must not send a provider request")
        }

        fn name(&self) -> &str {
            "shell-test"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self)
        }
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

// Not a paused clock: adoption waits on the shared manager's locks, held by
// parallel tests, and a paused clock would jump to the timeouts meanwhile.
#[tokio::test]
async fn asap_hands_off_live_work_and_leaves_input_for_injection() {
    let session = "asap-handoff-live";
    let queue = SoftInterruptQueue::default();
    let registry = Registry::empty();
    let release = Arc::new(tokio::sync::Notify::new());
    let probe = GatedProbe(Arc::clone(&release));
    registry.register("bg".into(), Arc::new(probe)).await;
    let ctx = ToolContext {
        session_id: session.into(),
        message_id: "message".into(),
        tool_call_id: "live-probe".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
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
    let result = tokio::time::timeout(Duration::from_secs(10), work)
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
    release.notify_one();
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
