//! Purpose: protect consent and host boundaries during completion extraction.
//! Invariants: Completion cannot add consent or enumerate local private state under SSH.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/tests/completion_contract_boundaries.rs
//! ├── crates/jcode-tui/src/tui/app/commands_dispatch.rs
//! ├── crates/jcode-tui/src/tui/app/completion_navigation.rs
//! ├── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
//! ├── crates/jcode-tui/src/tui/app/tests.rs
//! └── external: std [test]

use super::*;

#[test]
fn completion_cloud_requires_explicit_yes_prefix() {
    let app = create_test_app();
    for input in ["/cloud ", "/cloud replace ", "/cloud replace --"] {
        let candidates = app.get_suggestions_for(input);
        assert!(
            candidates.iter().all(|(c, _)| !c.contains("--yes")),
            "{input}: {candidates:?}"
        );
    }
    assert!(
        app.get_suggestions_for("/cloud replace --y")
            .iter()
            .any(|(c, _)| c == "/cloud replace --yes")
    );
}

#[test]
fn completion_reset_review_ranks_before_confirmation() {
    let mut app = create_test_app();
    for input in ["/reset usage limits openai ", "/reset usage limits claude "] {
        let candidates = app.get_suggestions_for(input);
        assert_eq!(
            candidates.first().map(|(c, _)| c.as_str()),
            Some(input.trim_end())
        );
        app.set_input_for_test(input);
        assert!(!app.accept_selected_command_suggestion());
        assert_eq!(app.input(), input);
    }
}

#[test]
fn completion_ssh_never_enumerates_local_argument_data() {
    let thread = std::thread::current();
    let name = thread.name().expect("named test thread");
    if super::super::commands_dispatch::ssh_test_runs_in_child(name) {
        return;
    }
    let mut app = create_test_app();
    app.is_remote = true;
    for input in [
        "/accounts ",
        "/login ",
        "/goals show ",
        "/config ",
        "/cloud ",
    ] {
        // The SSH gate returns only top-level catalog matches, never local argument expansion.
        assert!(app.get_suggestions_for(input).is_empty(), "{input}");
    }
    let candidates = app.get_suggestions_for("/mod");
    assert!(candidates.iter().any(|(c, _)| c == "/model"));
}
