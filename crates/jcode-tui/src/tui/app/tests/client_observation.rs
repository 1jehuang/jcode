use super::*;
use crate::serverless::gateway::client_view::{Action, Choice, Header, MAX_ACTIONS, Surface};
use crate::serverless_client::{SERVERLESS_RUNTIME_ENV, SERVERLESS_TENANT_ENV};
use ratatui::{Terminal, backend::TestBackend};

// Use real draw, command and session-switch paths, but no grant, telemetry
// upload, or connection to a daemon. The test publisher is a local watch.
fn with_hosted_ui(f: impl FnOnce(&mut App, &mut Terminal<TestBackend>)) {
    with_temp_jcode_home(|| {
        let _offline = EnvRestoreGuard::set("JCODE_NO_TELEMETRY", "1");
        let _runtime = EnvRestoreGuard::set(SERVERLESS_RUNTIME_ENV, "serverless");
        let _tenant = EnvRestoreGuard::set(SERVERLESS_TENANT_ENV, "one");
        let mut app = create_test_app();
        app.is_remote = true;
        app.onboarding_flow = None;
        app.remote_provider_name = Some("serverless".into());
        app.remote_provider_model = Some("test".into());
        app.remote_session_id = None;
        app.capture_setup_for_test();
        let mut terminal = Terminal::new(TestBackend::new(110, 34)).unwrap();
        f(&mut app, &mut terminal);
    });
}

fn attach(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    app.bind_remote_session("session_alpha");
    app.observe_hosted_history(true);
    app.draw_connecting(terminal).unwrap();
}

#[test]
fn actual_first_paint_survives_late_history_but_not_switches() {
    with_hosted_ui(|app, terminal| {
        app.push_display_message(DisplayMessage::user("visible chat"));
        app.draw_connecting(terminal).unwrap();
        assert!(buffer_to_text(terminal).to_lowercase().contains("jcode"));
        assert!(app.captured_view().is_none());
        app.note_setup_choice(Choice::StartNewSession);
        app.help_scroll = Some(0);
        attach(app, terminal);
        let view = app.captured_view().unwrap();
        assert_eq!(view.frame.surface, Surface::Help);
        assert_eq!(view.frame.header, Header::Hidden);
        assert_eq!((view.frame.cols, view.frame.rows), (110, 34));
        assert!(view.header_seen);
        assert_eq!(
            view.actions[0].action,
            Action::Setup(Choice::StartNewSession)
        );
        app.observe_hosted_history(false);
        app.draw_connecting(terminal).unwrap();
        assert_eq!(app.captured_view().unwrap().revision, view.revision);
        app.help_scroll = None;
        app.draw_connecting(terminal).unwrap();
        assert_eq!(app.captured_view().unwrap().frame.header, Header::Visible);
        app.push_display_message(DisplayMessage::user("jcode\n".repeat(110)));
        app.follow_chat_bottom();
        app.draw_connecting(terminal).unwrap();
        let after = app.captured_view().unwrap();
        assert_eq!(after.frame.header, Header::ScrolledOff);
        assert!(after.header_seen);
        app.bind_remote_session("session_beta");
        app.capture_setup_for_test();
        app.observe_hosted_history(false);
        app.draw_connecting(terminal).unwrap();
        let switched = app.captured_view().unwrap();
        assert_ne!(switched.writer, view.writer);
        assert!(!switched.header_seen);
        assert!(switched.actions.is_empty());
    });
}

#[test]
fn dispatch_records_repeats_not_arguments_prompts_previews_or_custom_names() {
    with_hosted_ui(|app, terminal| {
        attach(app, terminal);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let _peer = remote.take_dummy_peer().unwrap();
        for input in ["/help compact", "/help compact"] {
            app.input = input.to_string();
            app.cursor_pos = app.input.len();
            rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
                .unwrap();
            assert!(app.input.is_empty(), "draft still pending: {:?}", app.input);
            assert!(
                app.display_messages()
                    .last()
                    .is_some_and(|m| m.content.contains("/compact")),
                "help did not execute, {:?}",
                app.status_notice()
            );
        }
        assert!(!super::super::commands_dispatch::dispatch_local_command(
            app,
            "/private-skill"
        ));
        assert!(!super::super::commands_dispatch::dispatch_local_command(
            app,
            "/home/private/file"
        ));
        assert!(super::super::commands_dispatch::dispatch_local_command(
            app,
            "/help compact /test help"
        ));
        app.input = "/model private".into();
        app.inline_interactive_state = Some(remote_model_picker_preview_state());
        app.draw_connecting(terminal).unwrap();
        let preview = app.captured_view().unwrap();
        assert_eq!(preview.frame.surface, Surface::ModelPicker);
        assert_eq!(
            preview
                .actions
                .iter()
                .map(|e| e.action.label())
                .collect::<Vec<_>>(),
            ["/help", "/help", "/help", "/test"]
        );
        assert!(app.activate_picker_from_preview());
        let report = app.captured_view().unwrap();
        assert_eq!(report.actions.len(), 6);
        assert_eq!(report.actions[4].action.label(), "/model");
        assert_eq!(report.actions[5].action, Action::ModelSelected);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("private") && !json.contains("gpt-"));
    });
}

#[test]
fn replay_simulation_and_feature_opt_out_never_capture_or_forward_actions() {
    with_hosted_ui(|app, terminal| {
        app.observation = Default::default();
        app.note_setup_choice(Choice::LoginApiKey);
        app.note_client_action(Action::Shell);
        attach(app, terminal);
        assert!(app.setup_choices().is_empty());
        assert!(app.captured_view().is_none());
        app.capture_setup_for_test();
        app.is_replay = true;
        app.note_setup_choice(Choice::LoginOpenAi);
        app.is_replay = false;
        app.onboarding_preview_mode = true;
        app.note_setup_choice(Choice::LoginClaude);
        app.onboarding_preview_mode = false;
        attach(app, terminal);
        assert!(app.captured_view().unwrap().actions.is_empty());
        for _ in 0..MAX_ACTIONS + 3 {
            app.note_client_action(Action::Shell);
        }
        let view = app.captured_view().unwrap();
        assert_eq!(view.actions.len(), MAX_ACTIONS);
        assert_eq!(view.skipped, 3);
    });
}
