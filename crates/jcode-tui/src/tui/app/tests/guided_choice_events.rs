mod guided_choice_events {
    use super::{
        App, EnvRestoreGuard, OnboardingFlow, OnboardingPhase, onboarding_test_app,
        with_temp_jcode_home,
    };
    use crate::external_auth::ExternalAuthReviewCandidate;
    use crate::serverless::gateway::client_view::Choice;
    use crate::tui::app::onboarding_flow::{DECISION_TIMEOUT, ImportReview};
    use crate::tui::app::onboarding_serverless::{ServerlessPage, ServerlessStep};
    use crossterm::event::KeyCode::{self, Char, Down, Enter, Esc, Right, Tab, Up};
    use crossterm::event::KeyModifiers;

    fn with_choices(f: impl FnOnce(&mut App)) {
        with_temp_jcode_home(|| {
            // Only the in-memory observer is enabled. Keep the separate setup
            // milestone telemetry off and run without an async login runtime.
            let _offline = EnvRestoreGuard::set("JCODE_NO_TELEMETRY", "1");
            let mut app = onboarding_test_app();
            app.capture_setup_for_test();
            f(&mut app);
        });
    }

    fn review() -> ImportReview {
        ImportReview::new(vec![
            ExternalAuthReviewCandidate::fixture("Codex", "first@example.test"),
            ExternalAuthReviewCandidate::fixture("Claude", "second@example.test"),
        ])
        .unwrap()
    }

    fn press(app: &mut App, keys: &[KeyCode]) {
        for &key in keys {
            assert!(app.handle_onboarding_continue_prompt_key(key));
        }
    }

    #[test]
    fn import_edits_are_not_commits_and_recovery_is_explicit() {
        with_choices(|app| {
            app.onboarding_flow = Some(OnboardingFlow::begin_at_login(Some(review())));
            press(app, &[Right, Enter, Down, Enter]);
            assert_eq!(app.setup_choices(), [Choice::ImportLess]);
            // Importing the remaining row fails cleanly without an async runtime.
            press(app, &[Char('c')]);
            assert_eq!(
                app.setup_choices(),
                [Choice::ImportLess, Choice::ImportSelected]
            );
            press(app, &[Enter]);
            assert!(!app.handle_onboarding_continue_prompt_key(Enter));
            assert_eq!(
                app.setup_choices(),
                [
                    Choice::ImportLess,
                    Choice::ImportSelected,
                    Choice::RecoveryChooseProvider
                ]
            );
        });
    }

    #[test]
    fn import_timeout_is_not_a_choice_but_accepting_and_declining_are() {
        with_choices(|app| {
            let mut expired = review();
            expired.shown_at -= DECISION_TIMEOUT;
            app.onboarding_flow = Some(OnboardingFlow::begin_at_login(Some(expired)));
            assert!(app.onboarding_tick());
            assert!(app.setup_choices().is_empty());

            app.onboarding_flow = Some(OnboardingFlow::begin_at_login(Some(review())));
            press(app, &[Enter]);
            app.onboarding_flow = Some(OnboardingFlow::begin_at_login(Some(review())));
            press(app, &[Char('c'), Char('n'), Down, Char('n'), Down, Enter]);
            assert_eq!(
                app.setup_choices(),
                [Choice::ImportAll, Choice::ImportLess, Choice::SkipImport]
            );
        });
    }

    #[test]
    fn login_records_shortcuts_and_confirmation_not_navigation_or_pending_input() {
        with_choices(|app| {
            app.onboarding_flow = Some(OnboardingFlow::begin_at_login(None));
            press(app, &[Char('s')]);
            assert_eq!(app.setup_choices(), [Choice::SkipLogin]);
            app.onboarding_flow = Some(OnboardingFlow::begin_at_login(None));
            press(app, &[Tab, Right, Enter]);
            assert!(!app.handle_onboarding_continue_prompt_key(Char('s')));
            assert!(!app.handle_onboarding_continue_prompt_key(Enter));
            assert_eq!(
                app.setup_choices(),
                [Choice::SkipLogin, Choice::LoginApiKey]
            );
        });
    }

    #[test]
    fn serverless_uses_static_choices_not_account_rows_or_typing() {
        with_choices(|app| {
            let page = ServerlessPage::new(None, vec![("user@example.test".into(), "Git".into())]);
            app.onboarding_flow = Some(OnboardingFlow {
                phase: OnboardingPhase::Serverless { page },
            });
            press(app, &[Down, Enter, Char('a'), Enter]);
            assert_eq!(app.setup_choices(), [Choice::ServerlessOtherEmail]);
            press(app, &[Esc, Up, Enter]);
            assert_eq!(
                app.setup_choices(),
                [
                    Choice::ServerlessOtherEmail,
                    Choice::ServerlessBack,
                    Choice::ServerlessDetectedEmail
                ]
            );
        });
    }

    #[test]
    fn code_entry_is_silent_and_switching_to_google_is_explicit() {
        with_choices(|app| {
            let mut page = ServerlessPage::new(None, vec![]);
            page.step = ServerlessStep::EnterCode {
                email: "user@example.test".into(),
            };
            app.onboarding_flow = Some(OnboardingFlow {
                phase: OnboardingPhase::Serverless { page },
            });
            press(app, &[Char('1'), Char('2'), Char('3'), Enter]);
            assert!(app.setup_choices().is_empty());
            press(app, &[Esc, Down, Char(' ')]);
            assert_eq!(
                app.setup_choices(),
                [Choice::ServerlessBack, Choice::ServerlessGoogle]
            );
        });
    }

    #[test]
    fn start_records_only_the_selected_action_even_if_no_project_exists() {
        for choice in [Choice::ReviewRecentProject, Choice::StartNewSession] {
            with_choices(|app| {
                app.is_remote = true;
                app.session.working_dir = None;
                app.onboarding_open_start_choice();
                if choice == Choice::StartNewSession {
                    app.handle_key(Down, KeyModifiers::NONE).unwrap();
                }
                assert!(app.setup_choices().is_empty());
                app.handle_key(Enter, KeyModifiers::NONE).unwrap();
                assert_eq!(app.setup_choices(), [choice]);
                assert!(!app.onboarding_flow_active());
            });
        }
    }
}
