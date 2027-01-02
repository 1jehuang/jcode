use super::*;
use crate::message::{ContentBlock, Role};
use crate::wait_registry;
use futures::{AsyncBufReadExt, TryStreamExt, io::BufReader};
use jcode_serverless::auth_proxy::GRANT_HEADER;
use jcode_serverless::gateway::{STREAM_TURN_HEADER, TURN_ID_HEADER};
use serde_json::{Value, json};

#[derive(Clone)]
struct WaitingModel {
    task: String,
    calls: Arc<AtomicUsize>,
    lost: bool,
}

#[async_trait]
impl Provider for WaitingModel {
    fn name(&self) -> &str {
        "mock-todo-wait"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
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
                let todo = tools.iter().find(|t| t.name == "todo").context("todo")?;
                let fields = &todo.input_schema["properties"]["add"]["items"]["properties"];
                let wait = fields["waiting_on"]["description"]
                    .as_str()
                    .context("waiting_on description")?;
                anyhow::ensure!(wait.contains("1h") && crate::util::estimate_tokens(wait) <= 25);
                let auth = fields["requires_user_auth"]["description"]
                    .as_str()
                    .context("requires_user_auth description")?;
                anyhow::ensure!(
                    auth.contains("background verifier") && auth.contains("waiting_on")
                );
                let item = |name: &str| {
                    json!({
                        "name": name, "phase": 1, "lane": "review", "priority": "high",
                        "status": "pending", "confidence": "plausible",
                        "waiting_on": {"ids": [self.task], "reason": "Await the build"}
                    })
                };
                let input = json!({"intent": "Track build checks", "add": [
                    item("Check logs"), item("Check artifacts")
                ]});
                vec![
                    StreamEvent::ToolUseStart {
                        id: "plan".into(),
                        name: "todo".into(),
                    },
                    StreamEvent::ToolInputDelta(input.to_string()),
                    StreamEvent::ToolUseEnd,
                    StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".into()),
                    },
                ]
            }
            1 => reply("Waiting."),
            2 => {
                // Check the new model input, not the earlier tool call containing the ID.
                let expected = if self.lost {
                    "outcome unknown"
                } else {
                    "completed"
                };
                let receipt = messages
                    .iter()
                    .rev()
                    .take_while(|m| m.role == Role::User)
                    .flat_map(|m| &m.content)
                    .any(|b| {
                        matches!(b, ContentBlock::Text { text, .. }
                        if text.contains(&self.task) && text.to_lowercase().contains(expected)
                            && !text.contains("private diagnostic"))
                    });
                anyhow::ensure!(receipt, "missing task update on resume");
                // Deliberately leave both todos unchanged. This receipt is consumed.
                reply("Reviewed.")
            }
            _ => anyhow::bail!("duplicate wake for a shared dependency"),
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn hosted_todo_streams_then_resumes_once_for_shared_background_task() -> Result<()> {
    if !isolated_gateway_test("hosted_todo_streams_then_resumes_once_for_shared_background_task")? {
        return Ok(());
    }
    shared_background_task(false).await
}

#[tokio::test]
async fn hosted_todo_resumes_after_task_receipt_loss_without_restarting_it() -> Result<()> {
    if !isolated_gateway_test("hosted_todo_resumes_after_task_receipt_loss_without_restarting_it")?
    {
        return Ok(());
    }
    shared_background_task(true).await
}

async fn shared_background_task(lost: bool) -> Result<()> {
    let storage = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("todo-wait-test"));
    let tenant = TenantId::remote("todo-wait")?;
    let grant = signer.issue(&tenant, "anthropic", 60);
    let scoped = scoped_session_id(&tenant, "root");
    let (release, gate) = tokio::sync::oneshot::channel();
    let task = crate::background::global()
        .spawn("build", &scoped, move |_| async move {
            gate.await?;
            if lost {
                return Err(jcode_tool_types::UnknownToolOutcome::new("private diagnostic").into());
            }
            Ok(crate::background::TaskResult::completed(Some(0)))
        })
        .await;
    let calls = Arc::new(AtomicUsize::new(0));
    let model = WaitingModel {
        task: task.task_id.clone(),
        calls: calls.clone(),
        lost,
    };
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |_, _| Ok(model.fork())),
    )
    .await?;
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()?
        .post(format!("http://{}/v1/sessions/root/turn", gateway.addr()))
        .header(GRANT_HEADER, grant.expose())
        .header(TURN_ID_HEADER, "review")
        .header(STREAM_TURN_HEADER, "1")
        .json(&json!({"provider": "anthropic", "prompt": "Review the build"}))
        .send()
        .await?
        .error_for_status()?;
    let body = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .into_async_read();
    let mut lines = BufReader::new(body).lines();
    let mut changes = wait_registry::subscribe_changes();
    let mut release = Some(release);
    let mut text = String::new();
    let mut notices = 0;
    loop {
        // Hold the receipt until the client has the reply AND the turn is parked.
        if text == "Waiting."
            && wait_registry::current(&scoped).is_some()
            && let Some(release) = release.take()
        {
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            let todos = crate::todo::load_todos(&scoped)?;
            assert_eq!(todos.len(), 2);
            for todo in todos {
                assert_eq!(todo.waiting_on, [task.task_id.as_str()]);
            }
            release.send(()).unwrap();
        }
        let line = tokio::select! {
            line = lines.try_next() => line?.context("stream ended without a terminal response")?,
            changed = changes.changed(), if release.is_some() => { changed?; continue; }
        };
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let frame: Value = serde_json::from_str(data)?;
        if frame["type"] == "end" {
            assert!(release.is_none(), "turn ended before task release: {frame}");
            assert_eq!(frame["status"], "200 OK", "{frame}");
            let result: Value = serde_json::from_str(frame["body"].as_str().unwrap())?;
            assert_eq!(result["response"], "Reviewed.");
            break;
        }
        for event in frame["events"].as_array().into_iter().flatten() {
            match event["kind"].as_str() {
                Some("tool_done") => assert_eq!(event["is_error"], false, "{event}"),
                Some("text") => text.push_str(event["text"].as_str().unwrap()),
                Some("interleaved") => {
                    assert!(release.is_none());
                    assert_eq!(text, "Waiting.");
                    assert_eq!(event["display_role"], "background_task");
                    assert!(event["content"].as_str().unwrap().contains(&task.task_id));
                    notices += 1;
                }
                _ => {}
            }
        }
    }
    assert_eq!(text, "Waiting.Reviewed.");
    assert_eq!(notices, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(wait_registry::current(&scoped).is_none());
    Ok(())
}
