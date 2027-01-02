#[test]
fn test_account_openai_compatible_settings_renders_provider_settings() {
    let mut app = create_test_app();
    app.input = "/account openai-compatible settings".to_string();
    app.submit_input();

    let msg = app
        .display_messages()
        .last()
        .expect("missing settings output");
    assert_eq!(msg.role, "system");
    assert!(msg.content.contains("OpenAI-compatible"));
    assert!(msg.content.contains("API base"));
    assert!(msg.content.contains("default-model"));
}

#[test]
fn test_account_default_provider_command_saves_config() {
    let _guard = crate::storage::lock_test_env();
    let mut app = create_test_app();
    app.input = "/account default-provider openai".to_string();
    app.submit_input();

    let cfg = crate::config::Config::load();
    assert_eq!(cfg.provider.default_provider.as_deref(), Some("openai"));
}

#[test]
fn test_improve_mode_persists_in_session_file() {
    with_temp_jcode_home(|| {
        let mut session = crate::session::Session::create(None, None);
        session.improve_mode = Some(crate::session::SessionImproveMode::ImprovePlan);
        // Untouched sessions are not persisted (783c979a0); give it a real turn.
        session.add_message(
            crate::message::Role::User,
            vec![crate::message::ContentBlock::Text {
                text: "improve this".to_string(),
                cache_control: None,
            }],
        );
        let session_id = session.id.clone();
        session.save().expect("save session");

        let loaded = crate::session::Session::load(&session_id).expect("load session");
        assert_eq!(
            loaded.improve_mode,
            Some(crate::session::SessionImproveMode::ImprovePlan)
        );
    });
}

#[test]
fn remote_refactor_and_improve_start_before_first_session_save() {
    use crate::protocol::ServerEvent;
    use crate::session::{Session, session_exists};
    use tokio::io::AsyncBufReadExt;

    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        for (command, mode, prompt) in [
            (
                "/refactor",
                ImproveMode::RefactorRun,
                "entering refactor mode",
            ),
            (
                "/refactor plan parsing",
                ImproveMode::RefactorPlan,
                "entering refactor planning mode",
            ),
            (
                "/improve",
                ImproveMode::ImproveRun,
                "entering improvement mode",
            ),
        ] {
            let mut app = create_test_app();
            app.is_remote = true;
            let mut daemon = Session::create(None, None);
            let before_attach = mode == ImproveMode::RefactorPlan;
            if !before_attach {
                app.remote_session_id = Some(daemon.id.clone());
            }
            app.input = command.into();
            app.cursor_pos = app.input.len();
            assert!(!session_exists(&daemon.id));

            let expected = Some(super::commands::session_improve_mode_for(mode));
            rt.block_on(async {
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                remote.mark_history_loaded();
                let mut peer = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .expect("an unsaved session must not terminate the TUI");
                let mut line = String::new();
                tokio::time::timeout(std::time::Duration::from_secs(2), peer.read_line(&mut line))
                    .await
                    .expect("expected a loop prompt")
                    .unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["type"], "message");
                let content = request["content"].as_str().unwrap();
                assert!(content.contains(prompt));
                assert!(!app.should_quit);
                assert!(app.is_processing());
                assert_eq!(app.improve_mode, Some(mode));
                assert_eq!(app.session.improve_mode, expected);
                assert!(
                    !session_exists(&daemon.id),
                    "only the daemon creates the transcript"
                );

                if before_attach {
                    app.bind_remote_session(&daemon.id);
                }
                daemon.add_message(
                    Role::User,
                    vec![ContentBlock::Text {
                        text: content.to_string(),
                        cache_control: None,
                    }],
                );
                daemon.save().unwrap();
                let terminal = if mode == ImproveMode::RefactorPlan {
                    ServerEvent::Interrupted
                } else {
                    ServerEvent::Done {
                        id: request["id"].as_u64().unwrap(),
                    }
                };
                app.handle_server_event(terminal, &mut remote);
            });
            let saved = Session::load(&daemon.id).unwrap();
            assert_eq!(saved.improve_mode, expected);
            assert_eq!(saved.messages.len(), 1);
            assert!(app.pending_improve_mode_session.is_none());
        }
    });
}

#[test]
fn remote_refactor_stop_waits_for_the_daemons_latest_transcript() {
    use crate::protocol::ServerEvent;
    use crate::session::{Session, SessionImproveMode};

    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut daemon = Session::create(None, None);
        daemon.improve_mode = Some(SessionImproveMode::RefactorRun);
        daemon.save_prepared().unwrap();
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_session_id = Some(daemon.id.clone());
        app.session.improve_mode = daemon.improve_mode;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        app.input = "/refactor stop".into();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        let id = app.current_message_id.unwrap();
        assert!(app.session.improve_mode.is_none());
        app.handle_server_event(ServerEvent::Done { id: id + 1 }, &mut remote);
        assert_eq!(
            Session::load(&daemon.id).unwrap().improve_mode,
            daemon.improve_mode
        );

        daemon.add_message(
            Role::Assistant,
            vec![ContentBlock::Text {
                text: "Stopped at a safe point".into(),
                cache_control: None,
            }],
        );
        daemon.save().unwrap();
        app.handle_server_event(ServerEvent::Done { id }, &mut remote);
        let saved = Session::load(&daemon.id).unwrap();
        assert!(saved.improve_mode.is_none());
        assert_eq!(saved.messages.len(), daemon.messages.len());
        assert!(app.pending_improve_mode_session.is_none());
    });
}

#[test]
fn remote_refactor_does_not_save_pending_mode_to_a_different_session() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.is_remote = true;
        app.remote_session_id = Some("session_first".into());
        app.input = "/refactor".into();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        assert_eq!(
            app.pending_improve_mode_session.as_deref(),
            Some("session_first")
        );

        let mut other = crate::session::Session::create(None, None);
        other.save_prepared().unwrap();
        app.bind_remote_session(&other.id);
        app.handle_server_event(crate::protocol::ServerEvent::Interrupted, &mut remote);
        assert!(app.pending_improve_mode_session.is_none());
        assert_eq!(
            crate::session::Session::load(&other.id)
                .unwrap()
                .improve_mode,
            None
        );
    });
}

#[test]
fn remote_refactor_reports_unreadable_metadata_without_exiting() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.is_remote = true;
        app.remote_session_id = Some("session_unreadable".into());
        let path = crate::session::session_path("session_unreadable").unwrap();
        std::fs::create_dir_all(&path).unwrap();
        app.input = "/refactor".into();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        assert!(!app.should_quit);
        assert!(app.is_processing());
        let id = app.current_message_id.unwrap();
        app.handle_server_event(crate::protocol::ServerEvent::Done { id }, &mut remote);
        assert!(!app.should_quit);
        assert!(app.pending_improve_mode_session.is_none());
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("Could not save the loop mode"))
        );
    });
}

#[test]
fn remote_refactor_disconnected_enter_preserves_command_and_turn() {
    use tokio::io::AsyncBufReadExt;

    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for busy in [true, false] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.remote_session_id = Some("session_disconnected".into());
            app.is_processing = busy;
            app.current_message_id = busy.then_some(7);
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.mark_history_loaded();
            drop(remote.take_dummy_peer());
            let command = "/refactor plan parsing";
            app.input = if busy {
                app.pasted_contents.push("parsing".into());
                "/refactor plan [pasted 1 line]".into()
            } else {
                command.into()
            };
            app.cursor_pos = app.input.len();
            rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
                .expect("a failed loop request must not exit the client");

            assert!(!app.should_quit);
            assert_eq!(app.input, command);
            assert_eq!(app.cursor_pos, command.len());
            assert_eq!(app.is_processing, busy);
            assert_eq!(app.current_message_id, busy.then_some(7));
            assert!(app.queued_messages.is_empty());
            assert!(app.improve_mode.is_none());
            assert!(app.session.improve_mode.is_none());
            assert!(app.pending_improve_mode_session.is_none());
            assert!(
                app.display_messages()
                    .iter()
                    .any(|message| message.content.contains("Failed to send /refactor"))
            );
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|m| m.content.to_lowercase().contains("starting refactor plan"))
            );

            // Press Enter again on a healthy connection, without retyping.
            let mut online = crate::tui::backend::RemoteConnection::dummy();
            online.mark_history_loaded();
            let mut peer = tokio::io::BufReader::new(online.take_dummy_peer().unwrap());
            let mut line = String::new();
            rt.block_on(async {
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut online)
                    .await
                    .unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(2), peer.read_line(&mut line))
                    .await
                    .expect("the restored command must be retryable")
                    .unwrap();
            });
            assert!(app.input.is_empty());
            assert_eq!(app.improve_mode, Some(ImproveMode::RefactorPlan));
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let prompt = if busy {
                assert_eq!(request["type"], "cancel");
                assert_eq!(app.current_message_id, Some(7));
                assert_eq!(app.queued_messages.len(), 1);
                app.queued_messages[0].as_str()
            } else {
                assert_eq!(request["type"], "message");
                assert!(app.queued_messages.is_empty());
                request["content"].as_str().unwrap()
            };
            assert!(prompt.contains("entering refactor planning mode"));
            assert!(prompt.contains("Focus area: parsing"));
        }
    });
}

#[test]
fn remote_refactor_and_improve_failed_commands_keep_previous_mode() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (command, mode) in [
            ("/refactor resume", ImproveMode::RefactorPlan),
            ("/refactor stop", ImproveMode::RefactorRun),
            ("/improve", ImproveMode::RefactorRun),
            ("/improve resume", ImproveMode::ImprovePlan),
            ("/improve stop", ImproveMode::ImproveRun),
        ] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.remote_session_id = Some("session_disconnected".into());
            app.improve_mode = Some(mode);
            let saved = Some(super::commands::session_improve_mode_for(mode));
            app.session.improve_mode = saved;
            app.pending_improve_mode_session = app.remote_session_id.clone();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.mark_history_loaded();
            drop(remote.take_dummy_peer());
            for busy in [true, false] {
                app.is_processing = busy;
                app.input = command.into();
                app.cursor_pos = app.input.len();
                rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
                    .unwrap();
                assert_eq!(app.input, command);
                assert_eq!(app.is_processing, busy);
                assert!(app.queued_messages.is_empty());
                assert_eq!(app.improve_mode, Some(mode));
                assert_eq!(app.session.improve_mode, saved);
                assert_eq!(app.pending_improve_mode_session, app.remote_session_id);
            }
        }
    });
}

#[test]
fn ssh_refactor_disconnected_enter_restores_draft() {
    with_ssh_remote_test_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        app.is_remote = true;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        drop(remote.take_dummy_peer());
        app.input = "/refactor status".into();
        app.cursor_pos = app.input.len();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        assert!(!app.should_quit);
        assert_eq!(app.input, "/refactor status");
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("Failed to send /refactor"))
        );
    });
}

#[test]
fn test_refactor_command_starts_refactor_loop() {
    let mut app = create_test_app();
    app.input = "/refactor".to_string();
    app.submit_input();

    assert_eq!(app.improve_mode, Some(ImproveMode::RefactorRun));
    assert_eq!(
        app.session.improve_mode,
        Some(crate::session::SessionImproveMode::RefactorRun)
    );
    assert!(app.is_processing());

    let msg = app
        .session
        .messages
        .last()
        .expect("missing refactor prompt");
    assert!(matches!(
        &msg.content[0],
        ContentBlock::Text { text, .. }
            if text.contains("You are entering refactor mode for this repository")
                && text.contains("use the `swarm` tool with `action=spawn` exactly once")
    ));

    let display = app
        .display_messages()
        .last()
        .expect("missing refactor launch notice");
    assert!(display.content.contains("Starting refactor loop"));
}

#[test]
fn test_plan_command_is_plan_only_and_presents_plan_card() {
    let mut app = create_test_app();
    app.input = "/plan add a compact message mode".to_string();
    app.submit_input();

    // /plan is a one-shot, not a resumable improve/refactor loop.
    assert_eq!(app.improve_mode, None);
    assert!(app.is_processing());

    let msg = app.session.messages.last().expect("missing plan prompt");
    assert!(matches!(
        &msg.content[0],
        ContentBlock::Text { text, .. }
            if text.contains("You are entering planning mode")
                && text.contains("Do NOT implement anything yet")
                && text.contains("```plan")
                && text.contains("`todo`")
                && text.contains("Goal: add a compact message mode")
    ));

    let display = app
        .display_messages()
        .last()
        .expect("missing plan launch notice");
    assert!(
        display
            .content
            .contains("Planning add a compact message mode")
    );
}

#[test]
fn test_plan_command_without_goal_plans_current_focus() {
    let mut app = create_test_app();
    app.input = "/plan".to_string();
    app.submit_input();

    assert_eq!(app.improve_mode, None);
    assert!(app.is_processing());

    let msg = app.session.messages.last().expect("missing plan prompt");
    assert!(matches!(
        &msg.content[0],
        ContentBlock::Text { text, .. }
            if text.contains("You are entering planning mode")
                && text.contains("currently in focus in this session")
    ));
}

#[test]
fn test_refactor_plan_command_is_plan_only_and_accepts_focus() {
    let mut app = create_test_app();
    app.input = "/refactor plan command parsing".to_string();
    app.submit_input();

    assert_eq!(app.improve_mode, Some(ImproveMode::RefactorPlan));
    assert_eq!(
        app.session.improve_mode,
        Some(crate::session::SessionImproveMode::RefactorPlan)
    );
    assert!(app.is_processing());

    let msg = app
        .session
        .messages
        .last()
        .expect("missing refactor plan prompt");
    assert!(matches!(
        &msg.content[0],
        ContentBlock::Text { text, .. }
            if text.contains("refactor planning mode")
                && text.contains("This is plan-only mode")
                && text.contains("Focus area: command parsing")
    ));
}

#[test]
fn test_refactor_status_summarizes_current_todos() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        crate::todo::save_todos(
            &app.session.id,
            &[
                crate::todo::TodoItem {
                    lane_after: None,
                    lane_owner: None,
                    stage: None,
                    details: None,
                    group: None,
                    id: "one".to_string(),
                    content: "Split giant module".to_string(),
                    status: "in_progress".to_string(),
                    priority: "high".to_string(),
                    blocked_by: Vec::new(),
                    assigned_to: None,
                    confidence: Some(crate::todo::ConfidenceState::Plausible),
                    completion_confidence: None,
                    confidence_history: Vec::new(),
                    waiting_reason: None,
                    requires_user_auth: None,
                    waiting_on: Vec::new(),
                },
                crate::todo::TodoItem {
                    lane_after: None,
                    lane_owner: None,
                    stage: None,
                    details: None,
                    group: None,
                    id: "two".to_string(),
                    content: "Run review subagent".to_string(),
                    status: "completed".to_string(),
                    priority: "medium".to_string(),
                    blocked_by: Vec::new(),
                    assigned_to: None,
                    confidence: None,
                    completion_confidence: None,
                    confidence_history: Vec::new(),
                    waiting_reason: None,
                    requires_user_auth: None,
                    waiting_on: Vec::new(),
                },
            ],
        )
        .expect("save todos");

        app.improve_mode = Some(ImproveMode::RefactorRun);
        app.input = "/refactor status".to_string();
        app.submit_input();

        let msg = app
            .display_messages()
            .last()
            .expect("missing refactor status");
        assert!(msg.content.contains("Refactor status"));
        assert!(
            msg.content
                .contains("1 incomplete · 1 completed · 0 cancelled")
        );
        assert!(msg.content.contains("Split giant module"));
        assert!(msg.content.contains("confidence plausible"));
    });
}

#[test]
fn test_refactor_resume_uses_saved_mode_and_current_todos() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.session.improve_mode = Some(crate::session::SessionImproveMode::RefactorRun);
        app.session.save().expect("save session");
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                lane_after: None,
                lane_owner: None,
                stage: None,
                details: None,
                group: None,
                id: "resume1".to_string(),
                content: "Extract review prompt builder".to_string(),
                status: "in_progress".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: None,
                completion_confidence: None,
                confidence_history: Vec::new(),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
            }],
        )
        .expect("save todos");

        app.input = "/refactor resume".to_string();
        app.submit_input();

        assert_eq!(app.improve_mode, Some(ImproveMode::RefactorRun));
        assert_eq!(
            app.session.improve_mode,
            Some(crate::session::SessionImproveMode::RefactorRun)
        );
        assert!(app.is_processing());

        let msg = app
            .session
            .messages
            .last()
            .expect("missing refactor resume prompt");
        assert!(matches!(
            &msg.content[0],
            ContentBlock::Text { text, .. }
                if text.contains("Resume refactor mode")
                    && text.contains("Extract review prompt builder")
        ));
    });
}

#[test]
fn test_fix_resets_provider_session() {
    let mut app = create_test_app();
    app.provider_session_id = Some("provider-session".to_string());
    app.session.provider_session_id = Some("provider-session".to_string());
    app.last_stream_error = Some("Stream error: context window exceeded".to_string());

    app.input = "/fix".to_string();
    app.submit_input();

    assert!(app.provider_session_id.is_none());
    assert!(app.session.provider_session_id.is_none());

    let msg = app
        .display_messages()
        .last()
        .expect("missing /fix response");
    assert_eq!(msg.role, "system");
    assert!(msg.content.contains("Fix Results"));
    assert!(msg.content.contains("Reset provider session resume state"));
}

#[test]
fn test_turn_error_restores_prompt_to_input() {
    let mut app = create_test_app();
    // Simulate a submitted prompt that started a turn.
    app.last_submitted_input = Some("explain this bug".to_string());
    app.input.clear();

    app.handle_turn_error("Token refresh needed");

    // The typed prompt should be restored to the input box so it is not lost.
    assert_eq!(app.input, "explain this bug");
    // And the saved copy is consumed once restored.
    assert!(app.last_submitted_input.is_none());
}

#[test]
fn test_turn_error_does_not_clobber_new_input() {
    let mut app = create_test_app();
    app.last_submitted_input = Some("old prompt".to_string());
    // User already started typing a new prompt.
    app.input = "new prompt".to_string();

    app.handle_turn_error("Token refresh needed");

    // We must not overwrite text the user already started.
    assert_eq!(app.input, "new prompt");
}

#[test]
fn test_account_picker_includes_all_configured_credentials_even_excluded_and_manual() {
    with_temp_jcode_home(|| {
        let _env_guard = EnvRestoreGuard::capture([
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENROUTER_API_KEY",
            "COPILOT_GITHUB_TOKEN",
            "GROQ_API_KEY",
        ]);
        for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENROUTER_API_KEY"] {
            crate::env::set_var(key, "picker-test-secret-api-key");
        }
        crate::env::set_var("COPILOT_GITHUB_TOKEN", "picker-test-secret-device-token");
        crate::env::set_var("GROQ_API_KEY", "picker-test-secret-compatible-key");
        crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
            label: "work".into(),
            access_token: "picker-test-secret-oauth-access".into(),
            refresh_token: "picker-test-secret-oauth-refresh".into(),
            id_token: None,
            account_id: None,
            expires_at: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            email: None,
        })
        .unwrap();
        crate::auth::google::save_tokens(&crate::auth::google::GoogleTokens {
            access_token: "picker-test-secret-google-access".into(),
            refresh_token: "picker-test-secret-google-refresh".into(),
            expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
            tier: crate::auth::google::GmailAccessTier::Full,
            email: None,
            services: vec![crate::auth::google::GoogleService::Gmail],
            credentials: None,
        })
        .unwrap();
        crate::auth::account_pool::AccountPool {
            members: vec![],
            excluded: vec![
                "openai-api".into(),
                "copilot".into(),
                "google".into(),
                "groq".into(),
            ],
            ..Default::default()
        }
        .save()
        .unwrap();
        crate::auth::AuthStatus::invalidate_cache();

        let mut app = create_test_app();
        app.input = "/account".to_string();
        app.submit_input();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        for provider_id in [
            "openai-api",
            "anthropic-api",
            "openrouter",
            "copilot",
            "google",
            "groq",
        ] {
            let entry = picker
                .entries
                .iter()
                .find(|entry| {
                    matches!(
                        entry.action,
                        crate::tui::PickerAction::Login(provider) if provider.id == provider_id
                    )
                })
                .unwrap_or_else(|| panic!("missing configured {provider_id}"));
            assert_eq!(entry.options[0].api_method, "configured");
        }
        assert!(
            !picker
                .entries
                .iter()
                .any(|entry| entry.name == "account center")
        );
        assert!(!picker.entries.iter().any(|entry| matches!(entry.action,
            crate::tui::PickerAction::Login(provider) if provider.id == "auto-import"
        )));
        assert!(!format!("{:?}", picker.entries).contains("picker-test-secret"));
        let status = crate::auth::AuthStatus::check_fast();
        for entry in &picker.entries {
            if let crate::tui::PickerAction::Login(provider) = entry.action {
                assert!(
                    status.assessment_for_provider(provider).is_configured(),
                    "unconfigured provider {} should not be offered",
                    provider.id
                );
            }
        }
        let api_row = picker
            .entries
            .iter()
            .position(|entry| {
                matches!(entry.action,
                    crate::tui::PickerAction::Login(provider) if provider.id == "openai-api"
                )
            })
            .unwrap();
        let new_row = picker
            .entries
            .iter()
            .position(|entry| entry.name == "new Claude account")
            .unwrap();
        assert!(
            api_row < new_row,
            "credentials must precede management actions"
        );

        // A local shared-daemon client must retain its local credential
        // inventory, even though it uses the same wire client as SSH.
        app.is_remote = true;
        for (name, credential, expected) in [
            (
                "OpenAI",
                Some(jcode_provider_core::ResolvedCredential::ApiKey),
                "openai-api",
            ),
            ("Groq", None, "groq"),
        ] {
            app.remote_provider_name = Some(name.into());
            app.remote_resolved_credential = credential;
            app.open_account_picker(None);
            let picker = app.inline_interactive_state.as_ref().unwrap();
            let selected = &picker.entries[picker.selected];
            assert!(selected.is_current);
            assert!(matches!(selected.action,
                crate::tui::PickerAction::Login(provider) if provider.id == expected
            ));
        }
        app.is_remote = false;

        for (scope, expected, unexpected) in [
            ("claude", "anthropic-api", "openai-api"),
            ("openai", "openai-api", "anthropic-api"),
        ] {
            app.open_account_picker(Some(scope));
            let entries = &app.inline_interactive_state.as_ref().unwrap().entries;
            assert!(entries.iter().any(|entry| matches!(entry.action,
                crate::tui::PickerAction::Login(provider) if provider.id == expected
            )));
            assert!(!entries.iter().any(|entry| matches!(entry.action,
                crate::tui::PickerAction::Login(provider) if provider.id == unexpected
            )));
            assert!(!entries.iter().any(|entry| entry.name == "account center"));
        }
    });
}
