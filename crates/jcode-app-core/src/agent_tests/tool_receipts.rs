use super::*;
use crate::network_retry::INFERENCE_NO_REPLAY;
use crate::provider::{NativeToolResult, NativeToolResultSender};
use crate::tool::remote_exec::UnknownToolOutcome;
use jcode_tool_types::recovery::{TurnStop, turn_stop};

#[cfg(unix)]
#[tokio::test]
async fn asap_keeps_explicit_background_bash_receipt() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let (mut agent, provider, _) = setup().await;
    agent.registry = Registry::new(agent.provider.clone()).await;
    let queue = agent.soft_interrupt_queue();
    let (events, mut rx) = tokio_mpsc::unbounded_channel();
    let input = json!({
        "command": "echo receipt-probe; exit 23",
        "run_in_background": true,
        "notify": false,
    });
    for event in [
        StreamEvent::ToolUseStart {
            id: "shell".into(),
            name: "bash".into(),
        },
        delta("shell", &input.to_string()),
        end("shell"),
    ] {
        provider.try_send(Ok(event)).unwrap();
    }
    let interleave = async {
        // ToolExec closes the arguments. Withhold MessageEnd so ASAP is queued
        // before the agent can spawn Bash, without racing the shell process.
        while !matches!(next_tool_event(&mut rx).await, ServerEvent::ToolExec { .. }) {}
        queue.lock().unwrap().push(SoftInterruptMessage {
            content: "respond now".into(),
            images: vec![],
            urgent: false,
            source: SoftInterruptSource::User,
            client_id: None,
        });
        provider.try_send(Ok(finish())).unwrap();
        drop(provider);
    };
    let timeout = Duration::from_secs(10);
    let (turn, ()) = tokio::time::timeout(timeout, async {
        tokio::join!(agent.run_turn_streaming_mpsc(events), interleave)
    })
    .await
    .unwrap();
    turn.unwrap();

    let mut receipt = String::new();
    let mut injected = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            ServerEvent::ToolDone { id, output, .. } if id == "shell" => receipt = output,
            ServerEvent::SoftInterruptInjected { content, .. } if content == "respond now" => {
                injected = true;
            }
            _ => {}
        }
    }
    let id = receipt
        .lines()
        .find_map(|line| line.strip_prefix("Task ID: "))
        .or_else(|| Some(receipt.split_once("task_id: ")?.1.split_once(')')?.0))
        .unwrap_or_else(|| panic!("missing Bash task id: {receipt}"));
    // Run the original same-session wait, including its lost-receipt guard.
    let wait = agent
        .registry
        .execute(
            "bg",
            json!({"action":"wait", "intent":"Check command", "task_id":id,
            "max_wait_seconds":10, "include_output_preview":true}),
            ToolContext {
                session_id: agent.session_id().into(),
                message_id: "follow-up".into(),
                tool_call_id: "wait".into(),
                working_dir: None,
                stdin_request_tx: None,
                decision_request_tx: None,
                graceful_shutdown_signal: None,
                execution_mode: ToolExecutionMode::AgentTurn,
            },
        )
        .await;
    // A regression also leaves a nested command. Reap both before asserting.
    let bg = crate::background::global();
    let owned = bg.list_owned(agent.session_id()).await;
    for row in &owned {
        if row.task_id != id {
            bg.wait(&row.task_id, timeout, false).await.unwrap();
        }
        std::fs::remove_file(bg.output_path_for(&row.task_id)).unwrap();
        std::fs::remove_file(bg.status_path_for(&row.task_id)).unwrap();
    }
    assert!(injected);
    let wait = wait.unwrap();
    let metadata = wait.metadata.unwrap();
    let task = &metadata["task"];
    assert_eq!(task["exit_code"], 23, "{receipt}\n{}", wait.output);
    assert_eq!(task["status"], "failed");
    assert_eq!(task["outcome_unknown"], false);
    assert!(wait.output.lines().any(|line| line == "receipt-probe"));
    assert_eq!(owned.len(), 1);
    assert_eq!(owned[0].task_id, id);
}

#[tokio::test]
async fn non_hosted_receipt_loss_still_stops_before_siblings() {
    check_lost_receipt(Loss::Worker, false).await;
    check_lost_receipt(Loss::NativeWorker, false).await;
}

#[tokio::test]
async fn hosted_receipt_loss_reaches_the_live_model_without_replaying() {
    check_lost_receipt(Loss::Worker, true).await;
    check_lost_receipt(Loss::NativeWorker, true).await;
}

#[tokio::test]
async fn lost_native_receiver_after_dispatch_preserves_uncertainty_without_replay() {
    check_lost_receipt(Loss::NativeReceiver, false).await;
    check_lost_receipt(Loss::NativeReceiver, true).await;
}

enum Loss {
    Worker,
    NativeWorker,
    NativeReceiver,
}

async fn check_lost_receipt(loss: Loss, hosted: bool) {
    use crate::tool::remote_exec;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader, duplex, split};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let callback = !matches!(loss, Loss::Worker);
    for streaming in [false, true] {
        let (sender, replies) = tokio_mpsc::channel(2);
        let mut replies = Some(replies);
        let (mut agent, tx, log) = setup_in_scope(Some(sender), callback, hosted).await;
        agent
            .registry
            .register("write".into(), Arc::new(CaptureTool(log.clone())))
            .await;
        let session = agent.session.id.clone();
        let (local, remote) = duplex(8192);
        let (reader, writer) = split(local);
        remote_exec::attach_session_worker_stream(&session, reader, writer, None).await;
        let peer = async {
            let mut peer = BufReader::new(remote);
            let mut line = String::new();
            peer.read_line(&mut line).await.unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(frame["type"], "call");
            assert_eq!(frame["name"], "write");
            assert_eq!(frame["tool_call_id"], "remote");
            // The write may have committed. Lose only the inference callback
            // or only the execution worker, never both at once.
            if matches!(loss, Loss::NativeReceiver) {
                drop(replies.take());
                Some((peer, frame["id"].clone()))
            } else {
                None
            }
        };
        let input = json!({"file_path":"fixture","content":"one"});
        let events = if callback {
            vec![
                StreamEvent::NativeToolCall {
                    request_id: "remote".into(),
                    tool_name: "write".into(),
                    input,
                },
                native(),
                finish(),
            ]
        } else {
            vec![
                start("prior"),
                delta("prior", r#"{"prior":true}"#),
                end("prior"),
                StreamEvent::ToolUseStart {
                    id: "remote".into(),
                    name: "write".into(),
                },
                delta("remote", &input.to_string()),
                end("remote"),
                start("sibling"),
                delta("sibling", "{}"),
                end("sibling"),
                finish(),
            ]
        };
        for event in events {
            tx.send(Ok(event)).await.unwrap();
        }
        drop(tx);
        let (events, mut live) = tokio_mpsc::unbounded_channel();
        let turn = async {
            if streaming {
                agent.run_turn_streaming_mpsc(events).await
            } else {
                agent.run_turn(false).await.map(drop)
            }
        };
        let (result, peer) =
            tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(turn, peer) })
                .await
                .unwrap();
        remote_exec::unregister_session_worker(&session).await;
        let continued = hosted && !matches!(loss, Loss::NativeReceiver);
        if continued {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert_eq!(turn_stop(&format!("{error:#}")), Some(TurnStop::Unknown));
            assert!(error.is::<UnknownToolOutcome>(), "{error:#}");
            assert!(crate::network_retry::classify_network_interruption(error.as_ref()).is_none());
        }
        if let Some((mut peer, id)) = peer {
            // Drain to EOF: the exact request can be cancelled, never issued again.
            let mut tail = String::new();
            tokio::time::timeout(Duration::from_secs(2), peer.read_to_string(&mut tail))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&tail).unwrap(),
                json!({"type":"cancel","id":id})
            );
        } else if continued && callback {
            let mut replies = replies.unwrap();
            let loss = replies.try_recv().unwrap();
            assert_eq!(loss.request_id, "remote");
            assert!(loss.is_error && loss.result.error.unwrap().contains("outcome unknown"));
            let next = replies.try_recv().unwrap();
            assert_eq!(next.request_id, "callback");
            assert!(!next.is_error && replies.try_recv().is_err());
            assert_eq!(*log.lock().unwrap(), [json!({"run":1})]);
            continue;
        } else {
            assert!(
                replies.unwrap().try_recv().is_err(),
                "uncertainty is not a provider receipt"
            );
        }
        if continued && streaming {
            let mut errors = Vec::new();
            while let Ok(event) = live.try_recv() {
                if let ServerEvent::ToolDone {
                    id, error: Some(_), ..
                } = event
                {
                    errors.push(id);
                }
            }
            assert_eq!(errors, ["remote", "sibling"]);
        }
        let prior = if callback {
            vec![]
        } else {
            vec![json!({"prior":true})]
        };
        assert_eq!(*log.lock().unwrap(), prior);
        let saved = crate::session::Session::load(&session).unwrap();
        let results: Vec<_> = saved
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => Some((tool_use_id.as_str(), content)),
                _ => None,
            })
            .collect();
        assert!(
            results
                .iter()
                .any(|&(id, content)| id == "remote" && content.contains("outcome unknown"))
        );
        if callback {
            assert_eq!(results.len(), 1);
        } else {
            assert_eq!(results.len(), 3);
            assert!(results.contains(&("prior", &"ok".to_string())));
            let reason = if continued { "not run" } else { "missing" };
            assert!(
                results
                    .iter()
                    .any(|&(id, content)| id == "sibling" && content.contains(reason))
            );
        }
        assert_eq!(
            saved
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|block| matches!(block, ContentBlock::Text { text, .. } if text == "done")),
            continued
        );
    }
}

#[tokio::test]
async fn native_receiver_close_respects_ready_receipts_shutdown_and_local_work() {
    // Close in the same poll that returns a result, before the agent joins
    // the tool. The final control instead leaves an unrelated local tool pending.
    struct ClosingTool(&'static str, Mutex<tokio_mpsc::Receiver<NativeToolResult>>);
    #[async_trait]
    impl crate::tool::Tool for ClosingTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "Close the callback receiver"
        }
        fn parameters_schema(&self) -> Value {
            json!({"type":"object"})
        }
        async fn execute(&self, input: Value, ctx: crate::tool::ToolContext) -> Result<ToolOutput> {
            self.1.lock().unwrap().close();
            match input["mode"].as_str().unwrap() {
                "success" => Ok(ToolOutput::new("ok")),
                "error" => anyhow::bail!("known failure"),
                "lost" => Err(UnknownToolOutcome::new("original cause").into()),
                "shutdown" => {
                    ctx.graceful_shutdown_signal.unwrap().fire();
                    std::future::pending().await
                }
                "pending" => std::future::pending().await,
                _ => unreachable!(),
            }
        }
    }

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for (name, mode) in [
        ("batch", "success"),
        ("batch", "error"),
        ("batch", "lost"),
        ("batch", "shutdown"),
        ("capture", "pending"),
    ] {
        let (sender, replies) = tokio_mpsc::channel(1);
        let (mut agent, _tx, _log) = setup_with(Some(sender), true).await;
        let tool = Arc::new(ClosingTool(name, Mutex::new(replies)));
        agent.registry.register(name.into(), tool.clone()).await;
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            agent.run_native_callback(
                &mut Default::default(),
                "test".into(),
                name.into(),
                json!({"mode":mode}),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(tool.1.lock().unwrap().try_recv().is_err());
        assert_eq!(
            error.is::<UnknownToolOutcome>(),
            mode == "lost",
            "{mode}: {error:#}"
        );
        if mode == "lost" {
            assert!(error.to_string().contains("original cause"));
        } else {
            assert_eq!(
                turn_stop(&format!("{error:#}")),
                Some(TurnStop::CommittedWork)
            );
        }
    }
}

fn receipt() -> StreamEvent {
    StreamEvent::ToolResult {
        tool_use_id: "a".into(),
        content: "Error after writing".into(),
        is_error: true,
    }
}

fn native() -> StreamEvent {
    StreamEvent::NativeToolCall {
        request_id: "callback".into(),
        tool_name: "capture".into(),
        input: json!({"run":1}),
    }
}

async fn run(
    streaming: bool,
    events: Vec<StreamEvent>,
    sender: Option<NativeToolResultSender>,
    sdk: bool,
) -> (Agent, Result<()>, usize) {
    let (mut agent, tx, log) = setup_with(sender, sdk).await;
    for event in events {
        tx.send(Ok(event)).await.unwrap();
    }
    drop(tx);
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        if streaming {
            let (events, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(events).await
        } else {
            agent.run_turn(false).await.map(drop)
        }
    })
    .await
    .unwrap();
    let effects = log.lock().unwrap().len();
    (agent, result, effects)
}

fn saved_errors(agent: &Agent) -> usize {
    agent
        .session
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, content, is_error: Some(true) }
            if tool_use_id == "a" && content == "Error after writing")
        })
        .count()
}

#[tokio::test]
async fn late_sdk_receipt_overrides_local_execution_and_survives_reload() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for sdk in [false, true] {
            let (mut agent, result, effects) = run(
                streaming,
                vec![
                    start("a"),
                    delta("a", "{}"),
                    end("a"),
                    finish(),
                    StreamEvent::SessionId("first".into()),
                    receipt(),
                    StreamEvent::SessionId("second".into()),
                ],
                None,
                sdk,
            )
            .await;
            result.unwrap();
            assert_eq!(effects, 0);
            assert_eq!(saved_errors(&agent), 1);
            agent.session = crate::session::Session::load(&agent.session.id).unwrap();
            assert_eq!(saved_errors(&agent), 1);
        }
    }
}

#[tokio::test]
async fn duplicate_or_failed_stream_cannot_erase_a_receipt() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for tail in [
            receipt(),
            start("a"),
            StreamEvent::RetryRollback { attempt: 1, max: 2 },
            StreamEvent::Error {
                message: "connection reset by peer".into(),
                retry_after_secs: None,
            },
        ] {
            let (agent, result, effects) = run(
                streaming,
                vec![
                    start("a"),
                    delta("a", "{}"),
                    end("a"),
                    receipt(),
                    tail,
                    finish(),
                ],
                None,
                false,
            )
            .await;
            assert!(format!("{:#}", result.unwrap_err()).contains(INFERENCE_NO_REPLAY));
            assert_eq!(effects, 0);
            assert_eq!(saved_errors(&agent), 1);
        }
    }
}

#[tokio::test]
async fn native_callback_and_user_interleave_reset_auto_poke_but_notifications_do_not() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let (sender, mut results) = tokio_mpsc::channel(1);
    let (mut agent, tx, log) = setup_with(Some(sender), true).await;
    agent.start_auto_poke_tracking(true);
    assert!(!agent.auto_poke_stopped());
    assert!(!agent.auto_poke_stopped(), "polling is not a reply");
    agent.start_auto_poke_tracking(true);
    for event in [
        native(),
        StreamEvent::TextDelta("done".into()),
        StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".into()),
        },
    ] {
        tx.send(Ok(event)).await.unwrap();
    }
    drop(tx);
    agent.run_turn(false).await.unwrap();
    assert_eq!(results.try_recv().unwrap().request_id, "callback");
    assert_eq!(log.lock().unwrap().len(), 1);
    assert!(!agent.auto_poke_stopped());
    for (source, stopped) in [
        (SoftInterruptSource::User, false),
        (SoftInterruptSource::JarvisUser, false),
        (SoftInterruptSource::BackgroundTask, true),
    ] {
        agent.start_auto_poke_tracking(true);
        assert!(!agent.auto_poke_stopped());
        agent.start_auto_poke_tracking(true);
        agent.queue_soft_interrupt("continue".into(), vec![], false, source);
        assert_eq!(agent.inject_soft_interrupts().len(), 1);
        assert_eq!(agent.auto_poke_stopped(), stopped);
    }
}

#[tokio::test]
async fn native_effect_requires_live_capacity_and_can_only_happen_once() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let (full, _rx) = tokio_mpsc::channel(1);
        full.try_send(NativeToolResult::success("busy".into(), "done".into()))
            .unwrap();
        let (closed, rx) = tokio_mpsc::channel(1);
        drop(rx);
        for sender in [None, Some(full), Some(closed)] {
            let (_, result, effects) = run(streaming, vec![native(), finish()], sender, true).await;
            let error = result.unwrap_err();
            assert_eq!(
                turn_stop(&format!("{error:#}")),
                Some(TurnStop::CommittedWork)
            );
            assert_eq!(effects, 0);
        }
        let (tx, mut rx) = tokio_mpsc::channel(2);
        let (_, result, effects) = run(
            streaming,
            vec![native(), native(), finish()],
            Some(tx),
            true,
        )
        .await;
        assert!(format!("{:#}", result.unwrap_err()).contains(INFERENCE_NO_REPLAY));
        assert_eq!(effects, 1);
        let result = rx.try_recv().unwrap();
        assert_eq!(result.request_id, "callback");
        assert_eq!(result.result.output.as_deref(), Some("ok"));
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn incomplete_duplicate_and_late_drafts_never_execute() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for events in [
            vec![start("a"), delta("a", "{}"), end("a")],
            vec![start("a"), delta("a", "{}"), end("a"), start("b"), finish()],
            vec![start("a"), delta("a", "{}"), end("a"), start("a"), finish()],
            vec![finish(), start("a"), delta("a", "{}"), end("a")],
            vec![start("a"), delta("a", "{}"), finish(), end("a")],
            vec![
                start("a"),
                delta("a", "{}"),
                end("a"),
                StreamEvent::MessageEnd {
                    stop_reason: Some("cancelled".into()),
                },
            ],
        ] {
            let (_, result, effects) = run(streaming, events, None, false).await;
            assert!(format!("{:#}", result.unwrap_err()).contains(INFERENCE_NO_REPLAY));
            assert_eq!(effects, 0);
        }
        let (agent, result, effects) = run(
            streaming,
            vec![
                start("a"),
                delta("a", "{}"),
                end("a"),
                start("b"),
                StreamEvent::MessageEnd {
                    stop_reason: Some("max_tokens".into()),
                },
            ],
            None,
            false,
        )
        .await;
        result.unwrap();
        assert_eq!(effects, 0);
        assert!(
            !agent
                .session
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
        );
    }
}
