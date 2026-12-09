#[test]
fn abnormal_incomplete_stop_excludes_natural_completion() {
    for reason in [None, Some("end_turn"), Some("stop")] {
        assert!(super::incomplete_turn_stop(reason).is_none());
    }
    for reason in ["max_tokens", "length", "tool_use"] {
        assert!(
            matches!(super::incomplete_turn_stop(Some(reason)), Some(crate::protocol::ServerEvent::TurnStopped {
            reason: crate::protocol::TurnStopReason::LimitReached,
            provider_stop_reason: Some(raw), ..
        }) if raw == reason)
        );
    }
}

use super::*;
use serde_json::json;

fn tool_call(name: &str, input: serde_json::Value) -> ToolCall {
    ToolCall {
        id: "toolu_test".to_string(),
        name: name.to_string(),
        input,
        intent: None,
        thought_signature: None,
    }
}

#[test]
fn reload_interrupted_bg_wait_is_non_error_and_resumable() {
    let tc = tool_call(
        "bg",
        json!({"action": "wait", "task_id": "bg-123", "max_wait_seconds": 300}),
    );

    let (message, is_error) = reload_interrupted_tool_result(&tc, 1.2);

    assert!(!is_error);
    assert!(
        message.contains("Rerun the same tool call to resume the wait and see the final status.")
    );
    assert!(message.contains("Bash commands keep running across reloads, but other in-process tasks that did not finish within the reload grace period were stopped."));
    assert!(message.contains("\"task_id\":\"bg-123\""));
}

#[test]
fn reload_interrupted_non_wait_tool_remains_error() {
    let tc = tool_call("bash", json!({"command": "sleep 10"}));

    let (message, is_error) = reload_interrupted_tool_result(&tc, 1.2);

    assert!(is_error);
    assert!(message.contains("interrupted by server reload"));
}

#[cfg(unix)]
use crate::message::{ContentBlock, Role, StreamEvent};
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
#[test]
fn mpsc_reload_keeps_native_shell_aliases_alive() {
    let _lock = crate::storage::lock_test_env();
    let _home = ReloadHome::new();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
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
    });
}

#[cfg(unix)]
struct ReloadHome {
    _directory: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

#[cfg(unix)]
impl ReloadHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = jcode_env::var_os("JCODE_HOME");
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

#[cfg(unix)]
impl Drop for ReloadHome {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(home) => crate::env::set_var("JCODE_HOME", home),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        crate::config::invalidate_config_cache();
    }
}

#[cfg(unix)]
#[derive(Clone)]
struct ReloadShellProvider {
    name: &'static str,
    command: String,
    calls: Arc<AtomicUsize>,
}

#[cfg(unix)]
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
