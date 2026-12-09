use super::*;

#[test]
fn test_commit_command_starts_synthetic_user_turn() {
    let mut app = create_test_app();
    app.input = "/commit".to_string();
    app.submit_input();

    assert!(app.is_processing);
    assert!(app.pending_turn);
    let notice = app
        .display_messages()
        .last()
        .expect("missing launch notice");
    assert_eq!(notice.role, "system");
    assert!(notice.content.contains("Starting logical commits"));
}

#[test]
fn test_commit_push_command_starts_synthetic_user_turn() {
    let mut app = create_test_app();
    app.input = "/commit-push".to_string();
    app.cursor_pos = "/commit".len();
    assert_eq!(app.command_suggestions()[0].0, "/commit");
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();

    assert!(app.is_processing);
    assert!(app.pending_turn);
    let notice = app
        .display_messages()
        .last()
        .expect("missing launch notice");
    assert_eq!(notice.role, "system");
    assert!(notice.content.contains("Starting logical commits + push"));
}
