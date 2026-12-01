//! Actual local metadata command failure/retry checks.
//! Inbound: commands::metadata_tests. Outbound: handle_session_command -> Session transaction -> isolated storage.
use super::*;
#[test]
fn local_metadata_failures_do_not_publish_phantom_state() {
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let old = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    let result = std::panic::catch_unwind(|| {
        let mut session = crate::session::Session::create(None, None);
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "original".into(),
                cache_control: None,
            }],
        );
        session.save().unwrap();
        let mut app = App::new_for_replay_silent(session.clone());
        app.session = session;
        let path = crate::session::session_path(&app.session.id).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let journal = crate::session::session_journal_path(&app.session.id).unwrap();
        std::fs::create_dir(&journal).unwrap();
        for command in [
            "/save phantom",
            "/rename phantom",
            "/rename --clear",
            "/unsave",
        ] {
            assert!(handle_session_command(&mut app, command));
            assert!(!app.session.saved);
            assert!(app.session.custom_title.is_none());
            assert!(
                app.display_messages
                    .last()
                    .unwrap()
                    .content
                    .contains("Failed")
            );
        }
        std::fs::remove_dir(&journal).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, bytes).unwrap();
        app.memory_enabled = false;
        assert!(handle_session_command(&mut app, "/rename real"));
        assert_eq!(
            crate::session::Session::load(&app.session.id)
                .unwrap()
                .custom_title
                .as_deref(),
            Some("real")
        );
    });
    match old {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
