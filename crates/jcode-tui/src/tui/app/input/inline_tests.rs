#[test]
fn ssh_clipboard_image_bytes_work_without_local_file_or_url_fetch() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_clipboard_image_bytes_work_without_local_file_or_url_fetch",
    ) {
        return;
    }
    let content = super::read_clipboard_for_paste_with(
        &super::ClipboardPasteKind::Smart,
        || None,
        || Some(("image/png".to_string(), "aW1hZ2U=".to_string())),
        |_| panic!("clipboard image bytes must not fetch a URL"),
        Vec::new,
    );
    assert!(matches!(
        content,
        super::ClipboardPasteContent::Image { .. }
    ));
    assert!(super::download_image_url_content("http://127.0.0.1/secret.png").is_none());
    let content = super::read_clipboard_for_paste_with(
        &super::ClipboardPasteKind::Smart,
        || Some("http://127.0.0.1/secret.png".to_string()),
        || panic!("text must stay text"),
        super::download_image_url_content,
        Vec::new,
    );
    assert!(matches!(content, super::ClipboardPasteContent::Text(_)));
}

use super::{
    App, ClipboardPasteCompleted, ClipboardPasteContent, ClipboardPasteKind, DroppedFiles,
    is_clipboard_paste_shortcut, parse_dropped_paths, preferred_wayland_text_type,
    read_clipboard_for_paste_with, shifted_printable_fallback, text_input_for_key,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::event::{KeyCode, KeyModifiers};

/// Drop parsing is disabled under SSH. Other tests set `JCODE_SSH_REMOTE`
/// in-process while holding the env lock, so hold it too and run local.
pub(super) fn with_local_env<T>(f: impl FnOnce() -> T) -> T {
    let _guard = crate::storage::lock_test_env();
    let previous = jcode_env::var_os("JCODE_SSH_REMOTE");
    crate::env::remove_var("JCODE_SSH_REMOTE");
    let result = f();
    if let Some(previous) = previous {
        crate::env::set_var("JCODE_SSH_REMOTE", previous);
    }
    result
}

#[test]
fn dropped_paths_accept_quotes_shell_escapes_and_file_urls() {
    with_local_env(|| {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first image.png");
        let second = dir.path().join("second.jpg");
        std::fs::write(&first, b"png").unwrap();
        std::fs::write(&second, b"jpeg").unwrap();

        let quoted = parse_dropped_paths(&format!("'{}'", first.display())).unwrap();
        assert_eq!(quoted, vec![first.clone()]);
        let escaped =
            parse_dropped_paths(&first.display().to_string().replace(' ', "\\ ")).unwrap();
        assert_eq!(escaped, vec![first.clone()]);
        let url = url::Url::from_file_path(&second).unwrap();
        assert_eq!(parse_dropped_paths(url.as_str()).unwrap(), vec![second]);
    });
}

#[test]
fn dropped_images_load_all_supported_files_and_reject_mixed_text() {
    with_local_env(|| {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        let jpeg = dir.path().join("b.jpeg");
        let png_bytes = super::tiny_png_bytes_for_test();
        let mut jpeg_bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(1, 1, image::Rgb([4, 5, 6])))
            .write_to(&mut jpeg_bytes, image::ImageFormat::Jpeg)
            .unwrap();
        let jpeg_bytes = jpeg_bytes.into_inner();
        std::fs::write(&png, &png_bytes).unwrap();
        std::fs::write(&jpeg, &jpeg_bytes).unwrap();

        let drop =
            DroppedFiles::parse(&format!("'{}' '{}'", png.display(), jpeg.display()), 0).unwrap();
        assert_eq!(
            drop.attachments[0],
            ("image/png".to_string(), STANDARD.encode(png_bytes))
        );
        assert_eq!(
            drop.attachments[1],
            ("image/jpeg".to_string(), STANDARD.encode(jpeg_bytes))
        );
        assert!(DroppedFiles::parse("ordinary pasted text", 0).is_none());
    });
}

/// #1712: a dropped BMP is attached as PNG, never `image/bmp`, and a file
/// that is not really an image is not attached at all.
#[test]
fn dropped_bmp_is_converted_and_fake_image_is_rejected() {
    with_local_env(|| {
        let dir = tempfile::tempdir().unwrap();
        let bmp = dir.path().join("pic.bmp");
        let mut bmp_bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([7, 8, 9])))
            .write_to(&mut bmp_bytes, image::ImageFormat::Bmp)
            .unwrap();
        std::fs::write(&bmp, bmp_bytes.into_inner()).unwrap();
        let drop = DroppedFiles::parse(&bmp.display().to_string(), 0).unwrap();
        assert_eq!(drop.attachments[0].0, "image/png");
        assert!(
            STANDARD
                .decode(&drop.attachments[0].1)
                .unwrap()
                .starts_with(b"\x89PNG")
        );

        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"png bytes").unwrap();
        assert!(
            DroppedFiles::parse(&fake.display().to_string(), 0)
                .unwrap()
                .attachments
                .is_empty()
        );
    });
}

fn clipboard_text(app: &App, text: &str) -> ClipboardPasteCompleted {
    ClipboardPasteCompleted {
        session_id: super::active_clipboard_session_id(app),
        kind: ClipboardPasteKind::Smart,
        content: ClipboardPasteContent::Text(text.into()),
    }
}

#[test]
fn clipboard_text_before_remote_attach_is_client_specific() {
    let _guard = crate::storage::lock_test_env();
    let mut app = App::new_for_remote(None);
    let other = App::new_for_remote(None);

    app.set_status_notice(super::READING_CLIPBOARD);
    assert!(!app.handle_clipboard_paste_completed(clipboard_text(&other, "other client")));
    assert!(app.input.is_empty());
    assert!(app.status_notice.is_some());
    assert!(app.handle_clipboard_paste_completed(clipboard_text(&app, "own text")));
    assert_eq!(app.input, "own text");
    assert!(app.status_notice.is_none());

    let pending = clipboard_text(&app, " more");
    app.set_status_notice("Newer notice");
    assert!(app.handle_clipboard_paste_completed(pending));
    assert_eq!(app.status_notice.unwrap().0, "Newer notice");
}

#[test]
fn clipboard_png_before_remote_attach_adds_an_image() {
    let _guard = crate::storage::lock_test_env();
    let mut app = App::new_for_remote(None);
    let png = STANDARD.encode(super::tiny_png_bytes_for_test());
    let result = ClipboardPasteCompleted {
        session_id: super::active_clipboard_session_id(&app),
        kind: ClipboardPasteKind::Smart,
        content: ClipboardPasteContent::Image {
            media_type: "image/png".into(),
            base64_data: png.clone(),
        },
    };

    assert!(app.handle_clipboard_paste_completed(result));
    assert_eq!(app.input, "[image 1]");
    assert_eq!(app.pending_images, [("image/png".to_string(), png)]);
}

#[test]
fn clipboard_paste_survives_remote_attach_but_not_a_session_switch() {
    use crate::protocol::ServerEvent;
    use crate::tui::backend::ReplayRemoteState;

    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "clipboard_paste_survives_remote_attach_but_not_a_session_switch",
    ) {
        return;
    }
    let mut app = App::new_for_remote(None);
    let mut remote = ReplayRemoteState::default();
    let session = |id: &str| ServerEvent::SessionId {
        session_id: id.into(),
    };
    let late = clipboard_text(&app, "late paste");
    let stale = clipboard_text(&app, "before attach");

    app.handle_server_event(session("first"), &mut remote);
    assert!(app.handle_clipboard_paste_completed(late));
    assert_eq!(app.input, "late paste");

    let attached = clipboard_text(&app, "from first session");
    app.handle_server_event(session("second"), &mut remote);
    assert!(!app.handle_clipboard_paste_completed(stale));
    assert!(!app.handle_clipboard_paste_completed(attached));
    assert_eq!(app.input, "late paste");
}

#[test]
fn smart_paste_prefers_normal_text_when_clipboard_has_text() {
    let content = read_clipboard_for_paste_with(
        &ClipboardPasteKind::Smart,
        || Some("plain text".to_string()),
        || panic!("ordinary text must not probe images"),
        |_| panic!("ordinary text must not fetch images"),
        || panic!("ordinary text must not inspect copied files"),
    );

    match content {
        ClipboardPasteContent::Text(text) => assert_eq!(text, "plain text"),
        other => panic!("expected text paste, got {other:?}"),
    }
}

#[test]
fn smart_paste_uses_image_only_when_no_text_is_available() {
    let content = read_clipboard_for_paste_with(
        &ClipboardPasteKind::Smart,
        || None,
        || Some(("image/png".to_string(), "base64".to_string())),
        |_| None,
        Vec::new,
    );

    match content {
        ClipboardPasteContent::Image {
            media_type,
            base64_data,
        } => {
            assert_eq!(media_type, "image/png");
            assert_eq!(base64_data, "base64");
        }
        other => panic!("expected image paste, got {other:?}"),
    }
}

#[test]
fn smart_paste_empty_clipboard_stays_empty_not_dictation() {
    let content = read_clipboard_for_paste_with(
        &ClipboardPasteKind::Smart,
        || None,
        || None,
        |_| None,
        Vec::new,
    );

    assert!(
        matches!(content, ClipboardPasteContent::Empty),
        "expected empty paste, got {content:?}"
    );
}

#[test]
fn smart_paste_uses_image_when_text_target_is_blank() {
    // Image-only clipboards can advertise an empty text target; the image
    // must still be pasted instead of producing a silent empty text paste.
    let content = read_clipboard_for_paste_with(
        &ClipboardPasteKind::Smart,
        || Some("   ".to_string()),
        || Some(("image/png".to_string(), "base64".to_string())),
        |_| None,
        Vec::new,
    );

    match content {
        ClipboardPasteContent::Image {
            media_type,
            base64_data,
        } => {
            assert_eq!(media_type, "image/png");
            assert_eq!(base64_data, "base64");
        }
        other => panic!("expected image paste, got {other:?}"),
    }
}

#[test]
fn paste_shortcut_accepts_control_alt_command_and_meta_v() {
    for modifiers in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SUPER,
        KeyModifiers::META,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ] {
        assert!(
            is_clipboard_paste_shortcut(KeyCode::Char('v'), modifiers),
            "{modifiers:?}+v should paste clipboard contents"
        );
        assert!(
            is_clipboard_paste_shortcut(KeyCode::Char('V'), modifiers),
            "{modifiers:?}+V should paste clipboard contents"
        );
    }

    assert!(!is_clipboard_paste_shortcut(
        KeyCode::Char('v'),
        KeyModifiers::empty()
    ));
}

#[test]
fn wayland_text_type_prefers_utf8_plain_text() {
    let types = "text/plain\ntext/plain;charset=utf-8\nTEXT\nSTRING\nUTF8_STRING\n";

    assert_eq!(
        preferred_wayland_text_type(types),
        Some("text/plain;charset=utf-8")
    );
}

#[test]
fn shifted_printable_fallback_uppercases_ascii_letters() {
    assert_eq!(shifted_printable_fallback('a', KeyModifiers::SHIFT), 'A');
    assert_eq!(shifted_printable_fallback('z', KeyModifiers::SHIFT), 'Z');
}

#[test]
fn shifted_printable_fallback_preserves_terminal_translated_symbols() {
    assert_eq!(shifted_printable_fallback('/', KeyModifiers::SHIFT), '/');
    assert_eq!(shifted_printable_fallback('?', KeyModifiers::SHIFT), '?');
    assert_eq!(shifted_printable_fallback('(', KeyModifiers::SHIFT), '(');
    assert_eq!(shifted_printable_fallback('&', KeyModifiers::SHIFT), '&');
}

#[test]
fn shifted_printable_fallback_does_not_synthesize_us_symbol_layout() {
    assert_eq!(shifted_printable_fallback('7', KeyModifiers::SHIFT), '7');
    assert_eq!(shifted_printable_fallback('8', KeyModifiers::SHIFT), '8');
    assert_eq!(shifted_printable_fallback('=', KeyModifiers::SHIFT), '=');
}

#[test]
fn text_input_for_shifted_symbols_preserves_layout_translated_char() {
    for c in ['/', '?', '(', ')', '&', '=', '"'] {
        assert_eq!(
            text_input_for_key(KeyCode::Char(c), KeyModifiers::SHIFT),
            Some(c.to_string()),
            "shifted {c:?} should be treated as terminal/layout-translated text"
        );
    }
}

#[test]
fn text_input_for_altgr_symbols_preserves_layout_translated_char() {
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;

    for c in ['@', '{', '}', '\\', '€', 'ą'] {
        assert_eq!(
            text_input_for_key(KeyCode::Char(c), altgr),
            Some(c.to_string()),
            "AltGr-style {c:?} should be treated as terminal/layout-translated text"
        );
    }
}

#[test]
fn text_input_for_control_shortcut_letters_stays_non_text() {
    assert_eq!(
        text_input_for_key(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        ),
        None
    );
    assert_eq!(
        text_input_for_key(KeyCode::Char('@'), KeyModifiers::CONTROL),
        None
    );
}

#[test]
fn smart_paste_prefers_image_when_text_is_its_file_name() {
    for name in [
        "screenshot.png",
        "/Users/me/Desktop/photo.JPG",
        "file:///tmp/diagram.webp",
        "FILE:///tmp/Diagram.PNG",
        "'/tmp/with space.gif'",
    ] {
        let content = read_clipboard_for_paste_with(
            &ClipboardPasteKind::Smart,
            || Some(name.to_string()),
            || Some(("image/png".to_string(), "base64".to_string())),
            |_| None,
            Vec::new,
        );
        assert!(
            matches!(content, ClipboardPasteContent::Image { .. }),
            "{name}: {content:?}"
        );
    }
}
#[test]
fn smart_paste_file_names_without_native_image_remain_text() {
    for name in [
        "screenshot.png",
        "file:///tmp/missing.jpg",
        "/remote/image.webp",
    ] {
        let content = read_clipboard_for_paste_with(
            &ClipboardPasteKind::Smart,
            || Some(name.into()),
            || None,
            |_| panic!("local image references must not download"),
            Vec::new,
        );
        assert!(matches!(content, ClipboardPasteContent::Text(text) if text == name));
    }
}

#[test]
fn smart_paste_ambiguous_spaced_name_needs_a_file_reference() {
    let name = "Take a screenshot.png";
    let content = read_clipboard_for_paste_with(
        &ClipboardPasteKind::Smart,
        || Some(name.into()),
        || panic!("ordinary text must not probe images"),
        |_| None,
        Vec::new,
    );
    assert!(matches!(content, ClipboardPasteContent::Text(text) if text == name));
    let content = read_clipboard_for_paste_with(
        &ClipboardPasteKind::Smart,
        || Some(name.into()),
        || Some(("image/png".into(), "base64".into())),
        |_| None,
        || vec![std::path::PathBuf::from("/copied").join(name)],
    );
    assert!(matches!(content, ClipboardPasteContent::Image { .. }));
}

#[test]
fn smart_paste_existing_spaced_file_uses_injected_home_and_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(home.join("home image.png"), b"fixture").unwrap();
    std::fs::write(cwd.join("work image.png"), b"fixture").unwrap();
    let exists =
        |name: &str| super::names_existing_file(name, Some(home.clone()), Some(cwd.clone()));
    assert!(exists("~/home image.png"));
    assert!(exists("work image.png"));
    assert!(exists(home.join("home image.png").to_str().unwrap()));
    assert!(!exists("missing image.png"));
    assert!(!exists("~/missing image.png"));
    std::fs::create_dir(cwd.join("directory image.png")).unwrap();
    assert!(!exists("directory image.png"));
    assert!(!super::names_existing_file(
        "relative image.png",
        None,
        None
    ));
}

#[test]
fn smart_paste_image_references_exclude_urls_and_prose() {
    for text in [
        "https://example.invalid/image.png",
        "HTTP://example.invalid/image.jpg",
        "line one\nimage.png",
        "not an image.txt",
    ] {
        assert!(!super::text_names_an_image(text, || panic!(
            "not a local image reference"
        )));
    }
}

#[cfg(unix)]
#[test]
fn ssh_image_download_guard_prevents_starting_curl() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_image_download_guard_prevents_starting_curl",
    ) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let curl = dir.path().join("curl");
    let marker = dir.path().join("called");
    std::fs::write(
        &curl,
        b"#!/bin/sh\nprintf called > \"$JCODE_TEST_CURL_MARKER\"\nprintf '\\211PNG'\n",
    )
    .unwrap();
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o700)).unwrap();
    crate::env::set_var("PATH", dir.path());
    crate::env::set_var("JCODE_TEST_CURL_MARKER", &marker);
    assert!(super::super::download_image_url("http://127.0.0.1/private.png").is_none());
    assert!(
        !marker.exists(),
        "SSH image reads must not start a local fetch"
    );
}
