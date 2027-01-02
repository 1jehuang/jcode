use super::*;
use crate::message::ContentBlock;
use serde_json::json;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, PartialEq)]
enum FollowUp {
    Wait,
    Foreground,
    ForegroundBatch,
    WaitAfterEof,
    InspectAfterEof,
}

#[derive(Clone)]
struct BackgroundModel {
    calls: Arc<AtomicUsize>,
    marker: std::path::PathBuf,
    task: Arc<OnceLock<String>>,
    follow_up: FollowUp,
}

fn receipt<'a>(messages: &'a [Message], id: &str) -> Result<&'a str> {
    messages
        .iter()
        .flat_map(|m| &m.content)
        .find_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } if tool_use_id == id => Some(content.as_str()),
            _ => None,
        })
        .with_context(|| format!("missing {id} tool result"))
}

#[async_trait::async_trait]
impl Provider for BackgroundModel {
    fn name(&self) -> &str {
        "background-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let tool = |name: &str, input: serde_json::Value| {
            vec![
                StreamEvent::ToolUseStart {
                    id: name.into(),
                    name: name.into(),
                },
                StreamEvent::ToolInputDelta(input.to_string()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        };
        let reply = |text: &str| {
            vec![
                StreamEvent::TextDelta(text.into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        let events = match self.calls.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let mut input = json!({
                    "intent": "Wait for release", "notify": false,
                    "command": r#"test -f gate || exit 1
echo "$JCODE_SESSION_ID" >> starts
while [[ ! -s gate ]]; do [[ -f gate && $SECONDS -lt 25 ]] || exit 2; sleep 0.02; done
cat gate"#,
                });
                if matches!(
                    self.follow_up,
                    FollowUp::Foreground | FollowUp::ForegroundBatch
                ) {
                    input["timeout"] = json!(50);
                } else {
                    input["run_in_background"] = json!(true);
                }
                if self.follow_up == FollowUp::ForegroundBatch {
                    input["tool"] = json!("bash");
                    tool(
                        "batch",
                        json!({"intent":"Background one subcall", "tool_calls":[input,
                            {"tool":"bash", "command":"echo once >> checks; echo sibling-result", "intent":"Fast sibling"}
                        ]}),
                    )
                } else {
                    tool("bash", input)
                }
            }
            1 => {
                let output = if self.follow_up == FollowUp::ForegroundBatch {
                    let text = receipt(messages, "batch")?;
                    assert!(
                        text.contains("sibling-result") && text.contains("do not rerun"),
                        "{text}"
                    );
                    text
                } else {
                    receipt(messages, "bash")?
                };
                let id = output
                    .lines()
                    .find_map(|s| s.strip_prefix("Task ID: "))
                    .with_context(|| format!("bash not adopted: {output}"))?;
                self.task.set(id.trim().to_owned()).unwrap();
                // Adoption alone doesn't prove dispatch. Don't end the first turn
                // until the bound worker has actually performed its side effect.
                while !self.marker.metadata().is_ok_and(|m| m.len() > 0) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                reply("started")
            }
            2 if self.follow_up == FollowUp::InspectAfterEof => {
                let id = self.task.get().unwrap();
                tool(
                    "batch",
                    json!({"intent":"Check prior work", "tool_calls":[
                        {"tool":"bg", "action":"output", "task_id":id, "tail_lines":20, "intent":"Inspect observer"},
                        {"tool":"bash", "command":"echo once >> checks; echo sibling-result", "intent":"Record check"},
                        {"tool":"read", "file_path":"starts", "intent":"Check starts"},
                        {"tool":"read", "file_path":"gate", "intent":"Check gate"}
                    ]}),
                )
            }
            2 => tool(
                "bg",
                json!({
                    "intent": "Wait for the original command", "action": "wait",
                    "task_id": self.task.get().unwrap(), "max_wait_seconds": 10,
                    "include_output_preview": true,
                }),
            ),
            3 if self.follow_up == FollowUp::InspectAfterEof => reply(receipt(messages, "batch")?),
            3 => reply(receipt(messages, "bg")?),
            _ => anyhow::bail!("unexpected additional inference"),
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

async fn reply(mut stream: EventStream) -> Result<String> {
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Error { message, .. } => anyhow::bail!(message),
            _ => {}
        }
    }
    Ok(text)
}

#[tokio::test]
async fn new_turn_preserves_adopted_bash_receipt_without_replay() -> Result<()> {
    check_receipt("background-rotate", FollowUp::Wait).await
}

#[tokio::test]
async fn short_foreground_bash_preserves_receipt_across_turns() -> Result<()> {
    check_receipt("foreground-rotate", FollowUp::Foreground).await
}

#[tokio::test]
async fn short_foreground_bash_in_batch_preserves_both_receipts() -> Result<()> {
    check_receipt("foreground-batch", FollowUp::ForegroundBatch).await
}

#[tokio::test]
async fn worker_eof_after_adopted_bash_dispatch_is_unknown_without_replay() -> Result<()> {
    check_receipt("background-eof", FollowUp::WaitAfterEof).await
}

#[tokio::test]
async fn batch_inspects_lost_background_receipt_without_aborting_or_replaying() -> Result<()> {
    check_receipt("background-inspect", FollowUp::InspectAfterEof).await
}

async fn check_receipt(session: &str, follow_up: FollowUp) -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let gate = workspace.path().join("gate");
    std::fs::write(&gate, "")?;
    let model = Arc::new(BackgroundModel {
        calls: Default::default(),
        task: Default::default(),
        marker: workspace.path().join("starts"),
        follow_up,
    });
    let (_gateway, mut provider, scoped) =
        live_worker(session, storage.path(), workspace.path(), model.clone()).await?;
    let manager = crate::background::global();
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        let first = provider
            .complete(&[Message::user("start")], &[], "", None)
            .await?;
        assert_eq!(reply(first).await?, "started");
        let id = model.task.get().context("missing original task ID")?;
        assert!(manager.owned_by(&scoped, id).await);
        assert!(manager.has_live_session_tasks(&scoped).await);

        if matches!(
            follow_up,
            FollowUp::WaitAfterEof | FollowUp::InspectAfterEof
        ) {
            // A fork has its own ExecutionWorker. Drop the original provider
            // entirely and observe EOF before reconnecting or releasing bash.
            provider = provider.fork();
            provider.set_session_id(session);
            while manager.has_live_session_tasks(&scoped).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let saved = manager.status(id).await.context("missing EOF receipt")?;
            assert!(saved.outcome_unknown(), "{saved:?}");
            std::fs::write(&gate, "late result")?;
        }
        let prompt = if follow_up == FollowUp::InspectAfterEof {
            "inspect"
        } else {
            "wait"
        };
        let second = provider
            .complete(&[Message::user(prompt)], &[], "", None)
            .await?;
        if follow_up == FollowUp::InspectAfterEof {
            let output = reply(second).await?;
            assert!(
                output.contains(id) && output.contains("Do not rerun"),
                "{output}"
            );
            assert!(output.contains("sibling-result"), "{output}");
            assert!(
                output.contains("late result") && output.contains(session),
                "{output}"
            );
            assert!(
                output.contains("Completed: 4 succeeded, 0 failed"),
                "{output}"
            );
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("checks"))?,
                "once\n"
            );
            assert_eq!(model.calls.load(Ordering::SeqCst), 4);
            let saved = manager.status(id).await.context("missing EOF receipt")?;
            assert!(saved.outcome_unknown() && !saved.wake);
        } else if follow_up == FollowUp::WaitAfterEof {
            let output = reply(second).await?;
            assert!(
                output.contains(id) && output.contains("Status: unknown"),
                "{output}"
            );
            assert!(output.contains("Do not rerun"), "{output}");
            assert_eq!(model.calls.load(Ordering::SeqCst), 4);
            let saved = manager.status(id).await.context("missing EOF receipt")?;
            assert!(saved.outcome_unknown() && !saved.wake);
        } else {
            let mut answer = std::pin::pin!(reply(second));
            // The second turn must reach bg wait while the old worker is still busy.
            let mut changes = crate::wait_registry::subscribe_changes();
            while crate::wait_registry::current(&scoped).is_none() {
                tokio::select! {
                    result = &mut answer => anyhow::bail!("bg returned before release: {result:?}"),
                    changed = changes.changed() => changed?,
                }
            }
            std::fs::write(&gate, "original-worker-result")?;
            let output = answer.await?;
            assert!(output.contains(&format!("Task: {id}")), "{output}");
            assert!(output.contains("Status: completed"), "{output}");
            assert!(output.contains("original-worker-result"), "{output}");
            if follow_up == FollowUp::ForegroundBatch {
                assert_eq!(
                    std::fs::read_to_string(workspace.path().join("checks"))?,
                    "once\n"
                );
            }
            assert_eq!(model.calls.load(Ordering::SeqCst), 4);
        }
        assert_eq!(
            std::fs::read_to_string(&model.marker)?,
            format!("{session}\n")
        );
        Ok::<_, anyhow::Error>(())
    })
    .await;
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    if let Some(id) = model.task.get() {
        let _ = std::fs::remove_file(manager.status_path_for(id));
        let _ = std::fs::remove_file(manager.output_path_for(id));
    }
    result?
}
