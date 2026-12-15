use super::*;
use crate::message::ContentBlock;
use crate::tui::TuiState;
use crate::tui::app::{FallbackResendPayload, tests::create_test_app};
use crate::tui::backend::RemoteConnection;
use inline_tests::with_local_env;

const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\0\0isommp42";

fn clip() -> (String, String) {
    (
        "video/mp4".into(),
        base64::engine::general_purpose::STANDARD.encode(MP4),
    )
}

fn fixtures() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("screen recording.MP4");
    let image = dir.path().join("still.png");
    std::fs::write(&video, MP4).unwrap();
    std::fs::write(&image, tiny_png_bytes_for_test()).unwrap();
    (dir, video, image)
}

fn paste_clipboard_path(app: &mut App, path: &std::path::Path) {
    assert!(
        app.handle_clipboard_paste_completed(ClipboardPasteCompleted {
            session_id: active_clipboard_session_id(app),
            kind: ClipboardPasteKind::Smart,
            content: ClipboardPasteContent::Text(
                url::Url::from_file_path(path).unwrap().to_string()
            ),
        })
    );
}

#[test]
fn video_drop_submits_local_mixed_blocks_without_inline_video() {
    with_local_env(|| {
        let mut app = create_test_app();
        let (dir, video, image) = fixtures();
        let file = dir.path().join("notes here.txt");
        std::fs::write(&file, b"notes").unwrap();
        app.handle_paste(format!(
            "'{}' '{}' '{}'",
            image.display(),
            video.display(),
            file.display()
        ));
        let text = format!("[image 1] [video 2] \"{}\"", file.display());
        assert_eq!(app.input, text);
        assert_eq!(app.pending_images[1], clip());
        assert!(app.input_has_attachment("video", 2));
        assert!(!app.input_image_attached(2));
        assert!(app.status_notice().unwrap().contains("1 video"));
        app.submit_input();
        let blocks = &app.session.messages.last().unwrap().content;
        assert!(matches!(blocks.as_slice(), [
            ContentBlock::Image { .. },
            ContentBlock::Video { media_type, data },
            ContentBlock::Text { text: prompt, .. }
        ] if media_type == "video/mp4" && data == &clip().1 && prompt == &text));
        assert_eq!(app.side_pane_images().len(), 1);
        assert_eq!(app.side_pane_images()[0].media_type, "image/png");
    });
}

#[test]
fn video_clipboard_path_can_be_removed_and_restored() {
    with_local_env(|| {
        let mut app = create_test_app();
        let (_dir, video, _) = fixtures();
        assert_eq!(
            preferred_wayland_text_type("text/uri-list\n"),
            Some("text/uri-list")
        );
        app.set_input_for_test("watch ");
        paste_clipboard_path(&mut app, &video);
        assert_eq!(app.input, "watch [video 1]");
        app.handle_key(KeyCode::Backspace, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(
            app.status_notice().unwrap(),
            "Detached 1 video · 0 attached"
        );
        assert!(!app.input_has_attachment("video", 1));
        app.undo_input_change();
        assert_eq!(app.pending_images, [clip()]);
        app.set_input_for_test("watch [image 1]");
        app.sync_model_picker_preview_from_input();
        assert!(take_prepared_input(&mut app).images.is_empty());
    });
}

#[test]
fn video_stash_never_attaches_to_another_prompt() {
    let mut app = create_test_app();
    app.pending_images.push(clip());
    app.set_input_for_test("watch [video 1]");
    app.toggle_input_stash();
    app.set_input_for_test("unrelated");
    assert!(take_prepared_input(&mut app).images.is_empty());
    app.toggle_input_stash();
    assert_eq!(app.input, "watch [video 1]");
    assert_eq!(take_prepared_input(&mut app).images, [clip()]);
}

#[test]
fn video_key_stream_and_queue_recall_compact_removed_slots() {
    with_local_env(|| {
        let mut app = create_test_app();
        let (_dir, video, image) = fixtures();
        let paths = format!("'{}' '{}'", image.display(), video.display());
        for ch in paths.chars() {
            handle_text_input(&mut app, &ch.to_string());
        }
        assert_eq!(app.input, "[image 1] [video 2]");
        app.set_input_for_test("[video 2]");
        app.sync_model_picker_preview_from_input();
        queue_message(&mut app);
        app.handle_paste(paths);
        queue_message(&mut app);
        assert!(retrieve_pending_message_for_edit(&mut app));
        assert_eq!(app.input, "[video 1]\n\n[image 2] [video 3]");
        app.sync_model_picker_preview_from_input();
        assert_eq!(app.pending_images[0], clip());
        assert_eq!(app.pending_images[1].0, "image/png");
        assert_eq!(app.pending_images[2], clip());
    });
}

#[test]
fn video_clipboard_and_drop_are_text_only_over_ssh() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "video_clipboard_and_drop_are_text_only_over_ssh",
    ) {
        return;
    }
    let mut app = create_test_app();
    let (_dir, video, _) = fixtures();
    app.handle_paste(video.display().to_string());
    assert!(!promote_dropped_images(&mut app));
    assert_eq!(app.input, video.display().to_string());
    app.set_input_for_test("");
    paste_clipboard_path(&mut app, &video);
    assert!(app.input.starts_with("file://"));
    assert!(take_prepared_input(&mut app).images.is_empty());
}

#[test]
fn invalid_and_oversize_video_paths_are_not_attached() {
    with_local_env(|| {
        let mut app = create_test_app();
        let (_dir, video, _) = fixtures();
        std::fs::write(&video, b"not an MP4").unwrap();
        for expected in ["Invalid video", "16 MiB"] {
            app.set_input_for_test("");
            app.handle_paste(video.display().to_string());
            assert_eq!(app.input, video.display().to_string());
            assert!(app.status_notice().unwrap().contains(expected));
            assert!(app.pending_images.is_empty());
            std::fs::File::create(&video)
                .unwrap()
                .set_len(crate::message::video::MAX_BYTES as u64 + 1)
                .unwrap();
        }
    });
}

#[test]
fn video_remote_enter_queue_and_fork_keep_the_wire_payload() {
    with_local_env(|| {
        let (_dir, video, _) = fixtures();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (prefix, busy, modifiers) in [
            ("", false, KeyModifiers::NONE),
            ("", true, KeyModifiers::CONTROL),
            ("/fork ", false, KeyModifiers::NONE),
            ("/btw ", true, KeyModifiers::CONTROL),
        ] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.is_processing = busy;
            let mut remote = RemoteConnection::dummy();
            remote.mark_history_loaded();
            if prefix.is_empty() {
                app.set_input_for_test(video.display().to_string());
            } else {
                app.set_input_for_test(prefix);
                app.handle_paste(video.display().to_string());
                paste_guard::expire_for_test();
            }
            rt.block_on(remote::handle_remote_key(
                &mut app,
                KeyCode::Enter,
                modifiers,
                &mut remote,
            ))
            .unwrap();
            if !prefix.is_empty() {
                if busy {
                    assert_eq!(app.queued_commands, ["/btw [video 1]"]);
                    app.is_processing = false;
                    rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
                }
                let split = app.pending_split_prompt.unwrap();
                assert_eq!(split.content, "[video 1]");
                assert_eq!(split.images, [clip()]);
            } else if busy {
                assert_eq!(app.queued_messages, ["[video 1]"]);
                assert_eq!(app.queued_images, [clip()]);
                assert!(app.queued_commands.is_empty());
            } else {
                assert!(app.side_pane_images().is_empty());
                let sent = app.rate_limit_pending_message.unwrap();
                assert_eq!(sent.content, "[video 1]");
                assert_eq!(sent.images, [clip()]);
            }
        }
    });
}

#[test]
fn video_queued_command_recall_after_reload_keeps_its_own_payloads() {
    with_local_env(|| {
        let mut app = create_test_app();
        app.is_processing = true;
        app.set_input_for_test("/fork [video 1]");
        app.pending_images.push(clip());
        assert!(try_queue_command(&mut app));
        assert!(app.pending_images.is_empty());
        let session_id = format!("video-command-reload-{}", std::process::id());
        app.save_input_for_reload(&session_id);
        let mut restored = App::new_for_remote(Some(session_id));
        assert!(retrieve_pending_message_for_edit(&mut restored));
        assert_eq!(restored.input, "/fork [video 1]");
        assert_eq!(restored.pending_images, [clip()]);
        assert!(restored.queued_command_attachments.is_empty());
    });
}

#[test]
fn video_file_first_drop_queues_as_prompt_not_command() {
    with_local_env(|| {
        let (dir, video, _) = fixtures();
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, b"example").unwrap();
        let mut app = create_test_app();
        app.is_processing = true;
        app.handle_paste(format!("'{}' '{}'", notes.display(), video.display()));
        handle_alternate_enter(&mut app);
        assert!(app.queued_commands.is_empty());
        assert_eq!(app.queued_images, [clip()]);
        assert!(app.queued_messages[0].ends_with("[video 1]"));
    });
}

#[test]
fn video_interleave_recall_and_reload_keep_mixed_payloads() {
    with_local_env(|| {
        for reload in [true, false] {
            let mut app = create_test_app();
            let image = ("image/png".to_string(), "still".to_string());
            app.track_pending_soft_interrupt_with_images(1, "[video 1]".into(), vec![clip()]);
            stage_local_interleave(&mut app, "[image 1]".into(), vec![image.clone()]);
            stage_queued_payload(&mut app, "later [video 1]".into(), vec![clip()]);
            if reload {
                let session_id = format!("video-queue-reload-{}", std::process::id());
                app.save_input_for_reload(&session_id);
                app = App::new_for_remote(Some(session_id));
            }
            assert!(retrieve_pending_message_for_edit(&mut app));
            if reload {
                assert_eq!(app.input, "[image 1]\n\n[video 2]\n\nlater [video 3]");
                assert_eq!(app.pending_images, [image, clip(), clip()]);
            } else {
                assert_eq!(app.input, "[video 1]\n\n[image 2]\n\nlater [video 3]");
                assert_eq!(app.pending_images, [clip(), image, clip()]);
            }
        }
    });
}

#[test]
fn video_failed_remote_send_restores_compact_slots_without_duplicate_markers() {
    with_local_env(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.pending_images = vec![("image/png".into(), "still".into()), clip()];
        app.set_input_for_test("watch [video 2]");
        app.sync_model_picker_preview_from_input();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = RemoteConnection::dummy();
        remote.mark_history_loaded();
        drop(remote.take_dummy_peer());
        rt.block_on(remote::handle_remote_key(
            &mut app,
            KeyCode::Enter,
            KeyModifiers::NONE,
            &mut remote,
        ))
        .unwrap();
        assert_eq!(app.input, "watch [video 1]");
        app.sync_model_picker_preview_from_input();
        assert_eq!(app.pending_images, [clip()]);
    });
}

#[test]
fn video_failover_remaps_markers_without_crossing_types() {
    let mut app = create_test_app();
    let image = ("image/png".to_string(), "still".to_string());
    app.pending_images = vec![clip(), image.clone()];
    app.restore_failover_payload(FallbackResendPayload {
        content: "compare [image 1] with [video 2]".into(),
        images: vec![image, clip()],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        raw_input: None,
    });
    assert_eq!(app.input, "compare [image 2] with [video 1]");
    app.sync_model_picker_preview_from_input();
    assert_eq!(take_prepared_input(&mut app).images.len(), 2);
}
