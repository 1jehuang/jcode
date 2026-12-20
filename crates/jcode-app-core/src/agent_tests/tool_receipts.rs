use super::*;
use crate::network_retry::INFERENCE_NO_REPLAY;
use crate::provider::{NativeToolResult, NativeToolResultSender};

#[tokio::test]
async fn lost_worker_receipt_stops_before_siblings_and_preserves_uncertainty() {
    use crate::tool::remote_exec;
    use tokio::io::{AsyncBufReadExt, BufReader, duplex, split};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for (streaming, callback) in [(false, false), (true, false), (false, true), (true, true)] {
        let (sender, mut replies) = tokio_mpsc::channel(2);
        let (mut agent, tx, log) = setup_with(Some(sender), callback).await;
        agent
            .registry
            .register("write".into(), Arc::new(CaptureTool(log.clone())))
            .await;
        let session = agent.session.id.clone();
        let (local, remote) = duplex(8192);
        let (reader, writer) = split(local);
        remote_exec::attach_session_worker_stream(&session, reader, writer, None).await;
        let peer = tokio::spawn(async move {
            let mut line = String::new();
            BufReader::new(remote).read_line(&mut line).await.unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(frame["type"], "call");
            assert_eq!(frame["tool_call_id"], "remote");
            // The write may have committed; the peer closes before any reply.
        });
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
        tokio::time::timeout(Duration::from_secs(2), peer)
            .await
            .unwrap()
            .unwrap();
        remote_exec::unregister_session_worker(&session).await;
        let error = result.unwrap_err();
        assert!(error.is::<remote_exec::UnknownToolOutcome>(), "{error:#}");
        assert!(
            replies.try_recv().is_err(),
            "uncertainty is not a provider receipt"
        );
        assert!(crate::network_retry::classify_network_interruption(error.as_ref()).is_none());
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
            assert!(
                results
                    .iter()
                    .any(|&(id, content)| id == "sibling" && content.contains("missing"))
            );
        }
        assert!(
            !saved
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|block| matches!(block, ContentBlock::Text { text, .. } if text == "done"))
        );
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
            assert!(format!("{:#}", result.unwrap_err()).contains(INFERENCE_NO_REPLAY));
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
