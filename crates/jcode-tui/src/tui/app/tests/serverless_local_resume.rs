fn save_hosted_prompt(session: &mut Session, prompt: &str) {
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: prompt.into(),
            cache_control: None,
        }],
    );
    session.save().unwrap();
}

#[test]
fn serverless_terminal_error_offers_f2_local_resume_without_resend() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("serverless".into());
        save_hosted_prompt(&mut app.session, "finish it");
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
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("Press F2"))
        );
        assert!(app.handle_local_resume_key(KeyCode::F(2), KeyModifiers::NONE));
        assert_eq!(app.restart_local_requested.as_deref(), Some(id.as_str()));
        assert!(app.should_quit);
        assert!(App::restore_input_for_reload(&id).is_none());
        let restored = App::new_for_local_resume(id, std::process::id());
        assert_eq!(restored.input, "finish it");
        assert!(!restored.submit_input_on_startup);
        assert!(restored.awaiting_local_history());
    });
}

#[test]
fn non_serverless_errors_do_not_offer_local_resume() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("openai".into());
    app.remote_session_id = Some("ses_x".into());
    assert!(app.local_resume_target("failed").is_none());
    assert!(!app.handle_local_resume_key(KeyCode::F(2), KeyModifiers::NONE));
}

fn failed_hosted_window() -> App {
    failed_hosted_window_with_draft("private draft [image 1]")
}

fn failed_hosted_window_with_draft(draft: &str) -> App {
    failed_hosted_window_on_route(draft, "openai-oauth@work")
}

fn failed_hosted_window_on_route(draft: &str, method: &str) -> App {
    use crate::protocol::{ServerEvent, TurnIdentity};
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("serverless".into());
    app.session.runtime = Some("serverless".into());
    app.session.provider_key = Some("serverless".into());
    app.session.route_api_method = Some(method.into());
    app.session.model = Some("gpt-6.3-astra".into());
    app.remote_provider_model = app.session.model.clone();
    save_hosted_prompt(&mut app.session, "finish the report");
    app.remote_session_id = Some(app.session.id.clone());
    app.current_message_id = Some(7);
    app.rate_limit_pending_message = Some(test_pending_remote_message(
        "finish the report",
        false,
        true,
        0,
    ));
    app.last_submitted_input = Some("finish the report".into());
    app.input = draft.into();
    app.cursor_pos = 7.min(draft.len());
    if draft.contains("[image 1]") {
        app.pending_images
            .push(("image/png".into(), "private image".into()));
    }
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let identity = TurnIdentity {
        runtime_generation: "hosted".into(),
        turn_id: 11,
    };
    app.handle_server_event(
        ServerEvent::TurnStarted {
            identity: identity.clone(),
        },
        &mut remote,
    );
    app.handle_server_event(ServerEvent::TurnEvent { identity, event: Box::new(ServerEvent::Error {
        id: 7,
        message: "turn failed (409 Conflict): turn execution or persistence failed: turn explicitly cancelled".into(),
        retry_after_secs: None,
    }) }, &mut remote);
    if draft.contains("[image 1]") {
        assert_eq!(
            app.pending_images[0].1, "private image",
            "draft is still attached after the 409"
        );
    }
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.content.contains("Press F2"))
    );
    app
}

fn local_resume_history(id: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "history", "id": 42, "session_id": id, "server_name": "local",
        "provider_name": "OpenAI", "provider_model": "gpt-6.3-astra",
        "resolved_credential": "oauth", "provider_oauth_account_label": "work",
        "messages": [{"role": "user", "content": "finish the report"},
                     {"role": "assistant", "content": "Already wrote the introduction"}],
        "mcp_servers": [], "skills": [], "was_interrupted": true,
    })
}

fn press_local_resume(app: &mut App, rt: &tokio::runtime::Runtime) {
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    rt.block_on(remote::handle_remote_key_event(
        app,
        crossterm::event::KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        &mut remote,
    ))
    .unwrap();
}

fn local_resume_client(rt: &tokio::runtime::Runtime) -> App {
    let mut hosted = failed_hosted_window();
    press_local_resume(&mut hosted, rt);
    assert!(hosted.should_quit);
    let id = hosted.restart_local_requested.unwrap();
    assert!(App::restore_input_for_reload(&id).is_none());
    let restored = App::new_for_local_resume(id, std::process::id());
    assert!(restored.awaiting_local_history());
    restored
}

#[test]
fn local_resume_409_f2_renders_and_continues_saved_work_once_without_sending_draft() {
    use tokio::io::AsyncBufReadExt;
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut hosted = failed_hosted_window();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 44)).unwrap();
        assert!(render_and_snap(&hosted, &mut terminal).contains("Press F2"));
        press_local_resume(&mut hosted, &rt);
        assert!(render_and_snap(&hosted, &mut terminal).contains("Switching to local execution"));
        let id = hosted.restart_local_requested.clone().unwrap();
        let mut app = App::new_for_local_resume(id.clone(), std::process::id());
        assert_eq!(app.input, "private draft [image 1]");
        assert_eq!(app.cursor_pos, 7);
        assert_eq!(app.pending_images, hosted.pending_images);
        assert!(!app.submit_input_on_startup);
        assert_eq!(app.session.runtime, None);
        let duplicate = App::new_for_local_resume(id.clone(), std::process::id());
        assert!(
            duplicate
                .status_notice
                .unwrap()
                .0
                .contains("could not restore")
        );
        assert!(duplicate.input.is_empty());
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let mut peer = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        let mut catalog = local_resume_history(&id);
        catalog["server_name"] = serde_json::Value::Null;
        app.handle_server_event(serde_json::from_value(catalog).unwrap(), &mut remote);
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(app.awaiting_local_history());
        assert!(!remote.has_loaded_history());
        let history = || serde_json::from_value(local_resume_history(&id)).unwrap();
        app.handle_server_event(history(), &mut remote);
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(app.is_processing, "{:?}", app.status_notice);
        assert!(!app.is_serverless_session());
        assert_eq!(
            app.session.provider_key.as_deref(),
            Some("openai-oauth@work")
        );
        assert_eq!(app.remote_provider_model, app.session.model);
        assert_eq!(
            app.remote_provider_oauth_account_label.as_deref(),
            Some("work")
        );
        assert_eq!(
            app.remote_resolved_credential,
            Some(jcode_provider_core::ResolvedCredential::Oauth)
        );
        assert!(app.serving_route.is_none() && !app.remote_serverless_account_confirmed);
        assert!(crate::tui::serverless_runtime_label().is_none());
        assert!(app.rate_limit_pending_message.is_none());
        assert!(render_and_snap(&app, &mut terminal).contains("Switched to local execution"));
        let mut line = String::new();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), peer.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
        });
        let wire: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(wire["content"], "");
        assert!(!line.contains("private") && !line.contains("finish the report"));
        let reminder = wire["system_reminder"].as_str().unwrap();
        for expected in [
            "Continue the user's latest request",
            "Never repeat",
            "verify its effects first",
        ] {
            assert!(reminder.contains(expected));
        }
        app.handle_server_event(history(), &mut remote);
        let key = crate::serverless_client::HostedTurnKey::for_session(&id);
        assert!(matches!(
            key.reserve_local_resume(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        let request = app.current_message_id.unwrap();
        app.handle_server_event(
            crate::protocol::ServerEvent::Done { id: request },
            &mut remote,
        );
        assert!(key.reserve_local_resume().is_ok());
        app.handle_server_event(history(), &mut remote);
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(!app.is_processing && !app.has_queued_followups());
        assert_eq!(app.input, "private draft [image 1]");
        assert_eq!(app.pending_images, hosted.pending_images);
        // Only an actual new reload can create a new interruption directive.
        app.handle_server_event(
            crate::protocol::ServerEvent::Reloading { new_socket: None },
            &mut remote,
        );
        app.handle_server_event(history(), &mut remote);
        assert_eq!(app.hidden_queued_system_messages.len(), 1);
    });
}

#[test]
fn local_resume_reports_blockers_and_rejects_stale_offers() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = failed_hosted_window();
        app.is_processing = true;
        press_local_resume(&mut app, &rt);
        assert!(
            app.status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("still running")
        );
        app.is_processing = false;
        app.remote_model_switch_in_flight = true;
        press_local_resume(&mut app, &rt);
        assert!(
            app.status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("model switch")
        );
        app.remote_model_switch_in_flight = false;
        app.queued_messages.push("later".into());
        press_local_resume(&mut app, &rt);
        assert!(
            app.status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("queued input")
        );
        app.queued_messages.clear();
        app.bind_remote_session("different");
        press_local_resume(&mut app, &rt);
        assert!(app.local_resume.is_none());
        assert!(!app.should_quit && app.restart_local_requested.is_none());
        assert_eq!(app.input, "private draft [image 1]");
        assert!(
            app.local_resume_target(
                "turn failed (409 Conflict): session already has an active turn"
            )
            .is_none()
        );
    });
}

#[cfg(unix)]
#[test]
fn local_resume_restores_the_draft_when_its_file_cannot_be_deleted() {
    use std::os::unix::fs::PermissionsExt;
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut hosted = failed_hosted_window();
        press_local_resume(&mut hosted, &rt);
        let id = hosted.restart_local_requested.unwrap();
        let mut app = create_test_app();
        let home = crate::storage::jcode_dir().unwrap();
        let original = std::fs::metadata(&home).unwrap().permissions();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o500)).unwrap();
        let enforced = std::fs::write(home.join("probe"), "").is_err();
        app.restore_local_resume(&id, std::process::id());
        std::fs::set_permissions(&home, original).unwrap();
        if !enforced {
            return;
        }
        assert!(
            home.join(format!("local-resume-{}-{id}.json", std::process::id()))
                .exists()
        );
        assert_eq!(app.input, "private draft [image 1]");
        assert_eq!(app.pending_images[0].1, "private image");
        let notice = &app.status_notice.as_ref().unwrap().0;
        assert!(notice.contains("Switching to local execution"), "{notice}");
    });
}

#[test]
fn local_resume_checks_the_durable_request_before_hosted_disconnect() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for prior_continuation in [false, true] {
            let mut app = failed_hosted_window();
            let id = app.session.id.clone();
            let mut other = Session::load(&id).unwrap();
            if prior_continuation {
                other.add_message_with_display_role(
                    Role::User,
                    vec![ContentBlock::Text {
                        text: crate::agent::Agent::LOCAL_RESUME_REMINDER.into(),
                        cache_control: None,
                    }],
                    Some(crate::session::StoredDisplayRole::System),
                );
                other.save().unwrap();
            } else {
                save_hosted_prompt(&mut other, "a different task");
            }
            let journal = crate::session::session_journal_path(&id).unwrap();
            let before = std::fs::read(&journal).unwrap();
            press_local_resume(&mut app, &rt);
            assert!(!app.should_quit && app.restart_local_requested.is_none());
            assert!(app.local_resume.is_none() && !app.has_queued_followups());
            assert!(app.status_notice.unwrap().0.contains("Nothing was sent"));
            assert_eq!(app.input, "private draft [image 1]");
            assert_eq!(app.pending_images[0].1, "private image");
            assert_eq!(std::fs::read(&journal).unwrap(), before);
            assert!(
                crate::serverless_client::HostedTurnKey::for_session(&id)
                    .reserve_local_resume()
                    .is_ok()
            );
        }
    });
}

#[test]
fn local_resume_mismatches_and_busy_history_never_replay() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (field, value) in [
            ("session_id", serde_json::json!("different")),
            ("provider_name", serde_json::json!("serverless")),
            ("provider_name", serde_json::json!("Anthropic")),
            ("provider_model", serde_json::json!("different")),
            (
                "provider_oauth_account_label",
                serde_json::json!("personal"),
            ),
            ("resolved_credential", serde_json::json!("api_key")),
            ("messages", serde_json::json!([])),
            (
                "messages",
                serde_json::json!([{"role":"user", "content":"unrelated request"}]),
            ),
            ("activity", serde_json::json!({"is_processing":true})),
        ] {
            let mut app = local_resume_client(&rt);
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let mut history = local_resume_history(&app.session.id);
            history[field] = value;
            app.handle_server_event(
                serde_json::from_value(history.clone()).unwrap(),
                &mut remote,
            );
            rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
            assert!(
                app.status_notice
                    .as_ref()
                    .is_some_and(|(s, _)| s.contains("Nothing was sent")),
                "{field}: {:?}",
                app.status_notice
            );
            app.handle_server_event(serde_json::from_value(history).unwrap(), &mut remote);
            assert!(
                !app.has_queued_followups() && app.current_message_id.is_none(),
                "{field}"
            );
            assert_eq!(app.input, "private draft [image 1]");
        }
    });
}

#[test]
fn local_resume_failed_write_preserves_draft_and_never_queues_retry() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = local_resume_client(&rt);
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        drop(remote.take_dummy_peer());
        let history = local_resume_history(&app.session.id);
        app.handle_server_event(
            serde_json::from_value(history.clone()).unwrap(),
            &mut remote,
        );
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(
            app.status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("could not be confirmed")
        );
        app.handle_server_event(serde_json::from_value(history).unwrap(), &mut remote);
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(!app.is_processing && !app.has_queued_followups());
        assert!(app.rate_limit_pending_message.is_none());
        assert_eq!(app.input, "private draft [image 1]");
        assert_eq!(app.pending_images[0].1, "private image");
        assert!(
            crate::serverless_client::HostedTurnKey::for_session(&app.session.id)
                .reserve_local_resume()
                .is_ok()
        );
    });
}

#[test]
fn local_resume_clears_only_the_unedited_error_restoration_after_send() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (draft, edit, expected) in [
            ("", "", ""),
            ("", " later", "finish the report later"),
            ("finish the report", "", "finish the report"),
        ] {
            let mut hosted = failed_hosted_window_with_draft(draft);
            assert_eq!(hosted.input, "finish the report");
            press_local_resume(&mut hosted, &rt);
            let id = hosted.restart_local_requested.unwrap();
            let mut app = App::new_for_local_resume(id.clone(), std::process::id());
            assert_eq!(app.input, "finish the report");
            app.input.push_str(edit);
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.handle_server_event(
                serde_json::from_value(local_resume_history(&id)).unwrap(),
                &mut remote,
            );
            rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
            assert!(app.is_processing);
            assert_eq!(app.input, expected);
        }
    });
}

#[test]
fn local_resume_competing_window_blocks_on_both_sides_of_exec() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut hosted = failed_hosted_window();
        let id = hosted.session.id.clone();
        let key = crate::serverless_client::HostedTurnKey::for_session(&id);
        let other = key.reserve_local_resume().unwrap();
        press_local_resume(&mut hosted, &rt);
        assert!(!hosted.should_quit);
        assert!(
            hosted
                .status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("Another window")
        );
        drop(other);
        remote::handle_disconnect(&mut hosted, &mut remote::RemoteRunState::default(), None);
        remote::handle_disconnected_key(&mut hosted, KeyCode::F(2), KeyModifiers::NONE).unwrap();
        assert!(hosted.should_quit);
        let _other = key.reserve_local_resume().unwrap();
        let mut app = App::new_for_local_resume(id.clone(), std::process::id());
        assert!(
            app.status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("could not reserve")
        );
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(
            serde_json::from_value(local_resume_history(&id)).unwrap(),
            &mut remote,
        );
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert_eq!(app.input, "private draft [image 1]");
        assert!(!app.is_processing && !app.has_queued_followups());
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("could not reserve"))
        );
    });
}

#[test]
fn local_resume_reconnect_before_send_rechecks_history_after_send_never_retries() {
    use crate::protocol::ServerEvent;
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = local_resume_client(&rt);
        let id = app.session.id.clone();
        let key = crate::serverless_client::HostedTurnKey::for_session(&id);
        let mut state = remote::RemoteRunState::default();
        let history = || serde_json::from_value(local_resume_history(&id)).unwrap();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(history(), &mut remote);
        remote::handle_disconnect(&mut app, &mut state, None);
        assert!(app.awaiting_local_history());
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(!app.is_processing);
        app.handle_server_event(history(), &mut remote);
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(app.is_processing);
        remote::handle_disconnect(&mut app, &mut state, None);
        assert!(app.local_resume_needs_snapshot() && !app.has_queued_followups());
        assert!(matches!(
            key.reserve_local_resume(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let snapshot = |turn_id| ServerEvent::TurnState {
            session_id: id.clone(),
            runtime_generation: "new".into(),
            latest_turn_id: 1,
            turn_id,
        };
        app.handle_server_event(snapshot(Some(1)), &mut remote);
        app.handle_server_event(history(), &mut remote);
        assert!(matches!(
            key.reserve_local_resume(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        app.handle_server_event(snapshot(None), &mut remote);
        assert!(key.reserve_local_resume().is_ok());
        app.handle_server_event(history(), &mut remote);
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(
            !app.is_processing && !app.has_queued_followups() && app.current_message_id.is_none()
        );
    });
}

#[test]
fn local_resume_matches_credential_aliases_but_not_different_billing_routes() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (selected, saved, allowed) in [
            ("openai-api", "openai-api-key", true),
            ("openai-oauth", "openai-oauth@work", true),
            ("openai-oauth", "openai-api-key", false),
            ("openai-api-key", "openai-oauth@work", false),
            ("openai-oauth", "openai-oauth@", false),
        ] {
            let mut hosted = failed_hosted_window_on_route("a draft", selected);
            let mut changed = Session::load(&hosted.session.id).unwrap();
            changed.route_api_method = Some(saved.into());
            changed.save().unwrap();
            press_local_resume(&mut hosted, &rt);
            assert_eq!(hosted.should_quit, allowed, "{selected} -> {saved}");
            assert_eq!(hosted.restart_local_requested.is_some(), allowed);
        }
    });
}

#[test]
fn local_resume_expires_for_new_generation_newer_turn_or_changed_account() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (generation, latest) in [("hosted", 12), ("replacement", 0)] {
            let mut hosted = failed_hosted_window();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            hosted.handle_server_event(
                crate::protocol::ServerEvent::TurnState {
                    session_id: hosted.session.id.clone(),
                    runtime_generation: generation.into(),
                    latest_turn_id: latest,
                    turn_id: None,
                },
                &mut remote,
            );
            press_local_resume(&mut hosted, &rt);
            assert!(!hosted.should_quit && hosted.local_resume.is_none());
        }
        for method in [
            "openai-oauth@personal",
            "claude-oauth@work",
            "openai-api-key",
        ] {
            let mut hosted = failed_hosted_window();
            let mut changed = Session::load(&hosted.session.id).unwrap();
            changed.route_api_method = Some(method.into());
            changed.save_prepared().unwrap();
            press_local_resume(&mut hosted, &rt);
            assert!(!hosted.should_quit && hosted.local_resume.is_none());
            assert!(hosted.status_notice.unwrap().0.contains("account changed"));
        }
        let mut app = local_resume_client(&rt);
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(
            serde_json::from_value(local_resume_history(&app.session.id)).unwrap(),
            &mut remote,
        );
        app.remote_provider_oauth_account_label = Some("personal".into());
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(!app.is_processing && !app.has_queued_followups());
        assert!(
            app.status_notice
                .as_ref()
                .unwrap()
                .0
                .contains("route changed")
        );
    });
}
