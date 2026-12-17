fn with_ssh_remote_test_home(f: impl FnOnce()) {
    let thread = std::thread::current();
    let test_name = thread.name().expect("named test thread");
    if super::commands_dispatch::ssh_test_runs_in_child(test_name) {
        return;
    }
    with_temp_jcode_home(|| {
        struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    if let Some(value) = value {
                        crate::env::set_var(key, value);
                    } else {
                        crate::env::remove_var(key);
                    }
                }
            }
        }
        let _restore = RestoreEnv(
            [
                "JCODE_SSH_REMOTE",
                "JCODE_SOCKET",
                "JCODE_SELFDEV",
                "JCODE_CLOUD_HANDOFF_PREVIEW_SESSION",
                "JCODE_CLOUD_CONTINUE_MESSAGE",
            ]
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect(),
        );
        crate::env::set_var("JCODE_SSH_REMOTE", "test-remote");
        crate::env::remove_var("JCODE_SELFDEV");
        f();
    });
}

#[test]
fn ssh_cloud_handoff_previews_matching_transcript_once() {
    with_ssh_remote_test_home(|| {
        let mut local = crate::session::Session::create(None, None);
        local.add_message(
            crate::message::Role::User,
            vec![crate::message::ContentBlock::Text {
                text: "conversation before cloud handoff".into(),
                cache_control: None,
            }],
        );
        local.model = Some("gpt-5.4".into());
        local.save().expect("save handoff source");
        crate::env::set_var("JCODE_CLOUD_HANDOFF_PREVIEW_SESSION", &local.id);
        let app = App::new_for_remote(Some(local.id.clone()));
        assert!(app.display_messages().iter().any(|message| {
            message
                .content
                .contains("conversation before cloud handoff")
        }));
        assert!(app.session.messages.is_empty());
        assert!(app.session.working_dir.is_none());
        assert!(app.remote_startup_phase.is_some());
        assert_eq!(
            app.effective_remote_provider_model().as_deref(),
            Some("gpt-5.4")
        );
        assert!(jcode_env::var_os("JCODE_CLOUD_HANDOFF_PREVIEW_SESSION").is_none());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
        let frame_text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            frame_text.contains("conversation before cloud handoff"),
            "{frame_text}"
        );
        assert!(!frame_text.contains("loading session"), "{frame_text}");

        let ordinary_resume = App::new_for_remote(Some(local.id.clone()));
        assert!(ordinary_resume.display_messages().is_empty());
        crate::env::set_var("JCODE_CLOUD_HANDOFF_PREVIEW_SESSION", "another-session");
        let mismatched = App::new_for_remote(Some(local.id));
        assert!(mismatched.display_messages().is_empty());
    });
}

#[test]
fn ssh_remote_startup_ignores_colliding_local_session_and_onboarding() {
    with_ssh_remote_test_home(|| {
        let mut local = crate::session::Session::create(None, None);
        local.add_message(
            crate::message::Role::User,
            vec![crate::message::ContentBlock::Text {
                text: "local-only secret".into(),
                cache_control: None,
            }],
        );
        local.save().expect("save local collision");
        let app = App::new_for_remote(Some(local.id.clone()));
        assert!(app.display_messages().is_empty());
        assert_eq!(app.resume_session_id.as_deref(), Some(local.id.as_str()));
        assert!(app.remote_session_id.is_none());
        assert!(!app.onboarding_welcome_active());
        assert!(app.suggestion_prompts().is_empty());
        assert!(app.onboarding_startup_checked);
        assert!(!app.auto_server_reload);
        assert_eq!(
            app.server_display_name().as_deref(),
            Some("SSH test-remote")
        );
        assert!(super::prompt_history::history_file_path().is_none());
        let error = super::helpers::open_path_or_url_detached("/remote/file.md").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("remote file opening is unavailable")
        );
        assert_eq!(crate::tui::subscribe_metadata(None).0, None);
        assert_eq!(
            crate::tui::subscribe_metadata(Some("/remote/project"))
                .0
                .as_deref(),
            Some("/remote/project")
        );
    });
}

#[test]
fn ssh_remote_subscribe_keeps_remote_only_id_and_filters_control_done() {
    with_ssh_remote_test_home(|| {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("ssh.sock");
            crate::server::set_socket_path(socket.to_str().unwrap());
            #[allow(unused_mut)]
            let mut listener = crate::transport::Listener::bind(&socket).unwrap();
            let connecting = tokio::spawn(async { crate::tui::backend::RemoteConnection::connect_with_session(
                Some("remote-only-session"), Some("ssh-client"), true, None, false,
                Some("/remote/project"),
            ).await.unwrap() });
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let crate::protocol::Request::Ping { id: ping_id } = serde_json::from_str(&line).unwrap() else {
                panic!("SSH bootstrap must verify daemon readiness before Subscribe");
            };
            assert!(!connecting.is_finished());
            writer.write_all(format!("{{\"type\":\"pong\",\"id\":{ping_id},\"native_ssh_protocol\":1}}\n").as_bytes()).await.unwrap();
            let mut connection = connecting.await.unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let request: crate::protocol::Request = serde_json::from_str(&line).unwrap();
            let id = match request {
                crate::protocol::Request::Subscribe {
                    id, target_session_id, client_has_local_history, continue_on_disconnect,
                    working_dir, terminal_env, supports_decisions, ..
                } => {
                    assert_eq!(target_session_id.as_deref(), Some("remote-only-session"));
                    assert!(!client_has_local_history);
                    assert!(continue_on_disconnect);
                    assert!(terminal_env.is_empty());
                    assert_eq!(working_dir.as_deref(), Some("/remote/project"));
                    // The TUI renders the ask_user chooser: it must always
                    // opt in so the daemon wires the decision channel.
                    assert!(supports_decisions);
                    assert!(id >= 1_u64 << 62);
                    id
                }
                other => panic!("expected Subscribe, got {other:?}"),
            };
            let events = format!(
                "{{\"type\":\"done\",\"id\":{id}}}\n{{\"type\":\"done\",\"id\":{id}}}\n{{\"type\":\"text_delta\",\"text\":\"remote progress\"}}\n"
            );
            writer.write_all(events.as_bytes()).await.unwrap();
            assert!(matches!(connection.next_event().await,
                crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::TextDelta { text })
                if text == "remote progress"));
        });
    });
}

#[test]
fn ssh_remote_reconnect_waits_for_authoritative_history_without_local_reload() {
    with_ssh_remote_test_home(|| {
        let mut app = App::new_for_remote(Some("remote-only-session".into()));
        app.remote_session_id = Some("remote-only-session".into());
        app.push_display_message(DisplayMessage::system("stale local display"));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let mut state = super::remote::RemoteRunState {
                reconnect_attempts: 1,
                server_reload_in_progress: true,
                ..Default::default()
            };
            assert!(!super::remote::reload_handoff_active(&state));
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            super::remote::handle_post_connect(
                &mut app,
                &mut terminal,
                &mut remote,
                &mut state,
                Some("remote-only-session"),
            )
            .await
            .unwrap();
            assert!(!app.should_quit);
            assert!(app.reload_requested.is_none());
            assert!(!remote.has_loaded_history());
            assert_eq!(
                app.remote_startup_phase,
                Some(super::RemoteStartupPhase::LoadingSession)
            );
        });
    });
}

#[test]
fn ssh_remote_history_is_authoritative_even_when_empty_or_server_version_differs() {
    with_ssh_remote_test_home(|| {
        let mut app = App::new_for_remote(Some("remote-only-session".into()));
        app.remote_session_id = Some("remote-only-session".into());
        app.push_display_message(DisplayMessage::system("stale transcript"));
        app.streaming.streaming_text = "stale partial answer".into();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let event = crate::protocol::ServerEvent::History {
            id: 1,
            session_id: "remote-only-session".into(),
            messages: vec![],
            messages_base_count: None,
            images_unchanged: false,
            images: vec![],
            provider_name: Some("remote-provider".into()),
            provider_model: Some("remote-model".into()),
            subagent_model: None,
            agent_model_overrides: Default::default(),
            autoreview_enabled: Some(false),
            autojudge_enabled: Some(false),
            available_models: vec![],
            available_model_routes: vec![],
            mcp_servers: vec![],
            skills: vec![],
            total_tokens: None,
            token_usage_totals: None,
            all_sessions: vec![],
            client_count: None,
            is_canary: Some(false),
            reload_recovery: None,
            server_version: Some("v0.0.1".into()),
            server_name: Some("remote-daemon".into()),
            server_icon: None,
            server_has_update: Some(true),
            was_interrupted: None,
            connection_type: None,
            status_detail: None,
            upstream_provider: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
            service_tier: None,
            available_service_tiers: None,
            compaction_mode: crate::config::CompactionMode::Reactive,
            activity: None,
            side_panel: crate::side_panel::SidePanelSnapshot::default(),
            applets: Default::default(),
        };
        app.handle_server_event(event, &mut remote);
        assert!(remote.has_loaded_history());
        assert!(!app.pending_server_reload);
        assert!(app.display_messages().is_empty());
        assert!(app.streaming.streaming_text.is_empty());
        assert_eq!(app.remote_provider_model.as_deref(), Some("remote-model"));
    });
}

#[test]
fn ssh_remote_header_guides_remote_login_and_hides_local_scheduler() {
    with_ssh_remote_test_home(|| {
        let mut app = App::new_for_remote(None);
        app.session.model = Some("laptop-only-model".into());
        assert!(app.effective_remote_provider_model().is_none());
        assert_eq!(app.remote_effort_identity(), (None, None));
        assert!(app.remote_reasoning_effort_hint().is_none());
        app.remote_provider_name = Some("remote-provider".into());
        app.remote_provider_model = Some("remote-model".into());
        app.remote_skills = vec!["remote-only-skill".into()];
        let (persistent, secondary) = crate::tui::ui::header::build_header_sections(&app, 100);
        let text = persistent
            .iter()
            .chain(secondary.iter())
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("/login to authenticate on test-remote"),
            "{text}"
        );
        assert!(!text.contains("/login to add provider"), "{text}");
        assert!(
            !text.contains('○'),
            "must not claim an empty remote credential inventory: {text}"
        );
        assert_eq!(crate::tui::TuiState::provider_model(&app), "remote-model");
        assert_eq!(crate::tui::TuiState::provider_name(&app), "remote-provider");
        assert!(text.contains("/remote-only-skill"), "{text}");
        app.remote_skills.clear();
        assert!(crate::tui::TuiState::available_skills(&app).is_empty());
        assert!(super::helpers::gather_ambient_info(false).is_none());
        assert!(super::helpers::gather_ambient_info(true).is_none());
        let info = crate::tui::TuiState::info_widget_data(&app);
        assert!(info.ambient_info.is_none());
        assert!(info.git_info.is_none());
        assert!(crate::tui::scheduled_notification_text(info.ambient_info.as_ref()).is_none());
    });
}

#[test]
fn antigravity_remote_effort_helpers_and_event_sync_sibling_model() {
    with_ssh_remote_test_home(|| {
        let mut app = App::new_for_remote(None);
        app.remote_provider_name = Some("antigravity".to_string());
        app.remote_provider_model = Some("gemini-4-neon-low".to_string());
        let route = |model: &str| crate::provider::ModelRoute {
            model: model.to_string(),
            provider: "Antigravity".to_string(),
            api_method: "antigravity-https".to_string(),
            available: true,
            detail: String::new(),
            cheapness: None,
            usage: None,
        };
        app.remote_model_options = vec![
            route("gemini-4-neon-low"),
            route("gemini-4-neon-medium"),
            route("gemini-4-neon-high"),
            route("gemini-4-neon-xhigh"),
            route("gemini-3-flash"),
        ];

        assert_eq!(
            app.remote_available_efforts(),
            ["low", "medium", "high", "xhigh", "swarm"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(app.remote_reasoning_effort_hint().as_deref(), Some("low"));

        let mut remote = crate::tui::backend::ReplayRemoteState::default();
        app.handle_server_event(
            crate::protocol::ServerEvent::ReasoningEffortChanged {
                id: 42,
                effort: Some("high".to_string()),
                model: Some("gemini-4-neon-high".to_string()),
                error: None,
            },
            &mut remote,
        );

        assert_eq!(app.remote_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            app.remote_provider_model.as_deref(),
            Some("gemini-4-neon-high")
        );
        assert_eq!(app.session.model.as_deref(), Some("gemini-4-neon-high"));

        // Non-effort Antigravity model exposes no reasoning efforts
        app.remote_provider_model = Some("gemini-3-flash".to_string());
        app.remote_reasoning_effort = None;
        assert!(app.remote_available_efforts().is_empty());
        assert_eq!(app.remote_reasoning_effort_hint(), None);
    });
}
