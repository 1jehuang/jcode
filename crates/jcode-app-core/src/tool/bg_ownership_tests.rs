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
            tokio::spawn(async { Ok(ToolOutput::new(UnknownToolOutcome::MARKER)) }),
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
