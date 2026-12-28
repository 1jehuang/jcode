use super::*;

#[test]
fn generated_images_are_bounded_private_thumbnails() {
    use base64::Engine;
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = TestEnv::set(&[("JCODE_HOME", home.path().as_os_str())]);
    let root = home.path().join("generated-images");
    std::fs::create_dir(&root).unwrap();
    let image_path = root.join("generated.png");
    image::RgbImage::from_pixel(1500, 1200, image::Rgb([30, 80, 200]))
        .save(&image_path)
        .unwrap();
    let markdown = format!("![Generated image]({})", image_path.display());
    let images = generated_images(&format!("{markdown}\n{markdown}"));
    assert_eq!(
        images.len(),
        1,
        "duplicate references must not duplicate bytes"
    );
    assert_eq!(images[0].media_type, "image/jpeg");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&images[0].data)
        .unwrap();
    assert!(bytes.len() <= 256 * 1024);
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert!(decoded.width() <= 1024 && decoded.height() <= 1024);
    let outside = home.path().join("private.png");
    std::fs::copy(&image_path, &outside).unwrap();
    assert!(generated_images(&format!("![private]({})", outside.display())).is_empty());
    assert!(generated_images(&format!("![private]({}/../private.png)", root.display())).is_empty());
    #[cfg(unix)]
    {
        let link = root.join("escape.png");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(generated_images(&format!("![escape]({})", link.display())).is_empty());
    }
    assert!(generated_images(&format!("[not an image]({})", image_path.display())).is_empty());
    let mut session = Session::create_with_id("generated-test".into(), None, None);
    session.add_message(Role::User, vec![text_block(markdown.clone())]);
    session.add_message(Role::Assistant, vec![text_block(markdown.clone())]);
    session.add_message(
        Role::Assistant,
        vec![text_block(markdown), mp4(1024 * 1024), mp4(32)],
    );
    let messages = wire_messages(&session, 0);
    assert!(messages[0].images.is_empty());
    assert_eq!(messages[1].images.len(), 1);
    assert_eq!(messages[2].images.len(), 2);
    assert_eq!(messages[2].images[0].media_type, "video/mp4");
    assert_eq!(messages[2].images[1], messages[1].images[0]);
}

fn video(media_type: &str, bytes: &[u8]) -> ContentBlock {
    use base64::Engine;
    ContentBlock::Video {
        media_type: media_type.into(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

fn mp4(len: usize) -> ContentBlock {
    let mut bytes = vec![0; len];
    bytes[4..8].copy_from_slice(b"ftyp");
    video("video/mp4", &bytes)
}

#[test]
fn videos_respect_visibility_validation_and_photo_slots() {
    let mut session = Session::create_with_id("video-visibility".into(), None, None);
    session.add_message(
        Role::User,
        vec![mp4(32), text_block(" <system-reminder>hidden".into())],
    );
    session.add_message(Role::User, vec![mp4(32)]);
    session.messages[1].display_role = Some(crate::session::StoredDisplayRole::System);
    session.add_message(
        Role::User,
        vec![
            video("video/webm", b"\0\0\0\x08ftyp"),
            video("video/3gpp", b"\0\0\0\x08ftyp"),
            ContentBlock::Video {
                media_type: "video/mp4".into(),
                data: "not base64".into(),
            },
            mp4(1024 * 1024 + 1),
        ],
    );
    session.add_message(
        Role::User,
        vec![
            mp4(1024 * 1024),
            mp4(24),
            attachment_block(),
            video("video/mov", b"\0\0\0\x08moov"),
            mp4(33),
            mp4(42),
        ],
    );
    let messages = wire_messages(&session, 0);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].seq, 1);
    assert!(messages[0].images.is_empty());
    assert!(messages[1].images.is_empty());
    assert_eq!(messages[1].text.matches("[Video]").count(), 4);
    assert_eq!(
        messages[2]
            .images
            .iter()
            .map(|i| i.media_type.as_str())
            .collect::<Vec<_>>(),
        ["video/mp4", "image/jpeg", "video/quicktime", "video/mp4"]
    );
}

#[test]
fn video_limit_counts_padding_combined_bytes_and_escaped_tool_prose() {
    let mut session = Session::create_with_id("video-budgets".into(), None, None);
    let limit = 1024 * 1024;
    session.add_message(Role::User, vec![mp4(limit)]);
    // All three lengths have the same encoded size. Count padding exactly.
    session.add_message(Role::User, vec![mp4(limit - 10), mp4(12), mp4(11), mp4(10)]);
    session.add_message(
        Role::Assistant,
        vec![
            text_block("\0".repeat(50_000)),
            ContentBlock::ToolUse {
                id: "test".into(),
                name: "read".into(),
                input: serde_json::json!({}),
                thought_signature: None,
            },
            mp4(limit),
            mp4(64),
        ],
    );
    let messages = wire_messages(&session, 0);
    assert_eq!(messages[0].images.len(), 1);
    assert_eq!(messages[1].images.len(), 2);
    assert!(messages[1].images[1].data.ends_with("=="));
    assert_eq!(messages[2].images.len(), 1);
    assert_eq!(messages[2].images[0].data.len(), 88);
    assert!(
        messages
            .iter()
            .all(|m| serialized_byte_len(m).unwrap() < 1800 * 1024)
    );
}

#[test]
fn gif_and_webp_attachments_are_decoded_into_bounded_wire_thumbnails() {
    use base64::Engine;
    for (format, media_type) in [
        (image::ImageFormat::Gif, "image/gif"),
        (image::ImageFormat::WebP, "image/webp"),
    ] {
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1400, 1100, image::Rgba([10, 80, 170, 255]))
            .write_to(&mut encoded, format)
            .unwrap();
        let encoded = encoded.into_inner();
        assert_eq!(image::guess_format(&encoded).unwrap(), format);
        let mut session = Session::create_with_id("encoded-attachments-test".into(), None, None);
        session.add_message(
            Role::User,
            vec![ContentBlock::Image {
                media_type: media_type.into(),
                data: base64::engine::general_purpose::STANDARD.encode(encoded),
            }],
        );
        let messages = wire_messages(&session, 0);
        assert_eq!(messages.len(), 1, "{media_type} image-only row disappeared");
        assert_eq!(messages[0].images.len(), 1, "{media_type} was discarded");
        let thumbnail = &messages[0].images[0];
        assert_eq!(thumbnail.media_type, "image/jpeg");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&thumbnail.data)
            .unwrap();
        assert!(bytes.len() <= 256 * 1024);
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::Jpeg
        );
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1024, 805));
    }
}
