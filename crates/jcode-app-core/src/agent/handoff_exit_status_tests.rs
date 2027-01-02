use super::*;

#[tokio::test]
async fn handed_off_shell_preserves_exit_status_for_aliases_and_both_shell_paths() {
    for (name, detached, code) in [
        ("bash", false, Some(7)),
        ("functions.shell", false, Some(23)),
        ("shell_exec", true, Some(9)),
        ("functions.bash", true, Some(0)),
        ("bash", false, None),
    ] {
        let project = tempfile::tempdir().unwrap();
        let release = project.path().join("release");
        let registry = Registry::new(Arc::new(NoRequestProvider)).await;
        let session = format!(
            "handoff-exit-{}-{code:?}",
            project.path().file_name().unwrap().to_string_lossy()
        );
        let ctx = ToolContext {
            session_id: session,
            message_id: "message".into(),
            tool_call_id: "shell-exit".into(),
            working_dir: Some(project.path().to_owned()),
            stdin_request_tx: None,
            graceful_shutdown_signal: detached.then(InterruptSignal::new),
            execution_mode: if detached {
                ToolExecutionMode::AgentTurn
            } else {
                ToolExecutionMode::Direct
            },
        };
        let termination = match code {
            Some(code) => format!("exit {code}"),
            None => "kill -TERM $$".to_string(),
        };
        let output = execute_with_background_budget(
            registry,
            name.into(),
            serde_json::json!({"command":format!("while [ ! -f '{}' ]; do sleep 0.02; done; printf shell-result; {termination}", release.display()),"timeout":80}),
            ctx,
            SoftInterruptQueue::default(),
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
        tokio::fs::write(&release, "go").await.unwrap();
        let finished = crate::background::global()
            .wait(id, Duration::from_secs(10), false)
            .await
            .unwrap();
        let expected = if code == Some(0) {
            crate::bus::BackgroundTaskStatus::Completed
        } else {
            crate::bus::BackgroundTaskStatus::Failed
        };
        assert_eq!(
            finished.task.status, expected,
            "{name}, detached={detached}"
        );
        assert_eq!(finished.task.exit_code, code, "{name}, detached={detached}");
        assert!(
            crate::background::global()
                .output(id)
                .await
                .unwrap()
                .contains("shell-result")
        );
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
        anyhow::bail!("shell status regression must not call a provider")
    }

    fn name(&self) -> &str {
        "shell-test"
    }

    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}
