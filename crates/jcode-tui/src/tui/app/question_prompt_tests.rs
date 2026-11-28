use super::*;
use crate::tui::PickerKind;

fn with_app(f: impl FnOnce(&mut App)) {
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    let mut app = App::new_for_remote(None);
    f(&mut app);
    match previous {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
}

fn options() -> Vec<UserQuestionOption> {
    vec![
        UserQuestionOption {
            label: "Keep the folder".into(),
            description: "Adds SKILL.md in place".into(),
        },
        UserQuestionOption {
            label: "Move the repo out".into(),
            description: String::new(),
        },
    ]
}

fn ask(app: &mut App, allow_custom: bool) {
    app.open_question_prompt(
        "req-1".into(),
        "Which layout?".into(),
        options(),
        allow_custom,
    );
}

fn key(app: &mut App, code: KeyCode) {
    if !app.handle_question_typing_key(code, KeyModifiers::NONE) {
        app.handle_inline_interactive_key(code, KeyModifiers::NONE)
            .unwrap();
    }
}

fn reply(app: &mut App) -> Option<(String, UserQuestionAnswer)> {
    app.question_prompt.pending_reply.take()
}

#[test]
fn question_opens_picker_with_numbered_options_and_custom_row() {
    with_app(|app| {
        ask(app, true);
        assert_eq!(app.active_question_text(), Some("Which layout?"));
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.kind, PickerKind::Question);
        assert!(!picker.preview);
        let names: Vec<&str> = picker.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "1. Keep the folder",
                "2. Move the repo out",
                "✎ Type my own answer"
            ]
        );
        assert_eq!(
            picker.entries[0].options[0].detail,
            "Adds SKILL.md in place"
        );
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content == "❓ Which layout?")
        );
    });
}

#[test]
fn arrows_and_enter_send_the_highlighted_choice() {
    with_app(|app| {
        ask(app, true);
        key(app, KeyCode::Down);
        key(app, KeyCode::Down);
        key(app, KeyCode::Down); // wraps back to the first row
        key(app, KeyCode::Down);
        key(app, KeyCode::Enter);
        assert_eq!(
            reply(app),
            Some((
                "req-1".into(),
                UserQuestionAnswer::Choice {
                    index: 1,
                    label: "Move the repo out".into()
                }
            ))
        );
        assert!(app.inline_interactive_state.is_none());
        assert!(app.question_prompt.active.is_none());
        assert_eq!(
            app.display_messages().last().unwrap().content,
            "→ Move the repo out"
        );
    });
}

#[test]
fn digit_jumps_and_up_wraps() {
    with_app(|app| {
        ask(app, false);
        key(app, KeyCode::Up); // wraps to the last option
        assert_eq!(app.inline_interactive_state.as_ref().unwrap().selected, 1);
        key(app, KeyCode::Char('1'));
        assert_eq!(app.inline_interactive_state.as_ref().unwrap().selected, 0);
        key(app, KeyCode::Char('9')); // out of range is ignored
        assert_eq!(app.inline_interactive_state.as_ref().unwrap().selected, 0);
        key(app, KeyCode::Enter);
        assert!(matches!(
            reply(app),
            Some((_, UserQuestionAnswer::Choice { index: 0, .. }))
        ));
    });
}

#[test]
fn typing_starts_a_custom_answer_and_preserves_the_draft() {
    with_app(|app| {
        app.input = "half-written prompt".into();
        app.cursor_pos = 4;
        ask(app, true);
        key(app, KeyCode::Char('b'));
        assert!(app.inline_interactive_state.is_none());
        assert_eq!(app.input, "b");
        app.input.push_str("oth please");
        app.cursor_pos = app.input.len();
        key(app, KeyCode::Enter);
        assert_eq!(
            reply(app),
            Some((
                "req-1".into(),
                UserQuestionAnswer::Custom {
                    text: "both please".into()
                }
            ))
        );
        assert_eq!(app.input, "half-written prompt");
        assert_eq!(app.cursor_pos, 4);
    });
}

#[test]
fn custom_row_esc_returns_to_choices_and_empty_enter_waits() {
    with_app(|app| {
        ask(app, true);
        key(app, KeyCode::End);
        key(app, KeyCode::Enter);
        assert!(app.inline_interactive_state.is_none());
        key(app, KeyCode::Enter); // nothing typed yet
        assert!(reply(app).is_none());
        app.input = "never mind".into();
        key(app, KeyCode::Esc);
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.kind, PickerKind::Question);
        assert_eq!(picker.selected, 2);
        assert!(app.input.is_empty());
        assert!(reply(app).is_none());
    });
}

#[test]
fn esc_dismisses_and_letters_do_not_type_when_custom_is_off() {
    with_app(|app| {
        ask(app, false);
        assert_eq!(
            app.inline_interactive_state.as_ref().unwrap().entries.len(),
            2
        );
        key(app, KeyCode::Char('x'));
        assert!(app.inline_interactive_state.is_some());
        assert!(app.input.is_empty());
        key(app, KeyCode::Esc);
        assert_eq!(
            reply(app),
            Some(("req-1".into(), UserQuestionAnswer::Dismissed))
        );
        assert!(app.inline_interactive_state.is_none());
    });
}

#[test]
fn turn_end_closes_a_stale_question_and_restores_the_draft() {
    with_app(|app| {
        app.input = "draft".into();
        app.cursor_pos = 5;
        ask(app, true);
        key(app, KeyCode::Char('a'));
        app.close_stale_question();
        assert!(app.question_prompt.active.is_none());
        assert!(reply(app).is_none());
        assert_eq!(app.input, "draft");
        assert!(app.inline_interactive_state.is_none());
    });
}

#[test]
fn a_newer_question_replaces_an_unanswered_one() {
    with_app(|app| {
        ask(app, true);
        app.open_question_prompt(
            "req-2".into(),
            "Second?".into(),
            vec![UserQuestionOption {
                label: "Only".into(),
                description: String::new(),
            }],
            false,
        );
        key(app, KeyCode::Enter);
        assert!(matches!(
            reply(app),
            Some((id, UserQuestionAnswer::Choice { index: 0, .. })) if id == "req-2"
        ));
    });
}
