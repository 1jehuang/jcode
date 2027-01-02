#[test]
fn at_symbol_lists_project_files_and_enter_selects_mention() {
    let mut app = create_test_app();
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(temp.path().join("README.md"), "# demo").unwrap();
    std::fs::create_dir_all(temp.path().join("target")).unwrap();
    std::fs::write(temp.path().join("target/generated.rs"), "x").unwrap();
    app.session.working_dir = Some(temp.path().to_string_lossy().to_string());

    app.input = "explain @".to_string();
    app.cursor_pos = app.input.len();
    let suggestions = app.command_suggestions();
    let names: Vec<&str> = suggestions.iter().map(|(cmd, _)| cmd.as_str()).collect();
    assert!(names.contains(&"@README.md"), "{names:?}");
    assert!(names.contains(&"@src/main.rs"), "{names:?}");
    assert!(!names.contains(&"@target/generated.rs"), "{names:?}");

    let index = suggestions
        .iter()
        .position(|(cmd, _)| cmd == "@src/main.rs")
        .expect("main.rs should be suggested");
    app.command_suggestion_selected = index;
    assert!(app.accept_selected_command_suggestion());
    assert_eq!(app.input(), "explain @src/main.rs ");
    assert_eq!(app.cursor_pos, app.input.len());
    assert!(app.command_suggestions().is_empty());
}

#[test]
fn at_filter_matches_query_and_tab_inserts_mention() {
    let mut app = create_test_app();
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(temp.path().join("README.md"), "# demo").unwrap();
    app.session.working_dir = Some(temp.path().to_string_lossy().to_string());

    app.input = "review @main".to_string();
    app.cursor_pos = app.input.len();
    let suggestions = app.command_suggestions();
    assert_eq!(suggestions[0].0, "@src/main.rs");
    assert!(app.autocomplete());
    assert_eq!(app.input(), "review @src/main.rs ");
    assert_eq!(app.cursor_pos, app.input.len());
    assert!(app.command_suggestions().is_empty());
}

#[test]
fn at_suggestion_enter_completes_embedded_mention_and_preserves_suffix() {
    let mut app = create_test_app();
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("README.md"), "# demo").unwrap();
    app.session.working_dir = Some(temp.path().to_string_lossy().to_string());

    app.input = "check @REA please".to_string();
    app.cursor_pos = "check @REA".len();
    assert!(app.handle_command_suggestion_key(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE
    ));
    assert_eq!(app.input(), "check @README.md please");
    assert_eq!(app.cursor_pos, "check @README.md".len());
}

#[test]
fn at_suggestions_ignore_emails_and_processing_input() {
    let mut app = create_test_app();
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("README.md"), "# demo").unwrap();
    app.session.working_dir = Some(temp.path().to_string_lossy().to_string());

    app.input = "mail me@example.com".to_string();
    app.cursor_pos = app.input.len();
    assert!(app.command_suggestions().is_empty());

    app.input = "@".to_string();
    app.cursor_pos = 1;
    app.is_processing = true;
    assert!(app.command_suggestions().is_empty());
}

#[test]
fn at_mention_suggestions_rank_and_skip_heavy_dirs() {
    let mut app = create_test_app();
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("docs")).unwrap();
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::create_dir_all(temp.path().join("node_modules")).unwrap();
    std::fs::write(temp.path().join("docs/main-guide.md"), "# guide").unwrap();
    std::fs::write(temp.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(temp.path().join("node_modules/main.js"), "x").unwrap();
    app.session.working_dir = Some(temp.path().to_string_lossy().to_string());

    app.input = "@src/ma".to_string();
    app.cursor_pos = app.input.len();
    let suggestions = app.command_suggestions();
    assert_eq!(
        suggestions
            .iter()
            .map(|(cmd, _)| cmd.as_str())
            .collect::<Vec<_>>(),
        vec!["@src/main.rs"]
    );
    assert_eq!(suggestions[0].1, "Rust");

    app.input = "@main".to_string();
    app.cursor_pos = app.input.len();
    let suggestions = app.command_suggestions();
    let commands: Vec<&str> = suggestions.iter().map(|(cmd, _)| cmd.as_str()).collect();
    assert!(commands.contains(&"@src/main.rs"), "{commands:?}");
    assert!(commands.contains(&"@docs/main-guide.md"), "{commands:?}");
    assert!(!commands.contains(&"@node_modules/main.js"), "{commands:?}");
}
