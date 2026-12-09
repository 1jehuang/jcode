use super::*;

#[tokio::test]
async fn handed_off_detached_shell_keeps_its_output_file_live() {
    let project = tempfile::tempdir().unwrap();
    let release = project.path().join("release");
    let registry = Registry::new(Arc::new(NoRequestProvider)).await;
    let ctx = ToolContext {
        session_id: format!(
            "handoff-output-{}",
            project.path().file_name().unwrap().to_string_lossy()
        ),
        message_id: "message".into(),
        tool_call_id: "live-output".into(),
        working_dir: Some(project.path().to_owned()),
        stdin_request_tx: None,
        graceful_shutdown_signal: Some(InterruptSignal::new()),
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let output = execute_with_background_budget(
        registry,
        "bash".into(),
        serde_json::json!({"command":format!("printf 'first-output\\n'; while [ -d '{}' ] && [ ! -f '{}' ]; do sleep 0.02; done; printf 'last-output\\n'", project.path().display(),release.display()),"timeout":80}),
        ctx,
        Duration::from_millis(20),
    ).await.unwrap();
    let id = output
        .output
        .split("task_id: ")
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap();
    let path = crate::background::global().output_path_for(id);
    let live = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if tokio::fs::read_to_string(&path)
                .await
                .unwrap()
                .contains("first-output")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let cleanup_live = if live.is_ok() {
        crate::background::global().cleanup(0).await.unwrap();
        tokio::fs::read_to_string(&path)
            .await
            .unwrap()
            .contains("first-output")
    } else {
        false
    };
    // Release before asserting, so the failing control never strands a shell.
    tokio::fs::write(&release, "go").await.unwrap();
    let finished = crate::background::global()
        .wait(id, Duration::from_secs(10), false)
        .await
        .unwrap();
    assert!(
        live.is_ok(),
        "adopted output stays empty while the shell is still running"
    );
    assert!(cleanup_live, "cleanup removed running output");
    assert_eq!(
        finished.task.status,
        crate::bus::BackgroundTaskStatus::Completed
    );
    let final_output = tokio::fs::read_to_string(&path).await.unwrap();
    assert!(final_output.contains("first-output"));
    assert!(final_output.contains("last-output"));
}

#[tokio::test]
async fn cleanup_preserves_every_shell_source_of_a_handed_off_batch() {
    let project = tempfile::tempdir().unwrap();
    let release = project.path().join("release-batch");
    let registry = Registry::new(Arc::new(NoRequestProvider)).await;
    let ctx = ToolContext {
        session_id: format!(
            "batch-output-{}",
            project.path().file_name().unwrap().to_string_lossy()
        ),
        message_id: "message".into(),
        tool_call_id: "live-batch".into(),
        working_dir: Some(project.path().to_owned()),
        stdin_request_tx: None,
        graceful_shutdown_signal: Some(InterruptSignal::new()),
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let calls: Vec<_> = (0..2).map(|index| {
        let label = format!("source-{index}");
        let marker = serde_json::json!({"percent":10,"message":label});
        serde_json::json!({"tool":"bash","parameters":{"command":format!(
            "printf '%s\\n' '{label}' 'JCODE_PROGRESS {marker}'; while [ -d '{}' ] && [ ! -f '{}' ]; do sleep 0.02; done; printf '%s\\n' 'tail-{index}'",
            project.path().display(),release.display()),"timeout":80}})
    }).collect();
    let mut events = crate::bus::Bus::global().subscribe();
    let output = execute_with_background_budget(
        registry,
        "batch".into(),
        serde_json::json!({"tool_calls":calls}),
        ctx,
        Duration::from_millis(20),
    )
    .await
    .unwrap();
    let id = output
        .output
        .split("task_id: ")
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap();
    // Each progress follower starts only after its shell's attachment callback finishes.
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        let mut sources = std::collections::HashSet::new();
        while sources.len() < 2 {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(error) => return Err(error),
            };
            if let crate::bus::BusEvent::BackgroundTaskProgress(event) = event
                && event.task_id == id
                && let Some(message) = event.progress.message
                && matches!(message.as_str(), "source-0" | "source-1")
            {
                sources.insert(message);
            }
        }
        Ok(())
    })
    .await;
    let ready = ready.is_ok_and(|result| result.is_ok());
    let cleanup = if ready {
        crate::background::global().cleanup(0).await
    } else {
        Ok(0)
    };
    tokio::fs::write(&release, "go").await.unwrap();
    let finished = crate::background::global()
        .wait(id, Duration::from_secs(10), false)
        .await
        .unwrap();
    assert!(
        ready,
        "both actual shell callbacks must finish before cleanup"
    );
    assert!(cleanup.is_ok());
    assert_eq!(
        finished.task.status,
        crate::bus::BackgroundTaskStatus::Completed
    );
    let output = crate::background::global().output(id).await.unwrap();
    for label in ["source-0", "source-1", "tail-0", "tail-1"] {
        assert!(output.contains(label), "cleanup lost {label}: {output}");
    }
}

struct NoRequestProvider;

#[async_trait::async_trait]
impl crate::provider::Provider for NoRequestProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        anyhow::bail!("shell output regression must not call a provider")
    }
    fn name(&self) -> &str {
        "shell-output-test"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}
