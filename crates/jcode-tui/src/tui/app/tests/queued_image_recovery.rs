// Attachment prompts survive rejected and failed sends.
fn queued_recovery_image() -> (String, String) {
    ("image/png".into(), "aGk=".into())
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
        for text in ["[image 1]", "[image 1] describe this"] {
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
        "[image 1]".to_string(),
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
    assert_eq!(app.queued_messages, vec!["[image 1]".to_string()]);
    assert_eq!(app.queued_images, vec![queued_recovery_image()]);
}

#[test]
fn image_followup_recovery_idle_interleave_sends_or_restores_complete_payload() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for failed_write in [false, true] {
        for text in ["[image 1]", "[image 1] describe this"] {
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
fn image_followup_recovery_rejected_send_restores_text_and_images() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.auto_poke_incomplete_todos = false;
    app.last_submitted_input = Some("[image 1] describe this".into());
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "[image 1] describe this".into(),
        images: vec![queued_recovery_image()],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
    });
    app.restore_failed_input_to_box();
    assert_eq!(app.input, "[image 1] describe this");
    assert_eq!(app.pending_images, vec![queued_recovery_image()]);
}
