// Regression tests for issue #438: in remote sessions, the runtime model
// picker preview advertises Ctrl+N (toggle favorite) and Ctrl+O (set default),
// but the remote key path never routed those chords to
// `model_picker_preview_hotkey`. They fell through to the remote global
// Ctrl-key handling and were swallowed as unrecognized hotkeys.

fn remote_model_picker_preview_state() -> crate::tui::InlineInteractiveState {
    crate::tui::InlineInteractiveState {
        kind: crate::tui::PickerKind::Model,
        filtered: vec![0],
        entries: vec![crate::tui::PickerEntry {
            model_variants: Vec::new(),
            name: "gpt-5.5".to_string(),
            options: vec![crate::tui::PickerOption {
                provider: "OpenAI".to_string(),
                api_method: "openai-api".to_string(),
                available: true,
                detail: String::new(),
                estimated_reference_cost_micros: None,
            }],
            action: crate::tui::PickerAction::Model,
            selected_option: 0,
            is_current: false,
            is_default: false,
            is_favorite: false,
            recommended: false,
            recommendation_rank: usize::MAX,
            usage_score: 0,
            old: false,
            created_date: None,
            effort: None,
        }],
        selected: 0,
        column: 0,
        filter: String::new(),
        preview: true,
    }
}

#[test]
fn test_remote_model_picker_preview_ctrl_n_toggles_favorite() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.inline_interactive_state = Some(remote_model_picker_preview_state());

        rt.block_on(app.handle_remote_key(KeyCode::Char('n'), KeyModifiers::CONTROL, &mut remote))
            .expect("Ctrl+N should be handled in the remote path");

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("picker preview should stay open after Ctrl+N");
        assert!(picker.preview, "picker should remain in preview mode");
        assert!(
            picker.entries[0].is_favorite,
            "Ctrl+N must toggle the selected model as a favorite in remote sessions"
        );
        assert!(
            app.status_notice()
                .is_some_and(|notice| notice.contains("Favorited")),
            "favorite toggle should surface a status notice, got: {:?}",
            app.status_notice()
        );

        // Toggling again must unfavorite, proving the chord is consumed by the
        // picker on every press instead of falling through once.
        rt.block_on(app.handle_remote_key(KeyCode::Char('n'), KeyModifiers::CONTROL, &mut remote))
            .expect("second Ctrl+N should be handled in the remote path");
        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("picker preview should stay open");
        assert!(!picker.entries[0].is_favorite);
    });
}

#[test]
fn test_remote_model_picker_preview_ctrl_o_sets_default() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.inline_interactive_state = Some(remote_model_picker_preview_state());

        rt.block_on(app.handle_remote_key(KeyCode::Char('o'), KeyModifiers::CONTROL, &mut remote))
            .expect("Ctrl+O should be handled in the remote path");

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("picker preview should stay open after Ctrl+O");
        assert!(picker.preview, "picker should remain in preview mode");
        assert!(
            picker.entries[0].is_default,
            "Ctrl+O must mark the selected model as the default in remote sessions"
        );
        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.content.contains("Saved default model")),
            "setting the default should confirm with a system message"
        );
    });
}

#[test]
fn test_model_picker_model_first_preview_cycles_connection_and_effort_without_editing_input() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let mut picker = remote_model_picker_preview_state();
        picker.entries[0].options.push(crate::tui::PickerOption {
            provider: "OpenAI subscription".into(),
            api_method: "openai-oauth".into(),
            available: true,
            detail: String::new(),
            estimated_reference_cost_micros: None,
        });
        picker.entries[0].effort = Some("high".into());
        app.is_remote = true;
        app.input = "/model gpt".into();
        app.cursor_pos = app.input.len();
        app.inline_interactive_state = Some(picker);
        rt.block_on(app.handle_remote_key(KeyCode::Right, KeyModifiers::CONTROL, &mut remote))
            .unwrap();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.entries[0].selected_option, 1);
        assert_eq!(app.input, "/model gpt");
        let previous_effort = picker.entries[0].effort.clone();
        rt.block_on(app.handle_remote_key(KeyCode::Char('e'), KeyModifiers::CONTROL, &mut remote))
            .unwrap();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_ne!(picker.entries[0].effort, previous_effort);
        assert!(picker.preview);
        assert_eq!(app.input, "/model gpt");
        assert!(app.pending_model_switch.is_none(), "cycling must not apply");
    });
}

#[test]
fn test_model_picker_model_first_enter_applies_selected_route_and_effort_immediately() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        let mut picker = remote_model_picker_preview_state();
        picker.preview = false;
        picker.entries[0].options.push(crate::tui::PickerOption {
            provider: "OpenAI".into(),
            api_method: "openai-oauth".into(),
            available: true,
            detail: String::new(),
            estimated_reference_cost_micros: None,
        });
        picker.entries[0].selected_option = 1;
        picker.entries[0].effort = Some("high".into());
        app.inline_interactive_state = Some(picker);
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.inline_interactive_state.is_none(),
            "Enter applies, not another column"
        );
        assert_eq!(app.pending_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            app.pending_route_selection.as_ref().unwrap().api_method,
            "openai-oauth"
        );
        assert!(
            app.pending_model_switch
                .as_deref()
                .unwrap()
                .contains("gpt-5.5")
        );
    });
}

#[test]
fn test_model_picker_model_first_unavailable_connection_keeps_picker_open() {
    let mut app = create_test_app();
    let mut picker = remote_model_picker_preview_state();
    picker.preview = false;
    picker.entries[0].options[0].available = false;
    picker.entries[0].options[0].detail = "credentials expired".into();
    app.inline_interactive_state = Some(picker);
    app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
        .unwrap();
    assert!(app.inline_interactive_state.is_some());
    assert!(app.pending_model_switch.is_none());
    assert!(app.status_notice().unwrap().contains("credentials expired"));
}

#[test]
fn test_model_picker_model_first_refresh_preserves_model_connection_effort_and_filter() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_model = Some("gpt-5.5".into());
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_reasoning_effort = Some("high".into());
        app.remote_available_entries = vec!["gpt-5.5".into(), "gpt-5.4".into()];
        app.remote_model_options = ["gpt-5.5", "gpt-5.4"]
            .into_iter()
            .flat_map(|model| {
                ["openai-oauth", "openai-api-key"]
                    .into_iter()
                    .map(move |method| crate::provider::ModelRoute {
                        model: model.into(),
                        provider: "OpenAI".into(),
                        api_method: method.into(),
                        available: true,
                        detail: String::new(),
                        cheapness: None,
                    })
            })
            .collect();
        app.open_model_picker();
        let picker = app.inline_interactive_state.as_mut().unwrap();
        assert_eq!(picker.entries.len(), 2, "only one row per model");
        assert!(picker.entries.iter().all(|entry| entry.options.len() == 2));
        picker.filter = "gpt".into();
        App::apply_inline_interactive_filter(picker);
        picker.selected = picker
            .filtered
            .iter()
            .position(|&i| picker.entries[i].name == "gpt-5.4")
            .unwrap();
        let row = picker.selected_entry_mut().unwrap();
        row.selected_option = row
            .options
            .iter()
            .position(|r| r.api_method == "openai-api-key")
            .unwrap();
        row.effort = Some("low".into());
        app.remote_model_options.reverse();
        app.invalidate_model_picker_cache();
        app.refresh_open_model_picker_after_catalog_update();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        let row = picker.selected_entry().unwrap();
        assert_eq!(picker.filter, "gpt");
        assert_eq!(row.name, "gpt-5.4");
        assert_eq!(row.active_option().unwrap().api_method, "openai-api-key");
        assert_eq!(row.effort.as_deref(), Some("low"));
    });
}

#[test]
fn test_model_picker_agent_choice_can_cycle_connection_and_effort() {
    let mut app = create_test_app();
    let mut picker = remote_model_picker_preview_state();
    picker.preview = false;
    picker.entries[0].action = crate::tui::PickerAction::AgentModelChoice {
        target: crate::tui::AgentModelTarget::Swarm,
        clear_override: false,
    };
    picker.entries[0].options.push(crate::tui::PickerOption {
        provider: "OpenAI".into(),
        api_method: "openai-oauth".into(),
        available: true,
        detail: String::new(),
        estimated_reference_cost_micros: None,
    });
    picker.entries[0].effort = Some("high".into());
    app.inline_interactive_state = Some(picker);
    app.handle_inline_interactive_key(KeyCode::Right, KeyModifiers::NONE)
        .unwrap();
    assert_eq!(
        app.inline_interactive_state.as_ref().unwrap().entries[0].selected_option,
        1
    );
    app.handle_inline_interactive_key(KeyCode::Char('e'), KeyModifiers::CONTROL)
        .unwrap();
    assert_ne!(
        app.inline_interactive_state.as_ref().unwrap().entries[0]
            .effort
            .as_deref(),
        Some("high")
    );
    assert!(app.pending_model_switch.is_none());
}
