#[test]
fn test_model_picker_preview_arrow_keys_navigate() {
    let mut app = create_test_app();
    configure_test_remote_models(&mut app);

    // Type /model to open preview
    for c in "/model".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("model picker preview should be open");
    assert!(picker.preview);
    let initial_selected = picker.selected;

    // Down arrow should navigate in preview mode
    app.handle_key(KeyCode::Down, KeyModifiers::empty())
        .unwrap();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("picker should still be open");
    assert!(picker.preview, "should remain in preview mode");
    assert_eq!(picker.selected, initial_selected + 1);

    // Up arrow should navigate back
    app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("picker should still be open");
    assert!(picker.preview, "should remain in preview mode");
    assert_eq!(picker.selected, initial_selected);

    // Opening the preview should place the cursor in the model filter argument.
    assert_eq!(app.input(), "/model ");
}

#[test]
fn test_model_picker_orders_by_release_before_usage_and_keeps_exact_search() {
    with_temp_jcode_home(|| {
        let _namespace = EnvRestoreGuard::set("JCODE_OPENROUTER_CACHE_NAMESPACE", "openrouter");
        let cache = crate::storage::jcode_dir().unwrap().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        // Different releases within one month, deliberately out of version order.
        let catalog = serde_json::json!({
            "cached_at": chrono::Utc::now().timestamp(),
            "models": [
                {"id": "openai/gpt-7", "created": 1735689600},
                {"id": "openai/gpt-7.3", "created": 1735776000},
                {"id": "openai/gpt-7.2", "created": 1735862400},
                {"id": "openai/gpt-7.4", "created": 1735948800}
            ]
        });
        std::fs::write(cache.join("openrouter_models.json"), catalog.to_string()).unwrap();

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("Copilot".into());
        app.remote_provider_model = Some("current-model".into());
        app.remote_model_options = ["gpt-7", "gpt-7.3", "gpt-7.4", "current-model", "gpt-7.2"]
            .into_iter()
            .map(|model| crate::provider::ModelRoute {
                model: model.into(),
                provider: "Copilot".into(),
                api_method: "copilot".into(),
                available: model != "gpt-7.4",
                usage: (model == "gpt-7").then_some(jcode_provider_core::ModelUsage {
                    count: 1000,
                    ..Default::default()
                }),
                detail: String::new(),
                cheapness: None,
            })
            .collect();

        let mut preview = |input: &str| {
            app.input = input.into();
            app.cursor_pos = app.input.len();
            app.sync_model_picker_preview_from_input();
            let picker = app.inline_interactive_state.as_ref().unwrap();
            picker
                .filtered
                .iter()
                .map(|&i| picker.entries[i].name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            preview("/model"),
            ["current-model", "gpt-7.2", "gpt-7.3", "gpt-7", "gpt-7.4"]
        );
        assert_eq!(
            preview("/model gpt"),
            ["gpt-7.2", "gpt-7.3", "gpt-7", "gpt-7.4"]
        );
        assert_eq!(preview("/model gpt-7")[0], "gpt-7");

        // Explicitly pinning that older release must still take precedence.
        app.handle_inline_interactive_key(KeyCode::Char('n'), KeyModifiers::CONTROL)
            .unwrap();
        app.inline_interactive_state = None;
        app.open_model_picker();
        let entries = &app.inline_interactive_state.as_ref().unwrap().entries;
        assert!(entries[0].is_current);
        assert!(entries[1].is_favorite);
        assert_eq!(entries[1].name, "gpt-7");
        assert_eq!(entries[2].name, "gpt-7.2");
    });
}

#[test]
fn test_model_picker_offline_orders_efforts_by_numeric_generation() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        let mut older = openai_oauth_route("gpt-7.9");
        older.usage = Some(jcode_provider_core::ModelUsage {
            count: 1000,
            ..Default::default()
        });
        app.remote_model_options = vec![
            older,
            openai_oauth_route("gpt-7.10"),
            openai_oauth_route("gpt-7"),
        ];
        app.open_model_picker();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        let mut names: Vec<_> = picker
            .entries
            .iter()
            .map(|entry| {
                assert!(entry.effort.is_none());
                assert!(
                    !super::inline_interactive::model_route_effort_levels(
                        &entry.name,
                        entry.active_option().unwrap()
                    )
                    .is_empty()
                );
                entry.name.as_str()
            })
            .collect();
        names.dedup();
        assert_eq!(names, ["gpt-7.10", "gpt-7.9", "gpt-7"]);
    });
}

#[test]
fn test_model_picker_api_preview_shows_each_route_once_and_keeps_current_effort() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("serverless".into());
        app.remote_provider_model = Some("gpt-6.3-astra".into());
        app.remote_reasoning_effort = Some("persistent".into());
        app.session.pin_route("openai-api".into());
        app.remote_model_options = [
            "gpt-5-search-api-2025-10-14",
            "gpt-5-search-api",
            "gpt-6.3-astra",
        ]
        .into_iter()
        .map(|model| crate::provider::ModelRoute {
            provider: "OpenAI (API key)".into(),
            ..crate::provider::build_openai_api_key_route(
                model,
                true,
                "serverless: OpenAI (API key)",
            )
        })
        .collect();
        app.remote_model_options.push(crate::provider::ModelRoute {
            api_method: "openai-oauth@work".into(),
            ..openai_oauth_route("gpt-6.3-astra")
        });

        for c in "/model api".chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::NONE)
                .unwrap();
        }
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert!(picker.preview);
        let rows: Vec<_> = picker
            .filtered
            .iter()
            .map(|&i| picker.entries[i].name.as_str())
            .collect();
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(
            rows.iter()
                .filter(|name| name.starts_with("gpt-5-search-api"))
                .count(),
            2
        );
        assert!(rows.contains(&"gpt-6.3-astra"));

        app.inline_interactive_state = None;
        app.open_model_picker();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.filtered.len(), 4, "keep OAuth and API key separate");
        let active = picker.selected_entry().unwrap();
        assert!(active.is_current);
        assert_eq!(active.options[0].api_method, "openai-api-key");
        assert_eq!(picker.entries.len(), picker.filtered.len());
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        let levels = app.inline_interactive_state.as_ref().unwrap();
        assert!(levels.effort_step.is_some());
        assert_eq!(
            levels.selected_entry().unwrap().effort.as_deref(),
            Some("persistent")
        );

        // The model and effort are unchanged, but a new serving account
        // must get the active row instead of reusing the old cached pin.
        app.inline_interactive_state = None;
        app.confirm_remote_serverless_account(
            jcode_provider_core::ResolvedCredential::Oauth,
            Some("work"),
        );
        app.open_model_picker();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        let active = picker.selected_entry().unwrap();
        assert!(active.is_current);
        assert_eq!(active.options[0].api_method, "openai-oauth@work");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        let levels = app.inline_interactive_state.as_ref().unwrap();
        assert!(levels.effort_step.is_some());
        assert_eq!(
            levels.selected_entry().unwrap().effort.as_deref(),
            Some("persistent")
        );
    });
}

#[test]
fn test_model_picker_effort_query_selects_exact_route_and_level_after_refresh() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_model_options = vec![
            openai_oauth_route("gpt-7.2"),
            crate::provider::build_openai_api_key_route("gpt-7.2", true, ""),
            crate::provider::build_openai_api_key_route("gpt-7.2-mini", true, ""),
        ];
        for c in "/model gpt-7.2 api medium".chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::NONE)
                .unwrap();
        }
        app.invalidate_model_picker_cache();
        app.refresh_open_model_picker_after_catalog_update();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert!(picker.preview);
        assert_eq!(picker.filter, "gpt-7.2 api medium");
        assert_eq!(picker.selected_entry().unwrap().name, "gpt-7.2");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        let route = app.pending_route_selection.as_ref().unwrap();
        assert_eq!(route.model, "gpt-7.2");
        assert_eq!(route.api_method, "openai-api-key");
        assert_eq!(app.pending_reasoning_effort.as_deref(), Some("medium"));
    });
}

#[test]
fn test_open_model_picker_without_routes_shows_actionable_guidance() {
    let mut app = create_test_app();

    app.open_model_picker();
    wait_for_model_picker_load(&mut app);

    assert!(app.inline_interactive_state.is_none());
    assert_eq!(app.status_notice(), Some("No models available".to_string()));

    let last = app.display_messages.last().expect("display message");
    assert_eq!(last.role, "system");
    assert!(last.content.contains("/login"));
    assert!(last.content.contains("/account"));
    assert!(last.content.contains("/model"));
}

#[test]
fn test_remote_model_picker_during_startup_waits_for_session_catalog() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::LoadingSession);
    app.remote_provider_model = Some("gpt-5.6-sol".to_string());
    app.remote_available_entries.clear();
    app.remote_model_options.clear();

    app.open_model_picker();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("loading model picker should be open");
    assert_eq!(picker.entries.len(), 1);
    assert_eq!(picker.entries[0].name, "gpt-5.6-sol");
    assert_eq!(picker.entries[0].options[0].detail, "updating model list…");
}

#[test]
fn test_loading_model_picker_waits_for_a_real_model_before_accepting_enter() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.is_remote = true;
        app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::LoadingSession);
        app.remote_provider_model = None;
        app.input = "/model".to_string();
        app.cursor_pos = app.input.len();
        app.sync_model_picker_preview_from_input();
        assert!(app.inline_interactive_state.as_ref().unwrap().preview);

        for (key, modifiers) in [
            (KeyCode::Char('n'), KeyModifiers::CONTROL),
            (KeyCode::Char('o'), KeyModifiers::CONTROL),
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Enter, KeyModifiers::NONE),
        ] {
            rt.block_on(app.handle_remote_key(key, modifiers, &mut remote))
                .unwrap();
            let picker = app
                .inline_interactive_state
                .as_ref()
                .expect("still loading");
            assert!(picker.selected_entry().is_none());
            assert!(app.pending_model_switch.is_none());
            assert!(app.pending_route_selection.is_none());
            assert!(app.pending_reasoning_effort.is_none());
        }
        assert!(!app.inline_interactive_state.as_ref().unwrap().preview);
        for c in "gpt-5.4".chars() {
            rt.block_on(app.handle_remote_key(KeyCode::Char(c), KeyModifiers::NONE, &mut remote))
                .unwrap();
        }

        // A stale catalog from an older client must not resurrect the label.
        configure_test_remote_models_with_openai_recommendations(&mut app);
        let mut stale = app.remote_model_options[0].clone();
        stale.model = "Loading models…".to_string();
        app.remote_model_options.push(stale);
        app.refresh_open_model_picker_after_catalog_update();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert!(
            !picker
                .entries
                .iter()
                .any(|entry| entry.name.starts_with("Loading models"))
        );
        assert_eq!(picker.filter, "gpt-5.4");
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        assert!(
            app.inline_interactive_state
                .as_ref()
                .unwrap()
                .effort_step
                .is_some()
        );
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        let route = app.pending_route_selection.as_ref().expect("real route");
        assert_eq!(route.model, "gpt-5.4");
        assert!(app.pending_model_switch.is_some());
    });
}

#[test]
fn test_loading_model_picker_does_not_offer_stale_refresh_labels() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.auth_catalog_refresh_pending = true;
        for model in [
            " ",
            "unknown",
            "Loading models…",
            "Refreshing models...",
            "updating model list…",
        ] {
            app.remote_provider_model = Some(model.to_string());
            app.open_model_picker();
            let picker = app.inline_interactive_state.as_ref().unwrap();
            assert!(picker.entries.is_empty(), "{model}");
        }
        app.session
            .agent_model_overrides
            .insert("review".into(), "Loading models…".into());
        app.open_agent_model_picker(crate::tui::AgentModelTarget::Review);
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert!(
            picker
                .entries
                .iter()
                .all(|entry| !jcode_provider_core::is_model_picker_placeholder(&entry.name))
        );
    });
}

/// A large remote catalog must not be expanded on the UI thread: `/model`
/// shows a loading row immediately, the real rows arrive via polling, and the
/// next open is a cache hit with no pending background load.
#[test]
fn test_large_remote_model_picker_builds_off_ui_thread_then_caches() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("openrouter".to_string());
    app.remote_provider_model = Some("model-0".to_string());
    app.remote_available_entries = (0..600).map(|i| format!("model-{i}")).collect();
    app.remote_model_options = app
        .remote_available_entries
        .iter()
        .cloned()
        .map(|model| crate::provider::ModelRoute {
            model,
            provider: "OpenRouter".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        })
        .collect();

    app.open_model_picker();
    assert!(
        app.pending_model_picker_load.is_some(),
        "large catalog should build in the background"
    );
    assert_eq!(
        app.inline_interactive_state
            .as_ref()
            .map(|p| p.entries.len()),
        Some(1),
        "picker should open immediately with a loading row"
    );

    let started = std::time::Instant::now();
    while app.pending_model_picker_load.is_some()
        && started.elapsed() < std::time::Duration::from_secs(10)
    {
        app.poll_model_picker_load();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let picker = app.inline_interactive_state.as_ref().unwrap();
    assert_eq!(picker.entries.len(), 600);
    assert!(picker.entries.iter().all(|entry| {
        !super::inline_interactive::model_route_effort_levels(
            &entry.name,
            entry.active_option().unwrap(),
        )
        .is_empty()
    }));
    assert_eq!(picker.filtered.len(), 600);

    app.inline_interactive_state = None;
    app.open_model_picker();
    assert!(
        app.pending_model_picker_load.is_none(),
        "second open should hit the cache"
    );
    let picker = app.inline_interactive_state.as_ref().unwrap();
    assert_eq!(picker.entries.len(), 600);
    assert_eq!(picker.filtered.len(), 600);
}

include!("model_browser.rs");

include!("model_effort_step.rs");
