// Import onboarding must leave telemetry preferences to the /telemetry command.

#[test]
fn onboarding_import_has_no_telemetry_shortcut_and_preserves_preferences() {
    use crate::external_auth::ExternalAuthReviewCandidate;
    use crate::tui::app::onboarding_flow::ImportReview;

    with_temp_jcode_home(|| {
        let review = ImportReview::new(vec![ExternalAuthReviewCandidate::fixture(
            "OpenAI/Codex",
            "Codex auth.json",
        )]);
        let mut app = app_in_phase(OnboardingPhase::Login { import: review });
        let before = crate::telemetry::category_settings();
        let phase = app.onboarding_phase().cloned();
        for key in ['t', 'T'] {
            assert!(!app.handle_onboarding_continue_prompt_key(KeyCode::Char(key)));
            assert_eq!(app.onboarding_phase(), phase.as_ref());
        }
        for key in [KeyCode::Tab, KeyCode::BackTab] {
            assert!(app.handle_onboarding_continue_prompt_key(key));
            assert_ne!(app.onboarding_phase(), phase.as_ref());
            assert!(app.handle_onboarding_continue_prompt_key(key));
            assert_eq!(app.onboarding_phase(), phase.as_ref());
        }
        assert_eq!(crate::telemetry::category_settings(), before);
    });
}

#[test]
fn telemetry_command_still_persists_opt_out() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        // Avoid real telemetry delivery while testing the persisted marker.
        let delivery_block = EnvRestoreGuard::set("JCODE_NO_TELEMETRY", "1");
        assert!(crate::tui::app::commands::handle_telemetry_command(
            &mut app,
            "/telemetry none",
        ));
        drop(delivery_block);
        let home = jcode_env::var_os("JCODE_HOME").expect("temporary JCODE_HOME");
        assert!(std::path::Path::new(&home).join("no_telemetry").exists());
        assert!(!crate::telemetry::is_enabled());
        assert!(!crate::telemetry::content_sharing_enabled());
    });
}

#[test]
fn start_choice_prefetches_recent_project_so_enter_does_not_block() {
    let mut app = onboarding_test_app();
    assert!(
        app.onboarding_recent_project_prefetch.is_none(),
        "no prefetch before the start choice is shown"
    );

    app.onboarding_open_start_choice();

    let slot = app
        .onboarding_recent_project_prefetch
        .clone()
        .expect("opening the start choice should warm the recent-project lookup");

    // Wait briefly for the background scan; the action must not depend on it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if slot.lock().expect("prefetch slot").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        slot.lock().expect("prefetch slot").is_some(),
        "prefetch should resolve in the background"
    );

    // Opening the choice twice must not spawn a second scan.
    app.onboarding_open_start_choice();
    assert!(
        std::sync::Arc::ptr_eq(
            &slot,
            app.onboarding_recent_project_prefetch
                .as_ref()
                .expect("prefetch retained")
        ),
        "the warm prefetch should be reused"
    );

    // The resolved path is still the repository the session runs in.
    assert_eq!(
        app.onboarding_recent_project_path(),
        crate::import::repo_ranking::resolve_git_root(std::path::Path::new(
            app.session
                .working_dir
                .as_deref()
                .expect("test session working dir")
        ))
    );
}
