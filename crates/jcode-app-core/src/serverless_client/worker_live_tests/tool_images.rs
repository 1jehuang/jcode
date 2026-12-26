use super::*;
use crate::agent::Agent;
use crate::message::{ContentBlock, Role};
use crate::protocol::ServerEvent;
use crate::session::Session;
use crate::tool::Registry;
use base64::{Engine, engine::general_purpose::STANDARD};
use jcode_base::mobile_sync::wire_messages;
use jcode_session_types::{RenderedImageAnchor, RenderedImageSource};
use serde_json::json;

const CALL_ID: &str = "inspect-images-1";
// Synthetic PNGs from the TUI image_regions tests, with distinct aspect ratios.
const WIDE: &str = "iVBORw0KGgoAAAANSUhEUgAAACgAAAACCAIAAAClqwlqAAAAEklEQVR4nGMQUDAYEMQwUBYDACXEHgHR+y+wAAAAAElFTkSuQmCC";
const TALL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAADICAIAAABNp6ehAAAAGUlEQVR4nGMQUDAAIoZRapQapUapUYo+FAATfpYBTI1UPgAAAABJRU5ErkJggg==";
// Only the container signature is needed. Delivery must not invoke a decoder.
const MP4: &str = "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy";
type Files = &'static [(&'static str, &'static str)];

fn mime(path: &str) -> &'static str {
    match path.rsplit_once('.').unwrap().1 {
        "png" => "image/png",
        "mp4" => "video/mp4",
        _ => panic!("unexpected test file {path}"),
    }
}

#[derive(Clone)]
struct ImageModel {
    workspace: std::path::PathBuf,
    files: Files,
}

fn media(blocks: &[ContentBlock]) -> Vec<&str> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image { media_type, data } if media_type == "image/png" => {
                Some(data.as_str())
            }
            ContentBlock::Video { media_type, data } if media_type == "video/mp4" => {
                Some(data.as_str())
            }
            _ => None,
        })
        .collect()
}

#[async_trait::async_trait]
impl Provider for ImageModel {
    fn name(&self) -> &str {
        "image-test"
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
        let is_receipt = |block: &ContentBlock| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == CALL_ID);
        let receipt = messages.iter().find(|m| m.content.iter().any(is_receipt));
        let events = if let Some(receipt) = receipt {
            anyhow::ensure!(
                media(&receipt.content)
                    .into_iter()
                    .eq(self.files.iter().map(|&(_, data)| data)),
                "hosted model did not receive the requested images: {receipt:?}"
            );
            // There is no path to reopen when the outer agent saves the turn.
            for (path, _) in self.files {
                std::fs::remove_file(self.workspace.join(path))?;
            }
            vec![
                StreamEvent::TextDelta("inspected".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        } else {
            let (name, input) = if let [(path, _)] = self.files {
                (
                    "read",
                    json!({"file_path": path, "intent": "Inspect image"}),
                )
            } else {
                let calls: Vec<_> = self
                    .files
                    .iter()
                    .map(|(path, _)| {
                        json!({"tool": "read", "file_path": path, "intent": "Inspect image"})
                    })
                    .collect();
                (
                    "batch",
                    json!({"tool_calls": calls, "intent": "Inspect images"}),
                )
            };
            vec![
                StreamEvent::ToolUseStart {
                    id: CALL_ID.into(),
                    name: name.into(),
                },
                StreamEvent::ToolInputDelta(input.to_string()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn read_image_reaches_mobile_receipt_and_live_pane() -> Result<()> {
    check_images(&[("wide.png", WIDE)]).await
}

#[tokio::test]
async fn read_video_reaches_mobile_receipt_and_live_pane() -> Result<()> {
    check_images(&[("demo.mp4", MP4)]).await
}

#[tokio::test]
async fn batch_read_keeps_video_between_photos_on_mobile() -> Result<()> {
    check_images(&[("wide.png", WIDE), ("demo.mp4", MP4), ("tall.png", TALL)]).await
}

#[tokio::test]
async fn batch_read_images_reach_mobile_receipt_and_live_pane_in_call_order() -> Result<()> {
    check_images(&[("wide.png", WIDE), ("tall.png", TALL)]).await
}

#[tokio::test]
async fn queued_image_reaches_hosted_model_and_reloaded_local_session_once() -> Result<()> {
    use jcode_agent_runtime::{InterruptSignal, SoftInterruptSource};
    use tokio::sync::{mpsc, oneshot};

    const CAPTION: &str = "Is this cropped?";
    #[derive(Clone)]
    struct BusyModel(mpsc::UnboundedSender<(Vec<Message>, oneshot::Sender<()>)>);

    #[async_trait::async_trait]
    impl Provider for BusyModel {
        fn name(&self) -> &str {
            "queued-image-test"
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
            let (release, wait) = oneshot::channel();
            self.0.send((messages.to_vec(), release))?;
            wait.await?;
            Ok(Box::pin(futures::stream::iter([
                Ok(StreamEvent::TextDelta("done".into())),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                }),
            ])))
        }
    }

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let mut session = Session::create(None, None);
    session.working_dir = Some(workspace.path().display().to_string());
    let (calls, mut model) = mpsc::unbounded_channel();
    let (_gateway, provider, scoped) = live_worker(
        &session.id,
        storage.path(),
        workspace.path(),
        Arc::new(BusyModel(calls)),
    )
    .await?;
    let mut agent = Agent::new_with_session(provider, Registry::empty(), session, None);
    let control = crate::server::SessionControlHandle::cancel_only(
        agent.session_id(),
        agent.soft_interrupt_queue(),
        InterruptSignal::new(),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let phone = async {
        let (_, release) = model.recv().await.unwrap();
        // Keep the remote model busy until the hosted queue receives the image.
        let arrived = crate::wait_registry::user_input_arrived(&scoped);
        assert!(control.queue_soft_interrupt_with_id(
            CAPTION.into(),
            vec![("image/png".into(), WIDE.into())],
            false,
            SoftInterruptSource::User,
            Some("phone-1".into()),
        ));
        arrived.await;
        release.send(()).unwrap();
        // Both the immediate injection and a fresh hosted turn must see it once.
        for _ in 0..2 {
            let (messages, release) = model.recv().await.unwrap();
            assert!(messages.iter().flat_map(|m| media(&m.content)).eq([WIDE]));
            let blocks = messages.iter().flat_map(|m| m.content.iter());
            assert_eq!(
                blocks
                    .filter(
                        |b| matches!(b, ContentBlock::Text { text, .. } if text.contains(CAPTION))
                    )
                    .count(),
                1
            );
            release.send(()).unwrap();
        }
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::try_join!(phone, async {
            agent
                .run_once_streaming_mpsc("start", vec![], None, tx.clone())
                .await?;
            agent
                .run_once_streaming_mpsc("continue", vec![], None, tx)
                .await
        })
    })
    .await;
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    result??;
    assert_eq!(control.pending_soft_interrupt_count(), 0);
    let mut receipts = vec![];
    while let Ok(event) = rx.try_recv() {
        if let ServerEvent::SoftInterruptInjected {
            content,
            client_ids,
            point,
            ..
        } = event
        {
            receipts.push((content, client_ids, point));
        }
    }
    assert_eq!(
        receipts,
        [(CAPTION.into(), vec!["phone-1".into()], "remote".into())]
    );
    let saved = Session::load(agent.session_id())?;
    let mut captions = saved.messages.iter().filter(|m| {
        m.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { text, .. } if text == CAPTION))
    });
    let row = captions.next().context("missing saved caption")?;
    assert!(captions.next().is_none(), "duplicate saved caption");
    assert_eq!(row.role, Role::User);
    assert_eq!(row.display_role, None);
    assert_eq!(
        row.content.len(),
        2,
        "queued image missing from saved caption"
    );
    assert!(
        matches!(&row.content[0], ContentBlock::Image { media_type, data } if media_type == "image/png" && data == WIDE)
    );
    assert!(
        saved
            .messages
            .iter()
            .flat_map(|m| media(&m.content))
            .eq([WIDE])
    );
    Ok(())
}

async fn check_images(files: Files) -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    for (path, data) in files {
        std::fs::write(workspace.path().join(path), STANDARD.decode(data)?)?;
    }
    let mut session = Session::create(None, None);
    session.working_dir = Some(workspace.path().display().to_string());
    let model = Arc::new(ImageModel {
        workspace: workspace.path().into(),
        files,
    });
    let (_gateway, provider, scoped) =
        live_worker(&session.id, storage.path(), workspace.path(), model).await?;
    let mut agent = Agent::new_with_session(provider, Registry::empty(), session, None);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        agent.run_once_streaming_mpsc("Inspect images", Vec::new(), None, tx),
    )
    .await;
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    result??;
    assert!(
        files
            .iter()
            .all(|(path, _)| !workspace.path().join(path).exists())
    );

    let mut live = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let ServerEvent::SidePaneImages { session_id, images } = event {
            assert_eq!(session_id, agent.session_id());
            live.extend(images);
        }
    }
    let persisted = Session::load(agent.session_id())?;
    let wire = wire_messages(&persisted, 0);
    let receipt = wire
        .iter()
        .find(|m| m.tool_results.iter().any(|r| r.tool_use_id == CALL_ID))
        .context("missing mobile tool receipt")?;
    assert_eq!(receipt.role, "tool");
    assert_eq!(
        (receipt.images.len(), live.len()),
        (files.len(), files.len()),
        "(mobile, live) image counts for {CALL_ID}"
    );
    assert_eq!(
        media(&persisted.messages[receipt.seq].content),
        files.iter().map(|&(_, data)| data).collect::<Vec<_>>()
    );
    // Mobile re-encodes PNGs. Project each original separately to check the
    // order of the thumbnails without freezing the encoder's output bytes.
    let mut reference = Session::create(None, None);
    for &(path, data) in files {
        reference.add_message(
            Role::User,
            vec![ContentBlock::attachment(mime(path).into(), data.into())],
        );
    }
    let thumbnails: Vec<_> = wire_messages(&reference, 0)
        .into_iter()
        .flat_map(|m| m.images)
        .collect();
    assert_eq!(receipt.images, thumbnails, "mobile thumbnails out of order");
    let tool = if files.len() == 1 { "read" } else { "batch" };
    for (image, &(path, data)) in live.iter().zip(files) {
        assert_eq!(image.media_type, mime(path));
        assert_eq!(image.data, data);
        assert!(
            matches!(&image.anchor, Some(RenderedImageAnchor::ToolCall { id }) if id == CALL_ID)
        );
        assert!(
            matches!(&image.source, RenderedImageSource::ToolResult { tool_name } if tool_name == tool)
        );
    }
    Ok(())
}
