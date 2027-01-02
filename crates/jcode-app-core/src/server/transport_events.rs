use super::*;

/// The API bridge forwards Hello's slash-separated client capabilities on
/// Subscribe. Background SDK watchers inherit the name but display no media.
pub(super) fn video_attachments_advertised(name: &str) -> bool {
    name.split('/')
        .skip(1)
        .any(|part| part == "video_attachments_v1")
        && !name.split('/').any(|part| part == "global-events")
}

#[test]
fn video_attachments_require_an_exact_foreground_client_token() {
    for prefix in ["jcode-ios", "jcode-android", "jcode-cli"] {
        let name = format!("{prefix}/0.1.0/video_attachments_v1/inline_html_v1");
        assert!(video_attachments_advertised(&name));
        assert!(crate::tool::inline_html::advertised(Some(&name)));
    }
    for name in [
        "jcode-ios/0.1.0",
        "jcode-cli/0.1.0/inline_html_v1",
        "jcode-ios/0.1.0/video_attachments_v10",
        "jcode-ios/0.1.0/not_video_attachments_v1",
        "jcode-ios/0.1.0/video_attachments_v1/global-events",
    ] {
        assert!(!video_attachments_advertised(name));
    }
}

pub(super) fn event_for_transport(
    mut event: ServerEvent,
    supports_turn_identity: bool,
    supports_video_attachments: bool,
) -> Option<ServerEvent> {
    // Fanout has already separated subscribers, so filtering here cannot drop
    // a clip from the phone while protecting image-only peers on the same turn.
    let mut payload = &mut event;
    while let ServerEvent::TurnEvent { event, .. } = payload {
        payload = event;
    }
    if let ServerEvent::SidePaneImages { images, .. } = payload {
        if !supports_video_attachments {
            images.retain(|image| !image.media_type.starts_with("video/"));
        }
        if images.is_empty() {
            return None;
        }
    }
    if supports_turn_identity {
        return Some(event);
    }
    loop {
        event = match event {
            ServerEvent::TurnEvent { event, .. } => *event,
            ServerEvent::TurnStarted { .. } | ServerEvent::TurnState { .. } => return None,
            event => return Some(event),
        };
    }
}

#[test]
fn video_delivery_preserves_wrapped_photos_for_image_only_peers() -> Result<()> {
    let item = |kind: &str| crate::session::RenderedImage {
        media_type: kind.into(),
        data: "data".into(),
        label: None,
        source: crate::session::RenderedImageSource::UserInput,
        anchor: None,
        history_message_index: None,
    };
    let wrapped = ServerEvent::TurnEvent {
        identity: crate::protocol::TurnIdentity {
            runtime_generation: "gen".into(),
            turn_id: 2,
        },
        event: Box::new(ServerEvent::SidePaneImages {
            session_id: "shared".into(),
            images: vec![item("video/mp4"), item("image/png")],
        }),
        usage_recovery: None,
    };
    let Some(ServerEvent::TurnEvent { event, .. }) = event_for_transport(wrapped, true, false)
    else {
        anyhow::bail!("missing turn wrapper");
    };
    assert!(
        matches!(*event, ServerEvent::SidePaneImages { images, .. } if images == [item("image/png")])
    );
    Ok(())
}
