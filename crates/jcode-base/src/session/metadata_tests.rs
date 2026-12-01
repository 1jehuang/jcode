//! Metadata commit regressions through actual snapshot/journal storage.
//! Inbound: session::metadata tests. Outbound: isolated home -> failed save -> reload/retry.
use super::*;
use crate::message::{ContentBlock, Role};

fn isolated(f: impl FnOnce()) {
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let old = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    match old {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn metadata_precommit_failure_rolls_back_then_retry_persists() {
    isolated(|| {
        let mut session = Session::create(None, None);
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".into(),
                cache_control: None,
            }],
        );
        session.save().unwrap();
        let path = crate::session::session_path(&session.id).unwrap();
        let original = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let before = (
            session.custom_title.clone(),
            session.saved,
            session.save_label.clone(),
            session.updated_at,
        );
        assert!(
            session
                .set_saved_persisted(true, Some("phantom".into()))
                .is_err()
        );
        assert_eq!(
            (
                session.custom_title.clone(),
                session.saved,
                session.save_label.clone(),
                session.updated_at
            ),
            before
        );
        assert!(
            session
                .rename_title_persisted(Some("phantom".into()), None)
                .is_err()
        );
        assert_eq!(
            (
                session.custom_title.clone(),
                session.saved,
                session.save_label.clone(),
                session.updated_at
            ),
            before
        );
        assert!(session.set_planning_mode_persisted(true).is_err());
        assert!(!session.planning_mode);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, original).unwrap();
        session.set_planning_mode_persisted(true).unwrap();
        assert!(Session::load(&session.id).unwrap().planning_mode);
        session
            .set_saved_persisted(true, Some("real".into()))
            .unwrap();
        assert_eq!(
            Session::load(&session.id).unwrap().custom_title.as_deref(),
            Some("real")
        );
        session.set_saved_persisted(false, None).unwrap();
        session.rename_title_persisted(None, None).unwrap();
        let loaded = Session::load(&session.id).unwrap();
        assert!(!loaded.saved);
        assert!(loaded.custom_title.is_none());
    });
}

#[test]
fn planning_mode_defaults_false_for_legacy_snapshots_and_survives_all_loaders() {
    isolated(|| {
        let mut session = Session::create(None, None);
        session.save_prepared().unwrap();
        let path = crate::session::session_path(&session.id).unwrap();
        let mut legacy = serde_json::to_value(&session).unwrap();
        legacy.as_object_mut().unwrap().remove("planning_mode");
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(!Session::load(&session.id).unwrap().planning_mode);
        assert!(
            !Session::load_startup_stub(&session.id)
                .unwrap()
                .planning_mode
        );
        assert!(
            !Session::load_for_remote_startup(&session.id)
                .unwrap()
                .planning_mode
        );
        session.set_planning_mode_persisted(true).unwrap();
        assert!(Session::load(&session.id).unwrap().planning_mode);
        assert!(
            Session::load_startup_stub(&session.id)
                .unwrap()
                .planning_mode
        );
        assert!(
            Session::load_for_remote_startup(&session.id)
                .unwrap()
                .planning_mode
        );
    });
}

#[test]
fn metadata_committed_journal_checkpoint_failure_returns_warning_and_keeps_state() {
    isolated(|| {
        let mut session = Session::create(None, None);
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "x".repeat(1_100_000),
                cache_control: None,
            }],
        );
        session.save().unwrap();
        let journal = crate::session::session_journal_path(&session.id).unwrap();
        // Whitespace plus a newline is a valid empty journal prefix.
        let mut padding = vec![b' '; 530_000];
        padding.push(b'\n');
        std::fs::write(&journal, padding).unwrap();
        // A transcript-stripped guard gives a deterministic post-append checkpoint error.
        session.persist_state.transcript_stripped = true;
        let result = session
            .rename_title_persisted(Some("committed".into()), None)
            .unwrap();
        assert!(result.maintenance_warning().is_some());
        assert_eq!(session.custom_title.as_deref(), Some("committed"));
        assert_eq!(
            Session::load(&session.id).unwrap().custom_title.as_deref(),
            Some("committed")
        );
    });
}
