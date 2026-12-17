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

        rt.block_on(app.handle_remote_key(
            KeyCode::Char('n'),
            KeyModifiers::CONTROL,
            &mut remote,
        ))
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
        rt.block_on(app.handle_remote_key(
            KeyCode::Char('n'),
            KeyModifiers::CONTROL,
            &mut remote,
        ))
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

        rt.block_on(app.handle_remote_key(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
            &mut remote,
        ))
        .expect("Ctrl+O should be handled in the remote path");

        // Remote Ctrl+O shares the DEFAULT target's staged path: the client
        // asks the server to persist its default, then the picker closes.
        assert!(
            app.pending_route_selection.is_some(),
            "remote Ctrl+O must stage the route for the server default"
        );
        assert!(
            app.inline_interactive_state.is_none(),
            "the picker must close after the staged default save"
        );
        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.content.contains("Default (remote)")),
            "the staged default should confirm what was requested, got: {:?}",
            app.display_messages().last()
        );
    });
}

fn remote_model_picker_focused_state() -> crate::tui::InlineInteractiveState {
    let mut state = remote_model_picker_preview_state();
    state.preview = false;
    state
}

#[test]
fn test_remote_model_picker_ctrl_t_cycles_target_without_queue_mode() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.queue_mode = false;
        app.inline_interactive_state = Some(remote_model_picker_focused_state());

        let expected = [
            crate::tui::ModelPickerTarget::Default,
            crate::tui::ModelPickerTarget::Swarm,
            crate::tui::ModelPickerTarget::Memory,
            crate::tui::ModelPickerTarget::Current,
        ];
        for want in expected {
            rt.block_on(app.handle_remote_key(
                KeyCode::Char('t'),
                KeyModifiers::CONTROL,
                &mut remote,
            ))
            .expect("Ctrl+T should be handled in the remote picker");
            assert_eq!(app.model_picker_target, want);
        }
        assert!(
            !app.queue_mode,
            "Ctrl+T inside the remote picker must not toggle queue mode"
        );
    });
}

#[test]
fn test_remote_model_picker_ctrl_t_outside_picker_toggles_queue_mode() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.queue_mode = false;

    rt.block_on(app.handle_remote_key(
        KeyCode::Char('t'),
        KeyModifiers::CONTROL,
        &mut remote,
    ))
    .expect("Ctrl+T outside a picker should toggle queue mode");

    assert!(app.queue_mode, "global Ctrl+T must keep toggling queue mode");
}

#[test]
fn test_remote_model_picker_enter_on_default_target_stages_persisted_route() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.inline_interactive_state = Some(remote_model_picker_focused_state());
        app.model_picker_target = crate::tui::ModelPickerTarget::Default;

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .expect("Enter should be handled in the remote picker");

        assert!(
            app.pending_route_selection.is_some(),
            "the remote default target must stage a route so SetRoute persists the server default"
        );
        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.content.contains("Default (remote)")),
            "the remote default target must say the server owns the default"
        );
    });
}

#[test]
fn test_remote_model_picker_enter_on_swarm_target_sends_agent_model_request() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.inline_interactive_state = Some(remote_model_picker_focused_state());
        app.model_picker_target = crate::tui::ModelPickerTarget::Swarm;

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .expect("Enter should be handled in the remote picker");

        assert!(
            app.pending_agent_model_selection.is_some(),
            "the remote swarm target must stage set_agent_model so the server persists it"
        );
    });
}

#[test]
fn test_remote_model_picker_enter_on_memory_target_rejects_non_openai_model() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        // Memory extraction only supports OpenAI/Claude; Gemini has no
        // dedicated extractor route, so it must be refused before any request.
        let mut state = remote_model_picker_focused_state();
        state.entries[0].name = "gemini-3.1-pro".to_string();
        app.inline_interactive_state = Some(state);
        app.model_picker_target = crate::tui::ModelPickerTarget::Memory;

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .expect("Enter should be handled in the remote picker");

        assert!(
            app.pending_agent_model_selection.is_none(),
            "a model the memory extractor cannot use must not be sent to the server"
        );
        assert!(
            app.inline_interactive_state.is_some(),
            "the rejected memory pick must keep the picker open"
        );
    });
}
