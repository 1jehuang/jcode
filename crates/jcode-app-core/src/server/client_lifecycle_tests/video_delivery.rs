use super::*;
use crate::session::{RenderedImageAnchor, RenderedImageSource};
use base64::{Engine as _, engine::general_purpose::STANDARD};

const MP4: &str = "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy";
const WEBM: &str = "GkXfow==";

#[derive(Clone)]
struct ReadClip;

#[async_trait]
impl Provider for ReadClip {
    fn name(&self) -> &str {
        "read-video-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn supports_video_input(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let videos: Vec<_> = messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| {
                if let ContentBlock::Video { data, .. } = b {
                    Some(data.as_str())
                } else {
                    None
                }
            })
            .collect();
        let has_receipt = messages.iter().flat_map(|m| m.content.iter()).any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "clip")
        });
        let events = if !has_receipt {
            assert_eq!(videos, [WEBM]);
            vec![
                StreamEvent::ToolUseStart {
                    id: "clip".into(),
                    name: "read".into(),
                },
                StreamEvent::ToolInputDelta(
                    json!({"file_path":"demo.mp4","intent":"Check clip"}).to_string(),
                ),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        } else {
            assert_eq!(
                videos,
                [WEBM, MP4],
                "model gets original prompt and tool video blocks"
            );
            vec![
                StreamEvent::TextDelta("checked".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn video_delivery_is_scoped_to_the_opted_in_socket_live_and_on_replay() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = jcode_env::EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", home._runtime.path());
    std::fs::write(
        home._home.path().join("demo.mp4"),
        STANDARD.decode(MP4).unwrap(),
    )
    .unwrap();
    let sessions = SessionAgents::default();
    let connect = daemon_connections_with_state(
        ReadClip,
        sessions.clone(),
        Default::default(),
        Default::default(),
    );
    let (phone, mut rx, mut tx) = connect();
    send(
        &mut tx,
        json!({
            "type":"subscribe", "id":1, "working_dir":home._home.path(),
            "supports_turn_identity":true,
            "client_name":"jcode-ios/0.1.0/video_attachments_v1/inline_html_v1"
        }),
    )
    .await;
    let sid = receive_session_id(&mut rx).await;
    let (terminal, mut legacy_rx, mut legacy_tx) = connect();
    send(
        &mut legacy_tx,
        json!({"type":"subscribe", "id":1, "target_session_id":sid}),
    )
    .await;
    while !matches!(receive(&mut legacy_rx).await, ServerEvent::Done { id: 1 }) {}
    send(
        &mut tx,
        json!({"type":"message", "id":2,"content":"compare", "images":[["video/webm",WEBM]]}),
    )
    .await;
    let agent = sessions.read().await[&sid].clone();
    for (reader, writer, mobile) in [
        (&mut rx, &mut tx, true),
        (&mut legacy_rx, &mut legacy_tx, false),
    ] {
        let mut live = Vec::new();
        loop {
            match turn_payload(receive(reader).await) {
                ServerEvent::SidePaneImages { images, .. } => live.extend(images),
                ServerEvent::Done { id: 2 } => break,
                ServerEvent::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(live.len(), usize::from(mobile));
        if mobile {
            assert_eq!(live[0].data, MP4);
            assert_eq!(live[0].label.as_deref(), Some("demo.mp4"));
            assert_eq!(
                live[0].anchor,
                Some(RenderedImageAnchor::ToolCall { id: "clip".into() })
            );
            assert_eq!(live[0].history_message_index, None);
        }
        for busy in [false, true] {
            // Force the persisted snapshot path without running another turn.
            let _busy = if busy { Some(agent.lock().await) } else { None };
            send(writer, json!({"type":"get_history", "id":3})).await;
            loop {
                if let ServerEvent::History {
                    id: 3,
                    messages,
                    images,
                    ..
                } = receive(reader).await
                {
                    let tool = messages
                        .iter()
                        .position(|m| m.content == "Video: demo.mp4 (video/mp4)")
                        .unwrap();
                    assert_eq!(images.len(), if mobile { 2 } else { 0 });
                    if mobile {
                        assert_eq!(images[0].data, WEBM);
                        assert_eq!(images[0].source, RenderedImageSource::UserInput);
                        assert_eq!(
                            images[0].anchor,
                            Some(RenderedImageAnchor::UserPrompt { ordinal: 0 })
                        );
                        let mut expected = live[0].clone();
                        expected.history_message_index = Some(tool + 1);
                        assert_eq!(images[1], expected);
                    }
                    break;
                }
            }
        }
    }
    drop((rx, tx, legacy_rx, legacy_tx));
    phone.await.unwrap().unwrap();
    terminal.await.unwrap().unwrap();
}
