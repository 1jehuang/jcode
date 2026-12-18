#[test]
fn serverless_terminal_error_offers_f2_local_resume_without_resend() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("serverless".into());
        app.session.save_prepared().unwrap();
        let id = app.session.id.clone();
        app.remote_session_id = Some(id.clone());
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        app.rate_limit_pending_message = Some(PendingRemoteMessage {
            jarvis_voice: false,
            content: "finish it".into(),
            images: vec![],
            is_system: false,
            system_reminder: None,
            auto_retry: false,
            retry_attempts: 0,
            retry_at: None,
        });
        app.last_submitted_input = Some("finish it".into());
        app.current_message_id = Some(7);
        app.is_processing = true;
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 7,
                message: "turn failed (502 Bad Gateway): turn execution or persistence failed: hosted turn not replayable: OpenAI API error 400 Bad Request: Use a configuration_update to switch to persistent reasoning after the first request.".into(),
                retry_after_secs: None,
            },
            &mut remote,
        );
        assert!(app.display_messages().iter().any(|m| m.content.contains("Press F2")));
        assert!(app.handle_local_resume_key(KeyCode::F(2), KeyModifiers::NONE));
        assert_eq!(app.restart_local_requested.as_deref(), Some(id.as_str()));
        assert!(app.should_quit);
        let restored = App::restore_input_for_reload(&id).unwrap();
        assert_eq!(restored.input, "finish it");
        assert!(!restored.submit_on_restore);
    });
}

#[test]
fn non_serverless_errors_do_not_offer_local_resume() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("openai".into());
    app.remote_session_id = Some("ses_x".into());
    assert!(!app.offer_local_resume());
    assert!(!app.handle_local_resume_key(KeyCode::F(2), KeyModifiers::NONE));
}
