use super::*;

fn ctx(session: &str) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: "test".into(),
        tool_call_id: "bg".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    }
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
