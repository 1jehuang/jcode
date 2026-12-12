fn queued_recovery_image() -> (String, String) {
    ("image/png".into(), "aGk=".into())
}

#[test]
fn image_followup_recovery_resumed_turn_withdraws_complete_failed_draft() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for pending in [false, true] {
        let mut app = create_test_app();
        app.is_remote = true;
        super::input_images::attach_image(&mut app, "image/png".into(), "aGk=".into());
        super::input::insert_input_text(&mut app, "describe this");
        let prepared = super::input::take_prepared_input(&mut app);
        app.last_submitted_input = Some(prepared.raw_input.clone());
        if pending {
            app.rate_limit_pending_message = Some(PendingRemoteMessage {
                jarvis_voice: false,
                content: prepared.expanded.clone(),
                images: prepared.images.clone(),
                is_system: false,
                system_reminder: None,
                auto_retry: false,
                retry_attempts: 0,
                retry_at: None,
            });
        }
        app.last_submitted_draft = Some((None, prepared));
        app.restore_failed_input_to_box();
        assert_eq!(app.pending_images, vec![queued_recovery_image()]);
        app.cursor_pos = 0;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(
            crate::protocol::ServerEvent::ToolStart {
                id: "resumed".into(),
                name: "bash".into(),
            },
            &mut remote,
        );
        assert!(app.input.is_empty(), "pending={pending}");
        assert!(app.pending_images.is_empty(), "pending={pending}");
        assert!(app.pasted_contents.is_empty());
    }
}

#[test]
fn image_followup_recovery_resumed_turn_keeps_new_attachment_or_paste() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for image in [false, true] {
        let mut app = create_test_app();
        app.is_remote = true;
        app.last_submitted_input = Some("same text".into());
        app.restore_failed_input_to_box();
        if image {
            app.pending_images.push(queued_recovery_image());
        } else {
            app.pasted_contents.push("new paste".into());
        }
        let newer = app.input_draft_snapshot();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(
            crate::protocol::ServerEvent::ToolStart {
                id: "resumed".into(),
                name: "bash".into(),
            },
            &mut remote,
        );
        assert_eq!(app.input_draft_snapshot(), newer, "image={image}");
    }
}

fn reload_image_followup(app: &App) -> App {
    app.save_input_for_reload("image-followup-recovery");
    let saved = App::restore_input_for_reload("image-followup-recovery").unwrap();
    let mut restored = create_test_app();
    restored.apply_restored_reload_input(saved);
    restored
}

#[test]
fn image_followup_recovery_reload_keeps_interleave_images() {
    with_temp_jcode_home(|| {
        for text in ["", "  ", "describe this"] {
            let mut app = create_test_app();
            app.interleave_message = Some(text.into());
            app.interleave_images = vec![queued_recovery_image()];
            let mut restored = reload_image_followup(&app);
            assert_eq!(restored.queued_messages, vec![text]);
            assert_eq!(restored.queued_images, vec![queued_recovery_image()]);
            assert!(super::input::retrieve_pending_message_for_edit(
                &mut restored
            ));
            let prepared = super::input::take_prepared_input(&mut restored);
            assert_eq!(prepared.expanded, text);
            assert_eq!(prepared.images, vec![queued_recovery_image()]);
        }
    });
}

#[test]
fn image_followup_recovery_reload_requeues_inflight_image_only() {
    with_temp_jcode_home(|| {
        for text in ["", "  "] {
            let mut app = create_test_app();
            app.rate_limit_pending_message = Some(PendingRemoteMessage {
                jarvis_voice: false,
                content: text.into(),
                images: vec![queued_recovery_image()],
                is_system: true,
                system_reminder: None,
                auto_retry: false,
                retry_attempts: 0,
                retry_at: None,
            });
            let restored = reload_image_followup(&app);
            assert!(restored.rate_limit_pending_message.is_none());
            assert!(restored.rate_limit_reset.is_none());
            assert_eq!(restored.queued_messages, vec![text]);
            assert_eq!(restored.queued_images, vec![queued_recovery_image()]);
        }
    });
}

#[test]
fn image_followup_recovery_disconnect_keeps_inflight_image_only() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: String::new(),
        images: vec![queued_recovery_image()],
        is_system: true,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
    });
    let mut state = remote::RemoteRunState::default();
    remote::handle_disconnect(&mut app, &mut state, None);
    assert_eq!(app.queued_messages, vec![String::new()]);
    assert_eq!(app.queued_images, vec![queued_recovery_image()]);
    assert!(app.pending_images.is_empty());
}

#[test]
fn image_followup_recovery_busy_rejection_keeps_image_only_prompt() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.auto_poke_incomplete_todos = false;
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    rt.block_on(remote::begin_remote_send(
        &mut app,
        &mut connection,
        String::new(),
        vec![queued_recovery_image()],
        false,
        None,
        false,
        0,
    ))
    .unwrap();
    let id = app.current_message_id.unwrap();
    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id,
            message: "Already processing a message".into(),
            retry_after_secs: None,
        },
        &mut connection,
    );
    assert!(app.rate_limit_pending_message.is_none());
    assert_eq!(app.queued_messages, vec![String::new()]);
    assert_eq!(app.queued_images, vec![queued_recovery_image()]);
}

#[test]
fn image_followup_recovery_local_escape_keeps_images_out_of_new_composer() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.interleave_message = Some("describe this".into());
    app.interleave_images = vec![queued_recovery_image()];
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert_eq!(app.queued_messages, vec!["describe this"]);
    assert_eq!(app.queued_images, vec![queued_recovery_image()]);
    assert!(app.pending_images.is_empty());
}

fn assert_failed_queued_image_write_is_recoverable(tick: bool) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.runtime_mode = super::AppRuntimeMode::RemoteClient;
    app.input = "newer draft".into();
    app.queued_messages.push(String::new());
    app.queued_images.push(queued_recovery_image());
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    drop(connection.take_dummy_peer());
    if tick {
        rt.block_on(remote::handle_tick(&mut app, &mut connection));
    } else {
        rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
    }
    assert_eq!(app.queued_messages, vec![String::new()]);
    assert_eq!(app.queued_images, vec![queued_recovery_image()]);
    assert_eq!(app.input, "newer draft");
    assert!(app.pending_images.is_empty());
}

#[test]
fn image_followup_recovery_failed_followup_write_keeps_image_only() {
    assert_failed_queued_image_write_is_recoverable(false);
}

#[test]
fn image_followup_recovery_failed_tick_write_keeps_image_only() {
    assert_failed_queued_image_write_is_recoverable(true);
}

#[test]
fn image_followup_recovery_local_provider_payload_keeps_new_draft_separate() {
    for text in ["", "  ", "describe this"] {
        let mut app = create_test_app();
        app.queued_messages.push(text.into());
        app.queued_images.push(queued_recovery_image());
        let newer = ("image/jpeg".to_string(), "newer draft image".to_string());
        app.pending_images.push(newer.clone());
        app.input = "newer draft".into();
        app.prepare_queued_local_turn();
        let content = &app.session.messages.last().unwrap().content;
        assert!(content.iter().any(
            |block| matches!(block, ContentBlock::Image {media_type,data}
            if media_type=="image/png" && data=="aGk=")
        ));
        let provider = app.materialized_provider_messages();
        assert!(
            provider
                .last()
                .unwrap()
                .content
                .iter()
                .any(|block| matches!(block,
            ContentBlock::Image {media_type,data} if media_type=="image/png" && data=="aGk="))
        );
        assert!(
            provider
                .last()
                .unwrap()
                .content
                .iter()
                .all(|block| !matches!(block,
            ContentBlock::Image {media_type,..} if media_type=="image/jpeg"))
        );
        assert_eq!(app.pending_images, vec![newer]);
        assert!(app.queued_images.is_empty());
        assert_eq!(app.input, "newer draft");
    }
}

#[test]
fn image_followup_recovery_disk_orphans_do_not_join_recovered_text() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.track_pending_soft_interrupt(42, "recovered prompt".into());
        app.save_input_for_reload("image-followup-orphans");
        let path = crate::storage::jcode_dir()
            .unwrap()
            .join("client-input-image-followup-orphans");
        let mut data: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        data["queued_images"] = serde_json::json!([["image/png", "orphaned queue"]]);
        data["interleave_images"] = serde_json::json!([["image/png", "orphaned interleave"]]);
        std::fs::write(&path, data.to_string()).unwrap();
        let saved = App::restore_input_for_reload("image-followup-orphans").unwrap();
        let mut restored = create_test_app();
        restored.apply_restored_reload_input(saved);
        restored.prepare_queued_local_turn();
        assert!(
            matches!(restored.session.messages.last().unwrap().content.as_slice(),
            [ContentBlock::Text {text,..}] if text=="recovered prompt")
        );
        assert!(restored.queued_images.is_empty());
    });
}

#[test]
fn image_followup_recovery_idle_interleave_sends_or_restores_complete_payload() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for failed_write in [false, true] {
        for text in ["", "describe this"] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.runtime_mode = super::AppRuntimeMode::RemoteClient;
            app.input = "newer draft".into();
            app.interleave_message = Some(text.into());
            app.interleave_images = vec![queued_recovery_image()];
            let mut connection = crate::tui::backend::RemoteConnection::dummy();
            connection.mark_history_loaded();
            if failed_write {
                drop(connection.take_dummy_peer());
            }
            rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            if failed_write {
                assert_eq!(app.queued_messages, vec![text]);
                assert_eq!(app.queued_images, vec![queued_recovery_image()]);
            } else {
                let sent = app.rate_limit_pending_message.as_ref().unwrap();
                assert_eq!(sent.content, text);
                assert_eq!(sent.images, vec![queued_recovery_image()]);
            }
            assert_eq!(app.input, "newer draft");
            assert!(app.pending_images.is_empty());
        }
    }
}

#[test]
fn image_followup_recovery_snapshot_keeps_payload_order_and_drops_queue_orphans() {
    with_temp_jcode_home(|| {
        for has_queue in [false, true] {
            let mut app = create_test_app();
            let queued = ("image/jpeg".into(), "queued or orphan".into());
            app.queued_images.push(queued.clone());
            if has_queue {
                app.queued_messages.push("later".into());
            }
            app.rate_limit_pending_message = Some(PendingRemoteMessage {
                jarvis_voice: false,
                content: String::new(),
                images: vec![queued_recovery_image()],
                is_system: true,
                system_reminder: None,
                auto_retry: false,
                retry_attempts: 0,
                retry_at: None,
            });
            let restored = reload_image_followup(&app);
            assert_eq!(
                restored.queued_messages,
                if has_queue {
                    vec!["", "later"]
                } else {
                    vec![""]
                }
            );
            assert_eq!(
                restored.queued_images,
                if has_queue {
                    vec![queued_recovery_image(), queued]
                } else {
                    vec![queued_recovery_image()]
                }
            );
        }
    });
}

#[test]
fn image_followup_recovery_local_discarded_queue_cannot_leak_images() {
    let mut app = create_test_app();
    app.queued_images.push(queued_recovery_image());
    app.hidden_queued_system_messages
        .push("internal reminder".into());
    app.prepare_queued_local_turn();
    assert!(app.queued_images.is_empty());
    app.queued_messages.push("unrelated prompt".into());
    app.prepare_queued_local_turn();
    assert!(
        matches!(app.session.messages.last().unwrap().content.as_slice(),
        [ContentBlock::Text {text,..}] if text=="unrelated prompt")
    );
}

#[test]
fn image_followup_recovery_legacy_and_malformed_image_fields_keep_text() {
    with_temp_jcode_home(|| {
        for malformed in [false, true] {
            let mut app = create_test_app();
            app.queued_messages.push("queued prompt".into());
            app.interleave_message = Some("staged prompt".into());
            app.save_input_for_reload("image-followup-legacy");
            let path = crate::storage::jcode_dir()
                .unwrap()
                .join("client-input-image-followup-legacy");
            let mut data: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for key in ["queued_images", "interleave_images"] {
                if malformed {
                    data[key] = serde_json::json!(["invalid tuple"]);
                } else {
                    data.as_object_mut().unwrap().remove(key);
                }
            }
            std::fs::write(&path, data.to_string()).unwrap();
            let saved = App::restore_input_for_reload("image-followup-legacy").unwrap();
            let mut restored = create_test_app();
            restored.apply_restored_reload_input(saved);
            assert_eq!(
                restored.queued_messages,
                vec!["staged prompt", "queued prompt"]
            );
            assert!(restored.queued_images.is_empty());
        }
    });
}

#[test]
fn image_followup_recovery_primary_resume_keeps_prompt_routing_and_owned_markers() {
    with_temp_jcode_home(|| {
        for text in ["!echo [image 1]", "/help"] {
            let mut app = create_test_app();
            super::input_images::attach_image(&mut app, "image/png".into(), "aGk=".into());
            super::input::insert_input_text(&mut app, text);
            let prepared = super::input::take_prepared_input(&mut app);
            app.rate_limit_pending_message = Some(PendingRemoteMessage {
                jarvis_voice: false,
                content: prepared.expanded.clone(),
                images: prepared.images.clone(),
                is_system: false,
                system_reminder: None,
                auto_retry: false,
                retry_attempts: 0,
                retry_at: None,
            });
            app.last_submitted_draft = Some((app.current_message_id, prepared));
            let mut restored = reload_image_followup(&app);
            assert!(restored.submit_input_on_startup);
            let prepared = super::input::take_prepared_input(&mut restored);
            assert!(super::input::extract_input_shell_command(prepared.routing_input()).is_none());
            assert!(!prepared.routing_input().trim_start().starts_with('/'));
            assert_eq!(prepared.expanded, text);
            assert_eq!(prepared.images, vec![queued_recovery_image()]);
        }
    });
}

#[test]
fn image_followup_recovery_spawned_startup_prompt_keeps_image_routing() {
    with_temp_jcode_home(|| {
        for text in ["!echo [image 1]", "/help"] {
            App::save_startup_submission_for_session(
                "image-startup-routing",
                text.into(),
                vec![queued_recovery_image()],
            );
            let saved = App::restore_input_for_reload("image-startup-routing").unwrap();
            let mut app = create_test_app();
            app.apply_restored_reload_input(saved);
            assert!(
                app.submit_input_on_startup,
                "a known startup prompt must auto-submit"
            );
            let prepared = super::input::take_prepared_input(&mut app);
            assert!(super::input::extract_input_shell_command(prepared.routing_input()).is_none());
            assert!(!prepared.routing_input().trim_start().starts_with('/'));
            assert_eq!(prepared.expanded, text);
            assert_eq!(prepared.images, vec![queued_recovery_image()]);
        }
    });
}

#[test]
fn review_image_recovery_recall_keeps_a_staged_image_only_prompt() {
    let mut app = create_test_app();
    let images = vec![queued_recovery_image()];
    super::input_images::attach_image(&mut app, images[0].0.clone(), images[0].1.clone());
    let prepared = super::input::take_prepared_input(&mut app);
    assert!(prepared.expanded.is_empty());
    app.interleave_message = Some(prepared.expanded);
    app.interleave_images = prepared.images;
    assert!(super::input::retrieve_pending_message_for_edit(&mut app));
    assert!(app.interleave_message.is_none());
    assert!(app.interleave_images.is_empty());
    assert!(app.input_without_owned_image_markers().is_empty());
    let recalled = super::input::take_prepared_input(&mut app);
    assert_eq!(recalled.expanded, "");
    assert_eq!(recalled.images, images);
}

#[test]
fn startup_prompt_provenance_keeps_literals_whitespace_and_image_order() {
    with_temp_jcode_home(|| {
        let images = vec![
            queued_recovery_image(),
            ("image/jpeg".into(), "c2Vjb25k".into()),
        ];
        for text in [
            "!echo [image 1]",
            "/help [image 2]",
            " \t!echo héllo [image 1] \n",
            "見て [image 1]\n[image 2] ",
            "",
        ] {
            App::save_startup_submission_for_session(
                "startup-prompt-provenance",
                text.into(),
                images.clone(),
            );
            let saved = App::restore_input_for_reload("startup-prompt-provenance").unwrap();
            if !text.trim_start().starts_with('!') && !text.trim_start().starts_with('/') {
                assert_eq!(saved.input, text, "ordinary saved text must remain exact");
            }
            let mut app = create_test_app();
            app.apply_restored_reload_input(saved);
            assert!(app.submit_input_on_startup);
            let prepared = super::input::take_prepared_input(&mut app);
            assert!(super::input::extract_input_shell_command(prepared.routing_input()).is_none());
            assert!(!prepared.routing_input().trim_start().starts_with('/'));
            assert_eq!(prepared.expanded, text);
            assert_eq!(prepared.images, images);
        }
    });
}

fn assert_queued_reminder_image_payload(tick: bool, orphan: bool) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut app = create_test_app();
    app.is_remote = true;
    app.runtime_mode = super::AppRuntimeMode::RemoteClient;
    app.auto_poke_incomplete_todos = false;
    app.input = "newer draft".into();
    let newer = ("image/jpeg".into(), "newer image".into());
    app.pending_images.push(newer.clone());
    app.queued_images.push(queued_recovery_image());
    if orphan {
        app.queued_messages
            .push("You have 1 incomplete todo. Continue working, or update the todo tool.".into());
        app.hidden_queued_system_messages
            .push("internal reminder".into());
    } else {
        app.queued_messages.push("[SYSTEM: describe this]".into());
    }
    rt.block_on(async {
        let mut connection = crate::tui::backend::RemoteConnection::dummy();
        connection.mark_history_loaded();
        let peer = connection.take_dummy_peer().unwrap();
        let (reader, _writer) = peer.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        if tick {
            remote::handle_tick(&mut app, &mut connection).await;
        } else {
            remote::process_remote_followups(&mut app, &mut connection).await;
        }
        let sent = attachment_routing_read_request(&mut reader).await;
        assert_eq!(sent["content"], "");
        assert_eq!(
            sent["system_reminder"],
            if orphan {
                "internal reminder"
            } else {
                "describe this"
            }
        );
        let crate::protocol::Request::Message { images, .. } =
            serde_json::from_value(sent).unwrap()
        else {
            panic!("expected a message request");
        };
        assert_eq!(
            images,
            if orphan {
                vec![]
            } else {
                vec![queued_recovery_image()]
            }
        );
    });
    assert!(app.queued_messages.is_empty());
    assert!(app.queued_images.is_empty());
    assert_eq!(app.input, "newer draft");
    assert_eq!(app.pending_images, vec![newer]);
}

#[test]
fn image_followup_recovery_system_entry_keeps_followup_wire_images() {
    assert_queued_reminder_image_payload(false, false);
}

#[test]
fn image_followup_recovery_system_entry_keeps_tick_wire_images() {
    assert_queued_reminder_image_payload(true, false);
}

#[test]
fn image_followup_recovery_discarded_queue_followup_sends_reminder_without_orphan_images() {
    assert_queued_reminder_image_payload(false, true);
}

#[test]
fn image_followup_recovery_discarded_queue_tick_sends_reminder_without_orphan_images() {
    assert_queued_reminder_image_payload(true, true);
}
