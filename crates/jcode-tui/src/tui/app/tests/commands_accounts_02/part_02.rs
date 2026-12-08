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
fn test_account_command_combines_claude_and_openai_accounts() {
    with_temp_jcode_home(|| {
        let now_ms = chrono::Utc::now().timestamp_millis();

        let claude_label = crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
            record_id: None,
            label: "claude-1".to_string(),
            access: "claude_acc".to_string(),
            refresh: "claude_ref".to_string(),
            expires: now_ms + 60_000,
            email: Some("claude@example.com".to_string()),
            scopes: Vec::new(),
            subscription_type: Some("pro".to_string()),
        })
        .unwrap();
        crate::auth::account_pins::rename_saved_account("claude", &claude_label, "claude-otter")
            .unwrap();
        let openai_label = crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
            record_id: None,
            label: "openai-1".to_string(),
            access_token: "acc".to_string(),
            refresh_token: "ref".to_string(),
            id_token: None,
            account_id: Some("acct_openai_1".to_string()),
            expires_at: Some(now_ms + 60_000),
            email: Some("openai@example.com".to_string()),
        })
        .unwrap();

        crate::auth::account_pins::rename_saved_account("openai", &openai_label, "openai-otter")
            .unwrap();

        let mut app = create_test_app();
        app.input = "/account".to_string();
        app.submit_input();

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("inline account picker should open");
        assert!(picker.entries.iter().any(|entry| {
            matches!(
                entry.action,
                crate::tui::PickerAction::Account(crate::tui::AccountPickerAction::Switch {
                    ref provider_id,
                    ref label
                }) if provider_id == "claude" && label == "claude-otter"
            )
        }));
        assert!(picker.entries.iter().any(|entry| {
            matches!(
                entry.action,
                crate::tui::PickerAction::Account(crate::tui::AccountPickerAction::Switch {
                    ref provider_id,
                    ref label
                }) if provider_id == "openai" && label == "openai-otter"
            )
        }));
        assert!(
            !picker
                .entries
                .iter()
                .any(|entry| entry.name == "account center")
        );
    });
}
