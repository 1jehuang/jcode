use crate::tui::session_picker;

fn resume_intent_session(id: &str, working_dir: &str, age: i64) -> session_picker::SessionInfo {
    let now = chrono::Utc::now();
    session_picker::SessionInfo {
        id: id.into(),
        parent_id: None,
        short_name: id.into(),
        icon: "x".into(),
        title: "metadata".into(),
        message_count: 1,
        user_message_count: 1,
        assistant_message_count: 0,
        created_at: now,
        last_message_time: now - chrono::Duration::minutes(age),
        last_active_at: None,
        working_dir: Some(working_dir.into()),
        model: None,
        provider_key: None,
        is_canary: false,
        is_debug: false,
        saved: false,
        save_label: None,
        status: jcode_session_types::SessionStatus::Closed,
        needs_catchup: false,
        estimated_tokens: 1,
        first_user_prompt: None,
        messages_preview: Vec::new(),
        search_index: id.into(),
        server_name: None,
        server_icon: None,
        source: session_picker::SessionSource::Jcode,
        resume_target: session_picker::ResumeTarget::JcodeSession {
            session_id: id.into(),
        },
        external_path: None,
        user_intention: None,
        todo_statuses: Vec::new(),
    }
}

#[test]
fn resume_selection_intent_survives_actual_cached_to_fresh_callback() {
    for interaction in [
        "untouched",
        "empty_up",
        "empty_down",
        "boundary",
        "return",
        "typed",
        "marked",
        "unmarked",
    ] {
        with_temp_jcode_home(|| {
            let _scope = EnvRestoreGuard::capture(["JCODE_RESUME_PROJECT_SCOPE"]);
            crate::env::set_var("JCODE_RESUME_PROJECT_SCOPE", "true");
            crate::config::invalidate_config_cache();
            let mut app = create_test_app();
            let first = resume_intent_session("outside_first", "/work/elsewhere", 1);
            let second = resume_intent_session("outside_second", "/work/elsewhere", 2);
            let mut picker = session_picker::SessionPicker::loading();
            picker.set_current_dir(Some("/work/project".into()));
            picker.activate_search();
            app.session_picker_mode = SessionPickerMode::Resume;
            app.session_picker_overlay = Some(RefCell::new(picker));
            let (tx, rx) = std::sync::mpsc::channel();
            app.pending_session_picker_load = Some(PendingSessionPickerLoad { receiver: rx });
            tx.send(session_picker::SessionListUpdate::Cached((
                Vec::new(),
                if interaction.starts_with("empty_") {
                    Vec::new()
                } else {
                    vec![first.clone(), second.clone()]
                },
            )))
            .unwrap();
            assert!(app.poll_session_picker_load());
            match interaction {
                "boundary" | "empty_up" => {
                    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                }
                "empty_down" => {
                    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
                }
                "return" => {
                    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
                    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                }
                "typed" => {
                    for c in "outside_first".chars() {
                        app.handle_key(KeyCode::Char(c), KeyModifiers::NONE)
                            .unwrap();
                    }
                }
                "marked" | "unmarked" => {
                    app.session_picker_overlay
                        .as_ref()
                        .unwrap()
                        .borrow_mut()
                        .search_active = false;
                    for _ in 0..if interaction == "marked" { 1 } else { 2 } {
                        app.handle_key(KeyCode::Char(' '), KeyModifiers::NONE)
                            .unwrap();
                    }
                }
                _ => {}
            }
            tx.send(session_picker::SessionListUpdate::Fresh(Ok((
                Vec::new(),
                vec![
                    resume_intent_session("fresh_project", "/work/project", 0),
                    second,
                    first,
                ],
            ))))
            .unwrap();
            assert!(app.poll_session_picker_load());
            assert!(app.pending_session_picker_load.is_none());
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                terminal
                    .draw(|frame| {
                        app.session_picker_overlay
                            .as_ref()
                            .unwrap()
                            .borrow_mut()
                            .render(frame)
                    })
                    .unwrap();
                if app
                    .session_picker_overlay
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .selected_session()
                    .is_some()
                    || Instant::now() >= deadline
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let automatic = interaction == "untouched" || interaction.starts_with("empty_");
            if automatic {
                // A scoped single-row result cannot navigate into another project.
                app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
            }
            let expected = if automatic {
                "fresh_project"
            } else {
                "outside_first"
            };
            assert_eq!(
                app.session_picker_overlay
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .selected_session()
                    .map(|s| s.id.as_str()),
                Some(expected),
                "{interaction}"
            );
        });
    }
}
