//! `/skills` must reload the daemon's shared skill registry in every daemon
//! session, not only over SSH. Before this the runtime-command gate only let
//! `poke` through in non-SSH remote mode, so `/skills` fell through to the
//! laptop-side `handle_info_command`, which reloads the registry inside the
//! TUI process and leaves the daemon (the process that actually builds the
//! system prompt) untouched.

use super::*;

#[test]
fn key_handling_skills_submits_runtime_command_in_non_ssh_remote_session() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    // The gate under test is the non-SSH one: SSH already routed `/skills`.
    assert!(
        !crate::tui::is_ssh_remote(),
        "fixture: JCODE_SSH_REMOTE must be unset for the non-SSH remote gate"
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    for input in ["/skills", "/skills extra-arg"] {
        let mut app = app_mod::tests::create_test_app();
        app.is_remote = true;
        app.input = input.into();
        app.cursor_pos = app.input.len();
        let mut remote = RemoteConnection::dummy();
        let peer = remote.take_dummy_peer().unwrap();
        let mut reader = BufReader::new(peer);
        runtime.block_on(async {
            app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote)
                .await
                .unwrap();
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line))
                .await
                .expect("Enter on /skills must emit a wire request")
                .expect("read request line");
            let request: crate::protocol::Request = serde_json::from_str(&line).unwrap();
            assert!(
                matches!(
                    request,
                    crate::protocol::Request::RuntimeCommand { command, .. }
                        if command == "skills"
                ),
                "{input}: {line}"
            );
        });
        // Control traffic only: no turn is started and the composer was
        // consumed by the submission.
        assert!(!app.is_processing, "{input}");
        assert!(!app.pending_turn, "{input}");
        assert!(app.queued_messages.is_empty(), "{input}");
        assert!(app.input.is_empty(), "{input}");
        assert!(
            app.status_notice
                .as_ref()
                .is_some_and(|(notice, _)| notice.contains("Requested remote skills")),
            "{input}: {:?}",
            app.status_notice
        );
    }
}

/// Widening the gate must not change in-process (non-remote) sessions: the
/// remote key handler is only installed for remote sessions, and the local
/// `/skills` report is still built on the laptop by `handle_info_command`.
#[test]
fn key_handling_skills_keeps_in_process_report_for_local_sessions() {
    assert!(!crate::tui::is_ssh_remote());
    let mut app = app_mod::tests::create_test_app();
    assert!(!app.is_remote);
    let count = app.display_messages.len();
    assert!(app_mod::state_ui::handle_info_command(&mut app, "/skills"));
    assert_eq!(app.display_messages.len(), count + 1);
    let notice = app.display_messages.last().unwrap();
    assert_eq!(notice.role, "system");
    assert_eq!(notice.title.as_deref(), Some("Skills"));
    assert!(!app.is_processing);
    assert!(!app.pending_turn);
}
