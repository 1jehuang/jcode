//! Regression tests for forwarding tool images to ACP clients (#2088).

use super::*;
use crate::session::{RenderedImage, RenderedImageAnchor, RenderedImageSource};

const PNG_B64: &str = "iVBORw0KGgo=";

fn read_image(tool_call_id: Option<&str>) -> RenderedImage {
    RenderedImage {
        media_type: "image/png".to_string(),
        data: PNG_B64.to_string(),
        label: Some("/tmp/example.png".to_string()),
        source: RenderedImageSource::ToolResult {
            tool_name: "read".to_string(),
        },
        anchor: tool_call_id.map(|id| RenderedImageAnchor::ToolCall { id: id.to_string() }),
        history_message_index: None,
    }
}

fn read_done(mapper: &mut EventMapper) {
    mapper.map_event(ServerEvent::ToolDone {
        id: "call_1".to_string(),
        name: "read".to_string(),
        output: "Image: /tmp/example.png (640x160)".to_string(),
        error: None,
    });
}

#[test]
fn read_png_image_is_forwarded_as_native_tool_call_content() {
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );
    read_done(&mut mapper);

    let updates = mapper.map_event(ServerEvent::SidePaneImages {
        session_id: "s1".to_string(),
        images: vec![read_image(Some("call_1"))],
    });

    assert_eq!(updates.len(), 1, "{updates:?}");
    let update = &updates[0];
    assert_eq!(update["sessionUpdate"], "tool_call_update");
    assert_eq!(update["toolCallId"], "call_1");
    let content = update["content"].as_array().expect("content collection");
    assert_eq!(content.len(), 2, "text must survive the replacement");
    assert_eq!(content[0]["content"]["type"], "text");
    assert_eq!(
        content[1]["content"],
        json!({"type": "image", "data": PNG_B64, "mimeType": "image/png"})
    );
}

#[test]
fn unanchored_tool_image_becomes_an_image_message_chunk() {
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );
    let updates = mapper.map_event(ServerEvent::SidePaneImages {
        session_id: "s1".to_string(),
        images: vec![read_image(None)],
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(updates[0]["content"]["type"], "image");
    assert_eq!(updates[0]["content"]["mimeType"], "image/png");
}

#[test]
fn other_session_and_user_input_images_are_not_forwarded() {
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );
    read_done(&mut mapper);
    assert!(
        mapper
            .map_event(ServerEvent::SidePaneImages {
                session_id: "other".to_string(),
                images: vec![read_image(Some("call_1"))],
            })
            .is_empty()
    );
    let mut prompt_image = read_image(None);
    prompt_image.source = RenderedImageSource::UserInput;
    assert!(
        mapper
            .map_event(ServerEvent::SidePaneImages {
                session_id: "s1".to_string(),
                images: vec![prompt_image],
            })
            .is_empty(),
        "client-sent prompt images must not be echoed back"
    );
}

#[test]
fn generated_image_keeps_its_text_and_gains_the_image() {
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );
    mapper.map_event(ServerEvent::GeneratedImage {
        id: "ig_1".to_string(),
        path: "/tmp/out.png".to_string(),
        metadata_path: None,
        output_format: "png".to_string(),
        revised_prompt: None,
    });
    let updates = mapper.map_event(ServerEvent::SidePaneImages {
        session_id: "s1".to_string(),
        images: vec![read_image(Some("ig_1"))],
    });
    let content = updates[0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert!(
        content[0]["content"]["text"]
            .as_str()
            .unwrap()
            .starts_with("Generated image: /tmp/out.png")
    );
    assert_eq!(content[1]["content"]["type"], "image");
}
