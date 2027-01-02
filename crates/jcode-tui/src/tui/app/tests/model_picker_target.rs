// Ctrl+T target cycling in the runtime `/model` picker: Current -> Default ->
// Swarm -> Memory, Enter applies the highlighted model to the active target,
// and the global queue-mode toggle keeps working outside the picker.
//
// Included into the shared `tests` module, so every helper already in scope
// (create_test_app, with_temp_jcode_home, KeyCode, KeyModifiers) is reused
// instead of reimported.

use crate::tui::ModelPickerTarget;
use crate::tui::{InlineInteractiveState, PickerAction, PickerEntry, PickerKind, PickerOption};

fn runtime_model_entry(name: &str, provider: &str, api_method: &str) -> PickerEntry {
    PickerEntry {
        name: name.to_string(),
        options: vec![PickerOption {
            provider: provider.to_string(),
            api_method: api_method.to_string(),
            available: true,
            detail: String::new(),
            estimated_reference_cost_micros: None,
        }],
        action: PickerAction::Model,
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
    }
}

fn runtime_model_picker(preview: bool, entries: Vec<PickerEntry>) -> InlineInteractiveState {
    let filtered = (0..entries.len()).collect();
    InlineInteractiveState {
        kind: PickerKind::Model,
        filtered,
        entries,
        selected: 0,
        column: 0,
        filter: String::new(),
        preview,
    }
}

fn gpt_picker(preview: bool) -> InlineInteractiveState {
    runtime_model_picker(
        preview,
        vec![runtime_model_entry("gpt-5.5", "OpenAI", "openai-api")],
    )
}

#[test]
fn ctrl_t_cycles_target_and_leaves_queue_mode_unchanged() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.queue_mode = false;
        app.inline_interactive_state = Some(gpt_picker(false));

        let expected = [
            ModelPickerTarget::Default,
            ModelPickerTarget::Swarm,
            ModelPickerTarget::Memory,
            ModelPickerTarget::Current,
        ];
        for want in expected {
            app.handle_inline_interactive_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
                .unwrap();
            assert_eq!(app.model_picker_target, want);
            assert!(
                app.status_notice()
                    .is_some_and(|notice| notice.contains(want.label())),
                "cycling to {want:?} should name the target"
            );
        }
        assert!(!app.queue_mode, "Ctrl+T must not toggle queue mode in the picker");
    });
}

#[test]
fn ctrl_t_outside_picker_still_toggles_queue_mode() {
    let mut app = create_test_app();
    assert!(!app.queue_mode);

    app.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.queue_mode);

    app.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(!app.queue_mode);
}

#[test]
fn ctrl_g_cycles_save_scope_for_swarm_and_memory_targets() {
    with_temp_jcode_home(|| {
        // Default scope is session, and the toggle works on both targets.
        for target in [ModelPickerTarget::Swarm, ModelPickerTarget::Memory] {
            let mut app = create_test_app();
            app.inline_interactive_state = Some(gpt_picker(false));
            app.model_picker_target = target;
            assert!(!app.agent_models_global_scope, "session is the default");

            app.handle_inline_interactive_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
                .unwrap();
            assert!(
                app.agent_models_global_scope,
                "Ctrl+G on {target:?} must switch to the global scope"
            );
            assert!(
                app.status_notice()
                    .is_some_and(|notice| notice.contains("global")),
                "the toggle must name the new scope, got {:?}",
                app.status_notice()
            );

            // Enter honors the toggled scope: global writes config.
            app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
                .unwrap();
            let saved = match target {
                ModelPickerTarget::Swarm => crate::config::Config::load().agents.swarm_model,
                _ => crate::config::Config::load().agents.memory_model,
            };
            assert!(
                saved.is_some_and(|model| model.contains("gpt-5.5")),
                "global scope Enter on {target:?} must persist the config override"
            );
        }

        // Second Ctrl+G returns to session scope and Enter writes the session
        // override only.
        let mut app = create_test_app();
        app.inline_interactive_state = Some(gpt_picker(false));
        app.model_picker_target = ModelPickerTarget::Swarm;
        // The global-scope Enter above persisted agents.swarm_model into this
        // same temporary home. Clear it so the assertions below measure only
        // what the session-scope Enter writes.
        {
            let mut cfg = crate::config::Config::load();
            cfg.agents.swarm_model = None;
            cfg.save().expect("clear swarm_model between scope halves");
        }
        app.handle_inline_interactive_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
            .unwrap();
        app.handle_inline_interactive_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(!app.agent_models_global_scope);
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.session
                .effective_agent_model("swarm", None)
                .is_some_and(|model| model.contains("gpt-5.5")),
            "session scope Enter must write the session override"
        );
        assert!(
            crate::config::Config::load().agents.swarm_model.is_none(),
            "session scope Enter must not touch agents.swarm_model"
        );
    });
}

#[test]
fn ctrl_g_is_ignored_for_current_and_default_targets() {
    with_temp_jcode_home(|| {
        for target in [ModelPickerTarget::Current, ModelPickerTarget::Default] {
            let mut app = create_test_app();
            app.inline_interactive_state = Some(gpt_picker(false));
            app.model_picker_target = target;

            app.handle_inline_interactive_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
                .unwrap();

            assert!(
                !app.agent_models_global_scope,
                "Ctrl+G must not change the scope on {target:?}"
            );
        }
    });
}

#[test]
fn ctrl_g_in_preview_cycles_save_scope_on_scope_sensitive_targets() {
    with_temp_jcode_home(|| {
        // Local path: handle_key -> handle_key_core -> model_picker_preview_hotkey.
        // After typing /model the picker opens as a preview, so Ctrl+G must
        // reach cycle_model_picker_save_scope from there too or Enter saves
        // with a stale scope.
        for target in [ModelPickerTarget::Swarm, ModelPickerTarget::Memory] {
            let mut app = create_test_app();
            app.inline_interactive_state = Some(gpt_picker(true));
            app.model_picker_target = target;

            app.handle_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
                .unwrap();

            assert!(
                app.agent_models_global_scope,
                "preview Ctrl+G on {target:?} must switch to the global scope"
            );
            assert!(
                app.inline_interactive_state.is_some(),
                "the preview stays open while cycling the save scope"
            );
        }

        // Scope-insensitive targets must keep their preview Ctrl+G meanings:
        // the chord is not forwarded and the scope stays untouched.
        for target in [ModelPickerTarget::Current, ModelPickerTarget::Default] {
            let mut app = create_test_app();
            app.inline_interactive_state = Some(gpt_picker(true));
            app.model_picker_target = target;

            app.handle_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
                .unwrap();

            assert!(
                !app.agent_models_global_scope,
                "preview Ctrl+G must not change the scope on {target:?}"
            );
        }
    });
}

#[test]
fn ctrl_g_outside_picker_still_cancels_prompt_history_search() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.open_prompt_history_search();

        app.handle_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
            .unwrap();

        assert!(
            app.prompt_history_search.is_none(),
            "Ctrl+G outside the picker must keep its history-search meaning"
        );
    });
}

#[test]
fn enter_on_default_target_persists_default_model() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.inline_interactive_state = Some(gpt_picker(false));
        app.model_picker_target = ModelPickerTarget::Default;

        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();

        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.content.contains("Saved default model")),
            "Default target should confirm like Ctrl+O, got: {:?}",
            app.display_messages().last().map(|m| m.content.clone())
        );
        assert_eq!(
            crate::config::Config::load().provider.default_model.as_deref(),
            Some("openai-api:gpt-5.5"),
            "Default target must persist provider.default_model (route-qualified like Ctrl+O)"
        );
        // The picker closes after every successful target save, so all four
        // targets share one closure signal.
        assert!(
            app.inline_interactive_state.is_none(),
            "the picker must close after a successful default save"
        );
    });
}

#[test]
fn enter_on_swarm_target_writes_session_override_then_global_config() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.inline_interactive_state = Some(gpt_picker(false));
        app.model_picker_target = ModelPickerTarget::Swarm;

        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.session
                .effective_agent_model("swarm", None)
                .is_some_and(|model| model.contains("gpt-5.5")),
            "session scope must store the swarm override, got {:?}",
            app.session.effective_agent_model("swarm", None)
        );
        assert!(
            crate::config::Config::load().agents.swarm_model.is_none(),
            "session scope must not touch agents.swarm_model"
        );

        // Global scope writes config instead.
        let mut app = create_test_app();
        app.agent_models_global_scope = true;
        app.inline_interactive_state = Some(gpt_picker(false));
        app.model_picker_target = ModelPickerTarget::Swarm;
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(
            crate::config::Config::load().agents.swarm_model.as_deref(),
            Some("openai-api:gpt-5.5"),
            "global scope must persist agents.swarm_model"
        );
    });
}

#[test]
fn enter_on_memory_target_rejects_unsupported_models_and_accepts_openai() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.inline_interactive_state = Some(runtime_model_picker(
            false,
            vec![runtime_model_entry("gemini-3-pro", "Google", "google-api")],
        ));
        app.model_picker_target = ModelPickerTarget::Memory;

        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.inline_interactive_state.is_some(),
            "a rejected memory model must keep the picker open"
        );
        assert!(
            app.status_notice().is_some_and(|notice| notice.contains("Memory extraction")),
            "rejection should explain the OpenAI/Claude requirement, got {:?}",
            app.status_notice()
        );
        assert!(
            app.session.effective_agent_model("memory", None).is_none(),
            "nothing may be saved for a rejected model"
        );
        assert!(
            crate::config::Config::load().agents.memory_model.is_none(),
            "config must stay untouched for a rejected model"
        );

        // An OpenAI model passes the same guard.
        let mut app = create_test_app();
        app.inline_interactive_state = Some(gpt_picker(false));
        app.model_picker_target = ModelPickerTarget::Memory;
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.session
                .effective_agent_model("memory", None)
                .is_some_and(|model| model.contains("gpt-5.5")),
            "an OpenAI model must save the memory override"
        );
    });
}

#[test]
fn ctrl_t_in_preview_cycles_without_toggling_queue_mode_local_and_remote() {
    with_temp_jcode_home(|| {
        // Local path: handle_key -> handle_key_core -> model_picker_preview_hotkey.
        let mut app = create_test_app();
        app.queue_mode = false;
        app.inline_interactive_state = Some(gpt_picker(true));

        app.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
            .unwrap();
        assert_eq!(app.model_picker_target, ModelPickerTarget::Default);
        assert!(!app.queue_mode, "preview Ctrl+T must not toggle queue mode");
        assert!(
            app.inline_interactive_state.is_some(),
            "the preview stays open while cycling targets"
        );

        // Remote path: handle_remote_key -> model_picker_preview_hotkey.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        app.is_remote = true;
        app.queue_mode = false;
        app.inline_interactive_state = Some(gpt_picker(true));
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        rt.block_on(app.handle_remote_key(
            KeyCode::Char('t'),
            KeyModifiers::CONTROL,
            &mut remote,
        ))
        .expect("remote preview Ctrl+T should be handled");
        assert_eq!(app.model_picker_target, ModelPickerTarget::Default);
        assert!(!app.queue_mode, "remote preview Ctrl+T must not toggle queue mode");
    });
}
#[test]
fn enter_on_non_current_target_refuses_unavailable_route() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let mut entry = runtime_model_entry("gpt-5.5", "OpenAI", "openai-api");
        entry.options[0].available = false;
        entry.options[0].detail = "OPENAI_API_KEY not found".to_string();
        app.inline_interactive_state = Some(runtime_model_picker(false, vec![entry]));
        app.model_picker_target = ModelPickerTarget::Swarm;

        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();

        assert!(
            app.session.effective_agent_model("swarm", None).is_none(),
            "an unavailable route must not be saved as an override"
        );
        assert!(
            crate::config::Config::load().agents.swarm_model.is_none(),
            "an unavailable route must not be saved to config"
        );
        assert!(
            app.status_notice()
                .is_some_and(|notice| notice.contains("OPENAI_API_KEY")),
            "the refusal must say why the route cannot be used, got {:?}",
            app.status_notice()
        );
    });
}

/// A row with two routes, which is the shape that made the column walk swallow
/// Enters: `column == 0` with more than one option walked to 1 first.
fn multi_route_picker(preview: bool) -> InlineInteractiveState {
    let mut entry = runtime_model_entry("gpt-5.5", "OpenAI", "openai-api");
    entry.options.push(PickerOption {
        provider: "OpenAI".to_string(),
        api_method: "openai-oauth".to_string(),
        available: true,
        detail: String::new(),
        estimated_reference_cost_micros: None,
    });
    runtime_model_picker(preview, vec![entry])
}

/// The still-loading placeholder the catalog shows before routes arrive. It is
/// marked available, which is why it used to be persisted as a model id.
fn loading_placeholder_picker() -> InlineInteractiveState {
    runtime_model_picker(
        false,
        vec![runtime_model_entry("Loading models…", "OpenAI", "current")],
    )
}

#[test]
fn one_enter_applies_a_multi_route_model_to_each_target() {
    with_temp_jcode_home(|| {
        // Swarm and Memory: one Enter each, no column walk in between.
        let mut app = create_test_app();
        app.inline_interactive_state = Some(multi_route_picker(false));
        app.model_picker_target = ModelPickerTarget::Swarm;
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.session
                .effective_agent_model("swarm", None)
                .is_some_and(|model| model.contains("gpt-5.5")),
            "one Enter must save the swarm model, got {:?}",
            app.session.effective_agent_model("swarm", None)
        );

        let mut app = create_test_app();
        app.inline_interactive_state = Some(multi_route_picker(false));
        app.model_picker_target = ModelPickerTarget::Memory;
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.session
                .effective_agent_model("memory", None)
                .is_some_and(|model| model.contains("gpt-5.5")),
            "one Enter must save the memory model, got {:?}",
            app.session.effective_agent_model("memory", None)
        );

        // Default: one Enter persists provider.default_model.
        let mut app = create_test_app();
        app.inline_interactive_state = Some(multi_route_picker(false));
        app.model_picker_target = ModelPickerTarget::Default;
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(
            crate::config::Config::load().provider.default_model.as_deref(),
            Some("openai-api:gpt-5.5"),
            "one Enter must persist the default model"
        );
    });
}

#[test]
fn catalog_refresh_rebuild_keeps_target_and_typed_filter() {
    with_temp_jcode_home(|| {
        let model = "gpt-5.5";
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_provider_model = Some(model.to_string());
        app.remote_available_entries = vec![model.to_string()];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: model.to_string(),
            provider: "OpenAI".to_string(),
            api_method: "remote-catalog".to_string(),
            available: true,
            detail: "refreshing route details…".to_string(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();
        // Cycle to Swarm and type a filter, then let a catalog update rebuild
        // the picker in place. The refresh must not reset the Ctrl+T target to
        // Current: Enter right after it would switch the live model instead of
        // saving the swarm override.
        app.handle_inline_interactive_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
            .unwrap();
        app.handle_inline_interactive_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
            .unwrap();
        assert_eq!(app.model_picker_target, ModelPickerTarget::Swarm);
        if let Some(picker) = app.inline_interactive_state.as_mut() {
            picker.filter = "gpt".to_string();
            App::apply_inline_interactive_filter(picker);
        }

        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: model.to_string(),
            provider: "OpenAI".to_string(),
            api_method: "openai-api".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }];
        app.invalidate_model_picker_cache();
        app.refresh_open_model_picker_after_catalog_update();

        assert_eq!(
            app.model_picker_target,
            ModelPickerTarget::Swarm,
            "a catalog refresh must not reset the Ctrl+T target"
        );
        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("picker should stay open across the refresh");
        assert_eq!(picker.filter, "gpt", "refresh must keep the typed filter");
        assert!(
            picker.entries.iter().any(|entry| entry.name.starts_with(model)),
            "rebuilt picker should list the model"
        );
    });
}

#[test]
fn current_target_keeps_the_column_walk() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.inline_interactive_state = Some(multi_route_picker(false));
        app.model_picker_target = ModelPickerTarget::Current;

        // Current still walks columns so the user can pick a route first, and
        // each Enter names what it just did so the walk cannot look like a
        // dead key.
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(
            app.inline_interactive_state.as_ref().map(|p| p.column),
            Some(1),
            "Current must still walk to the route column first"
        );
        assert!(
            app.status_notice()
                .is_some_and(|notice| notice.contains("choose route")),
            "the first column-walk Enter must say what it did, got {:?}",
            app.status_notice()
        );

        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert!(
            app.status_notice()
                .is_some_and(|notice| notice.contains("switch this session")),
            "the second column-walk Enter must say what it did, got {:?}",
            app.status_notice()
        );
    });
}

#[test]
fn remote_swarm_stage_message_is_in_progress_not_saved() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.inline_interactive_state = Some(gpt_picker(false));
        app.model_picker_target = ModelPickerTarget::Swarm;

        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();

        assert!(app.pending_agent_model_selection.is_some());
        let notices = app
            .display_messages()
            .iter()
            .map(|msg| msg.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            notices.contains("Setting Swarm"),
            "the staged message must be worded as in-progress, got: {notices}"
        );
        assert!(
            !notices.contains("Saved Swarm"),
            "a staged request must not claim the save already happened"
        );
    });
}

#[test]
fn loading_placeholder_is_refused_for_preview_targets_and_ctrl_o() {
    with_temp_jcode_home(|| {
        for target in [
            ModelPickerTarget::Default,
            ModelPickerTarget::Swarm,
            ModelPickerTarget::Memory,
        ] {
            let mut app = create_test_app();
            app.inline_interactive_state = Some(loading_placeholder_picker());
            app.model_picker_target = target;
            app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
                .unwrap();

            assert!(
                app.session.effective_agent_model("swarm", None).is_none(),
                "target {target:?} must not save the loading placeholder as swarm"
            );
            assert!(
                app.session.effective_agent_model("memory", None).is_none(),
                "target {target:?} must not save the loading placeholder as memory"
            );
            assert_eq!(
                crate::config::Config::load().provider.default_model.as_deref(),
                None,
                "target {target:?} must not save the loading placeholder as default"
            );
            assert!(
                app.status_notice()
                    .is_some_and(|notice| notice.contains("still loading")),
                "target {target:?} must explain that the list is loading, got {:?}",
                app.status_notice()
            );
            assert!(
                app.inline_interactive_state.is_some(),
                "target {target:?} must keep the picker open so a real row can be picked"
            );
        }

        // Ctrl+O writes the same default, so it refuses the placeholder too.
        let mut app = create_test_app();
        app.inline_interactive_state = Some(loading_placeholder_picker());
        app.handle_inline_interactive_key(KeyCode::Char('o'), KeyModifiers::CONTROL)
            .unwrap();
        assert_eq!(
            crate::config::Config::load().provider.default_model.as_deref(),
            None,
            "Ctrl+O must not save the loading placeholder as the default"
        );
        assert!(
            app.status_notice()
                .is_some_and(|notice| notice.contains("still loading")),
            "Ctrl+O must explain that the list is loading, got {:?}",
            app.status_notice()
        );
    });
}

#[test]
fn preview_typing_flow_applies_targets_without_the_column_walk() {
    with_temp_jcode_home(|| {
        // The real entry point: typing /model opens the preview, Ctrl+T selects
        // the target, and one Enter applies it.
        let mut app = create_test_app();
        for c in "/model".chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::NONE).unwrap();
        }
        assert!(
            app.inline_interactive_state
                .as_ref()
                .is_some_and(|picker| picker.preview),
            "typing /model must open the preview"
        );
        // Current -> Default -> Swarm
        for _ in 0..2 {
            app.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
                .unwrap();
        }
        assert_eq!(app.model_picker_target, ModelPickerTarget::Swarm);

        // Replace the catalog-dependent rows with a settled single-route row so
        // the assertion is about dispatch, not about catalog timing.
        if let Some(picker) = app.inline_interactive_state.as_mut() {
            let mut settled = multi_route_picker(true);
            settled.filter = picker.filter.clone();
            *picker = settled;
        }
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();

        let saved = app.session.effective_agent_model("swarm", None);
        assert!(
            saved.as_deref().is_some_and(|model| model.contains("gpt-5.5")),
            "preview + Ctrl+T + Enter must save the swarm model, got {saved:?}"
        );
        assert!(
            !saved.unwrap_or_default().contains("Loading"),
            "the loading placeholder must never be saved"
        );
    });
}

/// Ctrl+O over remote (SSH and non-SSH) must match Enter on DEFAULT: stage a
/// route for the remote event loop, never write the client's local config and
/// never refuse.
#[test]
fn ctrl_o_stages_remote_default_in_ssh_and_remote_modes() {
    with_temp_jcode_home(|| {
        struct RestoreEnv(Option<std::ffi::OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => crate::env::set_var("JCODE_SSH_REMOTE", value),
                    None => crate::env::remove_var("JCODE_SSH_REMOTE"),
                }
            }
        }
        let _restore = RestoreEnv(jcode_env::var_os("JCODE_SSH_REMOTE"));

        // SSH mode: one staged path, no refusal.
        crate::env::set_var("JCODE_SSH_REMOTE", "test-remote");
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_provider_model = Some("gpt-5.5".to_string());
        app.inline_interactive_state = Some(gpt_picker(false));
        app.handle_inline_interactive_key(KeyCode::Char('o'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(
            app.pending_route_selection.is_some(),
            "SSH Ctrl+O must stage the route like Enter on DEFAULT"
        );
        assert!(
            crate::config::Config::load().provider.default_model.is_none(),
            "SSH Ctrl+O must not write the client's local config"
        );

        // Non-SSH remote mode: the same staged path.
        crate::env::remove_var("JCODE_SSH_REMOTE");
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_provider_model = Some("gpt-5.5".to_string());
        app.inline_interactive_state = Some(gpt_picker(false));
        app.handle_inline_interactive_key(KeyCode::Char('o'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(
            app.pending_route_selection.is_some(),
            "remote Ctrl+O must stage the route like Enter on DEFAULT"
        );
        assert!(
            crate::config::Config::load().provider.default_model.is_none(),
            "remote Ctrl+O must not write the client's local config"
        );
    });
}
