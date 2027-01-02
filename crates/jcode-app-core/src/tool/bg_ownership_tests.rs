use super::*;

fn ctx(session: &str) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: "test".into(),
        tool_call_id: "bg".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    }
}

#[tokio::test]
async fn latest_wait_does_not_select_an_older_lost_receipt_after_id_wrap() -> Result<()> {
    use crate::tool::{ToolExecutionMode, remote_exec::UnknownToolOutcome};
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let session = "latest::receipt";
    let mut agent = ctx(session);
    agent.execution_mode = ToolExecutionMode::AgentTurn;
    let old = "999999abcd";
    let new = "000000abcd";
    for (id, started_at, status, error) in [
        (
            old,
            "2026-12-24T00:09:59.999+00:00",
            BackgroundTaskStatus::Failed,
            Some(UnknownToolOutcome::new("lost").to_string()),
        ),
        (
            new,
            "2026-12-24T00:10:00.000+00:00",
            BackgroundTaskStatus::Completed,
            None,
        ),
    ] {
        std::fs::write(
            manager.status_path_for(id),
            serde_json::to_vec(&json!({
                "task_id":id, "session_id":session, "tool_name":"bash",
                "started_at":started_at, "status":status, "error":error,
            }))?,
        )?;
    }
    assert_eq!(manager.list().await[0].task_id, new);
    assert_eq!(manager.list_owned(session).await[0].task_id, new);
    let wait = |input| BgTool::execute_with_manager(&manager, input, agent.clone());
    let input = json!({"action":"wait", "latest":true, "intent":"wait", "max_wait_seconds":0});
    let result = wait(input.clone()).await?;
    assert_eq!(result.metadata.unwrap()["task_id"], new);
    // A selected unknown must still stop the turn, never silently skip to a success.
    for (field, value) in [("task_id", old), ("status_filter", "failed")] {
        let mut specific = input.clone();
        specific[field] = json!(value);
        let error = wait(specific).await.unwrap_err();
        assert!(error.is::<UnknownToolOutcome>() && error.to_string().contains(old));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn compound_bg_waits_use_remaining_time_even_for_inferred_actions() -> Result<()> {
    use crate::tool::{Registry, codemode::CodemodeTool};
    use std::sync::Arc;
    // Route the actual bg implementation to an isolated task directory.
    struct IsolatedBg(background::BackgroundTaskManager);
    #[async_trait]
    impl Tool for IsolatedBg {
        fn name(&self) -> &str {
            "bg"
        }
        fn description(&self) -> &str {
            "Wait on isolated background tasks"
        }
        fn parameters_schema(&self) -> Value {
            BgTool::new().parameters_schema()
        }
        async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
            BgTool::execute_with_manager(&self.0, input, ctx).await
        }
    }
    let dir = tempfile::tempdir()?;
    let tool = Arc::new(IsolatedBg(
        background::BackgroundTaskManager::with_output_dir(dir.path().into()),
    ));
    let manager = &tool.0;
    let session = "codemode-bg-budget";
    let a = manager
        .spawn("a", session, |_| std::future::pending())
        .await;
    let b = manager
        .spawn("b", session, |_| std::future::pending())
        .await;
    let registry = Registry::empty();
    registry.register("bg".into(), tool.clone()).await;
    registry
        .register(
            "codemode".into(),
            Arc::new(CodemodeTool::new(registry.downgrade())),
        )
        .await;
    let code = format!(
        r#"
        const wait = {{intent:'wait for pending tasks', task_id:'{}'}};
        return [await tools.bg(wait),
                await tools.bg({{...wait, action:'wait', max_wait_seconds:3600, task_ids:['{}','{}']}}),
                await tools.bg(wait)];
    "#,
        a.task_id, a.task_id, b.task_id
    );
    let start = tokio::time::Instant::now();
    let report = registry
        .execute("codemode", json!({"code":code}), ctx(session))
        .await?;
    assert!(report.output.contains("max wait of 60s"), "{report:?}");
    assert!(
        report.output.contains("Multi-task wait returned: timeout"),
        "{report:?}"
    );
    assert!(
        (280..290).contains(&start.elapsed().as_secs()),
        "{report:?}"
    );
    assert!(report.output.contains("max wait of 0s"), "{report:?}");
    let direct = BgTool::execute_with_manager(
        manager,
        json!({"action":"wait", "intent":"wait for task", "task_id":a.task_id, "max_wait_seconds":3601}),
        ctx(session),
    ).await?;
    assert_eq!(direct.metadata.unwrap()["max_wait_seconds"], 3600);
    assert!(manager.cancel(&a.task_id).await?);
    assert!(manager.cancel(&b.task_id).await?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn compound_all_wait_propagates_unknown_without_waiting_for_pending_sibling() -> Result<()> {
    use crate::tool::{ToolExecutionMode, remote_exec::UnknownToolOutcome};
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg-all::receipt";
    let mut agent = ctx(sid);
    agent.execution_mode = ToolExecutionMode::AgentTurn;
    let pending = manager.spawn("test", sid, |_| std::future::pending()).await;
    let (lose, lost) = tokio::sync::oneshot::channel();
    let failed = tokio::spawn(async move {
        lost.await.unwrap();
        Err(UnknownToolOutcome::new("missing reply").into())
    });
    let unknown = manager.adopt("bash", sid, failed).await;
    let input = json!({"action":"wait", "intent":"wait for both", "wait_mode":"all",
        "task_ids":[pending.task_id, unknown.task_id], "return_on_progress":false});
    let wait = || BgTool::execute_with_manager(&manager, input.clone(), agent.clone());
    let mut changes = crate::wait_registry::subscribe_changes();
    let mut first = std::pin::pin!(wait());
    while crate::wait_registry::current(sid).is_none() {
        tokio::select! {
            _ = &mut first => panic!("both tasks should still be running"),
            changed = changes.changed() => changed?,
        }
    }
    let start = tokio::time::Instant::now();
    lose.send(()).unwrap();
    // Both an event during a wait and an already-persisted unknown must stop it.
    for result in [first.await, wait().await] {
        let error = result.unwrap_err();
        assert!(error.is::<UnknownToolOutcome>(), "{error:#}");
        assert!(error.to_string().contains(&unknown.task_id));
    }
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert!(crate::wait_registry::current(sid).is_none());
    let direct = BgTool::execute_with_manager(&manager, input.clone(), ctx(sid)).await?;
    assert_eq!(direct.metadata.unwrap()["wait_reason"], "timeout");
    assert!(manager.is_live_task(&pending.task_id));
    assert!(manager.cancel(&pending.task_id).await?);
    Ok(())
}

#[tokio::test]
async fn hosted_bash_output_without_an_exit_is_not_confirmed_success() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg-exit::legacy";
    let mut agent = ctx(sid);
    agent.execution_mode = crate::tool::ToolExecutionMode::AgentTurn;
    let mut ids = Vec::new();
    for text in ["Exit code: 0", "Exit code: 7"] {
        // A legacy response has a body, but no structured process result.
        let work = tokio::spawn(async move { Ok(ToolOutput::new(text)) });
        let id = manager.adopt("bash", sid, work).await.task_id;
        let task = manager
            .wait(&id, Duration::from_secs(3), false)
            .await
            .unwrap()
            .task;
        let meta = task_metadata(&manager, &task);
        assert!(meta["is_success"].is_null());
        assert_eq!(meta["outcome_unknown"], false);
        assert_eq!(meta["status"], "completed");
        assert_eq!(manager.output(&id).await.as_deref(), Some(text));
        ids.push(id);
    }
    for action in ["wait", "output", "tail", "status", "list"] {
        let input = json!({"action":action,"intent":"inspect","task_id":ids[0]});
        let result = BgTool::execute_with_manager(&manager, input, agent.clone()).await?;
        assert!(
            result.output.contains("exit code not reported"),
            "{action}: {result:?}"
        );
    }
    let input = json!({"action":"wait", "intent":"check both", "task_ids":ids, "wait_mode":"first_failure"});
    let result = BgTool::execute_with_manager(&manager, input, agent).await?;
    assert!(result.output.contains("all_finished"));
    assert_eq!(result.output.matches("exit code not reported").count(), 2);
    Ok(())
}

#[tokio::test]
async fn lost_background_receipt_allows_inspection_but_not_wake_or_wait_continuation() -> Result<()>
{
    use crate::bus::{Bus, BusEvent};
    use crate::tool::{ToolExecutionMode, remote_exec::UnknownToolOutcome};
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let session = "bg-delivery::receipt";
    let mut events = Bus::global().subscribe();
    let failed = tokio::spawn(async {
        Err(anyhow::Error::new(UnknownToolOutcome::new("missing reply")).context("outer context"))
    });
    let task = manager
        .adopt_with_options("bash", None, session, true, true, failed)
        .await;
    let completion = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(BusEvent::BackgroundTaskCompleted(event)) = events.recv().await
                && event.task_id == task.task_id
            {
                break event;
            }
        }
    })
    .await?;
    assert!(completion.notify && !completion.wake);
    assert!(
        completion
            .output_preview
            .starts_with(UnknownToolOutcome::MARKER)
    );
    let saved = manager
        .update_delivery(&task.task_id, true, true)
        .await?
        .unwrap();
    assert!(saved.outcome_unknown() && !saved.wake);
    let good = manager
        .adopt(
            "bash",
            session,
            tokio::spawn(async {
                Ok(ToolOutput::new(UnknownToolOutcome::MARKER)
                    .with_metadata(json!({"exit_code":0})))
            }),
        )
        .await;
    let mut agent = ctx(session);
    agent.execution_mode = ToolExecutionMode::AgentTurn;
    let listing = BgTool::execute_with_manager(
        &manager,
        json!({"action":"list", "intent":"inspect"}),
        agent.clone(),
    )
    .await?;
    assert!(listing.output.contains("Do not rerun"));
    let meta = task_metadata(&manager, &saved);
    assert_eq!(meta["outcome_unknown"], true);
    assert!(meta["is_success"].is_null());
    for action in ["status", "output", "tail"] {
        let input = json!({"action":action, "intent":"inspect", "task_id":task.task_id});
        let inspected =
            BgTool::execute_with_manager(&manager, input.clone(), agent.clone()).await?;
        assert!(inspected.output.contains(&task.task_id));
        assert!(inspected.output.contains("Status: unknown"));
        assert!(inspected.output.contains("Do not rerun"));
        assert!(!inspected.output.contains("missing reply"));
        let metadata = inspected.metadata.unwrap();
        assert_eq!(metadata["task"]["outcome_unknown"], true);
        assert!(metadata["task"]["is_success"].is_null());
        let direct = BgTool::execute_with_manager(&manager, input, ctx(session)).await?;
        assert!(direct.output.contains(UnknownToolOutcome::MARKER));
    }
    let input = json!({"action":"wait", "intent":"await receipt", "task_id":task.task_id});
    let error = BgTool::execute_with_manager(&manager, input.clone(), agent.clone())
        .await
        .unwrap_err();
    assert!(error.is::<UnknownToolOutcome>());
    assert!(!error.to_string().contains("missing reply"));
    let direct = BgTool::execute_with_manager(&manager, input, ctx(session)).await?;
    assert!(direct.output.contains(UnknownToolOutcome::MARKER));
    let input =
        json!({"action":"wait", "intent":"inspect", "task_ids":[task.task_id,good.task_id]});
    assert!(
        BgTool::execute_with_manager(&manager, input, agent.clone())
            .await
            .unwrap_err()
            .is::<UnknownToolOutcome>()
    );
    let input = json!({"action":"wait", "intent":"inspect", "task_id":good.task_id});
    BgTool::execute_with_manager(&manager, input, agent.clone()).await?;
    let input =
        json!({"action":"status", "intent":"compare", "task_ids":[task.task_id,good.task_id]});
    let result = BgTool::execute_with_manager(&manager, input, agent.clone()).await?;
    assert!(result.output.contains("Status: unknown"));
    assert!(result.output.contains("Status: completed"));
    let tasks = &result.metadata.unwrap()["tasks"];
    assert_eq!(tasks[0]["outcome_unknown"], true);
    assert_eq!(tasks[1]["outcome_unknown"], false);
    assert_eq!(tasks[1]["is_success"], true);

    std::fs::write(&task.output_file, "first line\npartial log")?;
    for lines in [0, 1] {
        let input = json!({"action":"tail", "intent":"inspect", "task_id":task.task_id, "tail_lines":lines});
        let result = BgTool::execute_with_manager(&manager, input, agent.clone()).await?;
        assert!(result.output.contains("Do not rerun"));
        assert!(!result.output.contains("first line"));
        assert_eq!(result.output.contains("partial log"), lines == 1);
    }
    std::fs::remove_file(&task.output_file)?;
    let input = json!({"action":"output", "intent":"inspect", "task_id":task.task_id});
    let result = BgTool::execute_with_manager(&manager, input, agent).await?;
    assert!(result.output.contains("Do not rerun"));
    Ok(())
}

#[tokio::test]
async fn serverless_background_actions_require_exact_session_ownership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let a = "a::shared";
    let b = "b::shared";
    let pending = |_| std::future::pending::<Result<background::TaskResult>>();
    let own = manager.spawn("own", a, pending).await;
    let foreign = manager.spawn("private", b, pending).await;
    std::fs::write(&own.output_file, "public to a")?;
    std::fs::write(&foreign.output_file, "private to b")?;
    let run = |mut input: Value| {
        input["intent"] = json!("inspect task");
        input["session_only"] = json!(false);
        BgTool::execute_with_manager(&manager, input, ctx(a))
    };
    for action in ["list", "status"] {
        let result = run(json!({"action":action,"latest":true})).await?;
        let result = format!("{result:?}");
        assert!(result.contains(&own.task_id));
        assert!(!result.contains(&foreign.task_id));
    }
    let before = std::fs::read(&foreign.status_file)?;
    for action in [
        "status",
        "output",
        "tail",
        "wait",
        "watch",
        "delivery",
        "subscribe",
        "cancel",
    ] {
        let err = run(json!({"action":action,"task_id":foreign.task_id,
            "max_wait_seconds":0,"stall_wake_seconds":30}))
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("Task not found"),
            "{action}: {err}"
        );
    }
    for action in ["status", "wait"] {
        assert!(run(json!({"action":action,"task_ids":[own.task_id,foreign.task_id],"max_wait_seconds":0})).await.is_err());
    }
    assert!(
        run(json!({"action":"cleanup","max_age_hours":0}))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&foreign.status_file)?, before);
    assert!(manager.is_live_task(&foreign.task_id));
    assert!(!manager.owned_by("a::other", &own.task_id).await);
    assert!(!manager.owned_by(a, "../invalid").await);
    let result = run(json!({"action":"output","task_id":own.task_id})).await?;
    assert!(result.output.contains("public to a"));
    run(json!({"action":"cancel","task_id":own.task_id})).await?;
    assert!(manager.cancel(&foreign.task_id).await?);
    Ok(())
}
