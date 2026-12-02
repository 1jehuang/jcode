#![expect(
    clippy::await_holding_lock,
    reason = "isolates disposable config overrides"
)]

use super::*;
use crate::message::{ContentBlock, Role, StreamEvent};
use std::sync::atomic::{AtomicUsize, Ordering};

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

#[tokio::test]
async fn mpsc_reload_keeps_native_shell_aliases_alive() {
    let _lock = crate::storage::lock_test_env();
    let _home = ReloadHome::new();
    assert_eq!(
        crate::config::config().tools.auto_background_timeout_ms,
        30_000
    );
    for name in ["bash", "functions.shell", "shell_exec", "functions.bash"] {
        let project = tempfile::tempdir().unwrap();
        let started = project.path().join("started");
        let release = project.path().join("release");
        let done = project.path().join("survived");
        let calls = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn crate::provider::Provider> = Arc::new(ReloadShellProvider {
            name,
            command: format!(
                "printf started > '{}'; while [ -d '{}' ] && [ ! -f '{}' ]; do sleep 0.02; done; printf survived > '{}'",
                started.display(),
                project.path().display(),
                release.display(),
                done.display()
            ),
            calls: calls.clone(),
        });
        let registry = Registry::new(provider.clone()).await;
        let mut agent =
            Agent::new_with_initial_working_dir(provider, registry, project.path().to_str());
        agent.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "Run the shell".into(),
                cache_control: None,
            }],
        );
        let signal = agent.graceful_shutdown_signal();
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut turn = tokio::spawn(async move { agent.run_turn_streaming_mpsc(events).await });
        let started = tokio::time::timeout(Duration::from_secs(3), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        signal.fire();
        let stopped = tokio::time::timeout(Duration::from_secs(3), &mut turn).await;
        std::fs::write(&release, "go").unwrap();
        if stopped.is_err() {
            turn.abort();
            let _ = turn.await;
        }
        let survived = tokio::time::timeout(Duration::from_secs(3), async {
            while !done.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(started.is_ok(), "{name} never started");
        assert!(
            stopped.is_ok_and(|result| result.is_ok()),
            "{name} turn did not stop"
        );
        assert!(
            survived.is_ok(),
            "{name} was killed before its reload handoff"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

struct ReloadHome {
    _directory: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

impl ReloadHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", directory.path());
        std::fs::write(
            directory.path().join("config.toml"),
            "[tools]\nauto_background_timeout_ms = 30000\n[features]\nmemory = false\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        Self {
            _directory: directory,
            previous,
        }
    }
}

impl Drop for ReloadHome {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(home) => crate::env::set_var("JCODE_HOME", home),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        crate::config::invalidate_config_cache();
    }
}

#[derive(Clone)]
struct ReloadShellProvider {
    name: &'static str,
    command: String,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl crate::provider::Provider for ReloadShellProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        anyhow::ensure!(
            self.calls.fetch_add(1, Ordering::SeqCst) == 0,
            "reload must not open another provider request"
        );
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamEvent::ToolUseStart {
                id: "reload-shell".into(),
                name: self.name.into(),
            }),
            Ok(StreamEvent::ToolInputDelta(
                serde_json::json!({"command":self.command,"timeout":600000}).to_string(),
            )),
            Ok(StreamEvent::ToolUseEnd),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("tool_use".into()),
            }),
        ])))
    }
    fn name(&self) -> &str {
        "reload-shell-test"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(self.clone())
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
