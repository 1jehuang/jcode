use super::*;
use crate::network_retry::INFERENCE_NO_REPLAY;
use crate::provider::{NativeToolResult, NativeToolResultSender};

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
