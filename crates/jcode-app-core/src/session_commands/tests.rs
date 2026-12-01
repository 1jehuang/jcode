//! Purpose: Exercise authorization, scope, revision mismatch, restored metadata, failed writes and committed maintenance warnings against isolated storage.
//! Invariants: Tests use isolated HOME and JCODE_TEST_SESSION and never inspect normal session data.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/tests.rs
//! ├── crates/jcode-app-core/src/session_commands/metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: std [test]
//! └── external: tempfile [test]

use super::*;
use crate::session::Session;

pub(super) fn isolated(f: impl FnOnce()) {
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let old_home = std::env::var_os("JCODE_HOME");
    let old_test = std::env::var_os("JCODE_TEST_SESSION");
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_TEST_SESSION", "1");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    for (key, value) in [("JCODE_HOME", old_home), ("JCODE_TEST_SESSION", old_test)] {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

fn invocation(session: &Session, command: &str, arg: Option<(&str, &str)>) -> CommandInvocation {
    CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId("request-1".into()),
        command_id: CommandId(command.into()),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: arg
            .into_iter()
            .map(|(key, value)| (key.into(), vec![ArgumentValue::String(value.into())]))
            .collect(),
        target: CommandTarget::Session {
            authority: AuthorityId("owner".into()),
            session: SessionId(session.id.clone()),
        },
        expected_revision: Some(metadata_revision(session)),
        caller_identity: "authenticated".into(),
        capabilities: vec![METADATA_CAPABILITY.into()],
        request_scope: "connection-1".into(),
        idempotency: None,
    }
}
fn execute(
    session: &mut Session,
    invocation: &CommandInvocation,
    capabilities: &[String],
) -> CommandOutcome {
    execute_metadata(
        session,
        invocation,
        &MetadataAuthorityContext {
            owning_authority: &AuthorityId("owner".into()),
            caller_identity: "authenticated",
            capabilities,
            request_scope: "connection-1",
        },
    )
}
fn authorized(session: &mut Session, invocation: &CommandInvocation) -> CommandOutcome {
    execute(session, invocation, &[METADATA_CAPABILITY.into()])
}
fn committed(outcome: CommandOutcome) -> serde_json::Value {
    match outcome {
        CommandOutcome::Completed { data, receipts, .. } => {
            assert_eq!(receipts.len(), 1);
            assert!(!receipts[0].durable);
            assert!(receipts[0].revision.is_some());
            data
        }
        other => panic!("expected commit, got {other:?}"),
    }
}

#[test]
fn catalog_is_bounded_and_does_not_promote_native_aliases() {
    let catalog = metadata_catalog().unwrap();
    assert_eq!(catalog.descriptors().count(), 4);
    assert!(catalog.lookup("/save").is_none());
    assert!(catalog.lookup("/rename").is_none());
    assert!(
        catalog
            .public_help(&[METADATA_CAPABILITY.into()])
            .is_empty()
    );
}

#[test]
fn rejections_leave_live_and_persisted_original_unchanged() {
    isolated(|| {
        let mut session = Session::create(None, None);
        session.save().unwrap();
        let original = metadata_revision(&session);
        let mut requests = Vec::new();
        let valid = invocation(&session, TITLE_SET, Some(("title", "phantom")));
        let mut request = valid.clone();
        request.request_scope = "other".into();
        requests.push(request);
        let mut request = valid.clone();
        request.caller_identity = "spoof".into();
        requests.push(request);
        let mut request = valid.clone();
        request.expected_revision = Some("stale".into());
        requests.push(request);
        let mut request = valid.clone();
        request.expected_revision = None;
        requests.push(request);
        let mut request = valid.clone();
        request.target = CommandTarget::Session {
            authority: AuthorityId("elsewhere".into()),
            session: SessionId(session.id.clone()),
        };
        requests.push(request);
        let mut request = valid.clone();
        request.target = CommandTarget::Session {
            authority: AuthorityId("owner".into()),
            session: SessionId("../other".into()),
        };
        requests.push(request);
        let mut request = valid.clone();
        request
            .arguments
            .insert("unknown".into(), vec![ArgumentValue::Boolean(true)]);
        requests.push(request);
        for request in requests {
            assert!(matches!(
                authorized(&mut session, &request),
                CommandOutcome::Rejected { .. } | CommandOutcome::Conflict { .. }
            ));
            assert_eq!(metadata_revision(&session), original);
            assert_eq!(
                metadata_revision(&Session::load(&session.id).unwrap()),
                original
            );
        }
        // Client capability claims cannot supply the missing trusted capability.
        assert!(matches!(
            execute(&mut session, &valid, &[]),
            CommandOutcome::Rejected { .. }
        ));
        let mut request = valid;
        request.idempotency = Some(IdempotencyClaim {
            key: "key".into(),
            request_hash: "hash".into(),
            authority: AuthorityId("owner".into()),
            retained_until_unix_ms: u64::MAX,
        });
        assert!(matches!(
            authorized(&mut session, &request),
            CommandOutcome::Unsupported { .. }
        ));
        assert_eq!(metadata_revision(&session), original);
        assert_eq!(
            metadata_revision(&Session::load(&session.id).unwrap()),
            original
        );
    });
}

#[test]
fn bookmark_title_coupling_and_exact_strings_restore_from_disk() {
    isolated(|| {
        let mut session = Session::create(None, None);
        session.save().unwrap();
        for (command, argument, saved, label, title) in [
            (
                BOOKMARK_SET,
                Some(("label", "  \"quoted\"\nlabel  ")),
                true,
                Some("\"quoted\"\nlabel"),
                Some("\"quoted\"\nlabel"),
            ),
            (
                TITLE_SET,
                Some(("title", "  'new title'  ")),
                true,
                Some("\"quoted\"\nlabel"),
                Some("'new title'"),
            ),
            (BOOKMARK_CLEAR, None, false, None, Some("'new title'")),
            (TITLE_CLEAR, None, false, None, None),
            (BOOKMARK_SET, Some(("label", "   ")), true, None, None),
            (TITLE_SET, Some(("title", "   ")), true, None, None),
        ] {
            let request = invocation(&session, command, argument);
            committed(authorized(&mut session, &request));
            let loaded = Session::load(&session.id).unwrap();
            assert_eq!(loaded.saved, saved);
            assert_eq!(loaded.save_label.as_deref(), label);
            assert_eq!(loaded.custom_title.as_deref(), title);
            assert_eq!(metadata_revision(&loaded), metadata_revision(&session));
        }
    });
}

#[test]
fn failed_write_rolls_back_without_receipt_and_original_restores() {
    isolated(|| {
        let mut session = Session::create(None, None);
        session.save().unwrap();
        let original_revision = metadata_revision(&session);
        let path = crate::session::session_path(&session.id).unwrap();
        let original = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let request = invocation(&session, BOOKMARK_SET, Some(("label", "phantom")));
        match authorized(&mut session, &request) {
            CommandOutcome::Failed { error } => assert!(error.committed_effects.is_empty()),
            other => panic!("expected write failure, got {other:?}"),
        }
        assert_eq!(metadata_revision(&session), original_revision);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, original).unwrap();
        assert_eq!(
            metadata_revision(&Session::load(&session.id).unwrap()),
            original_revision
        );
    });
}

#[test]
fn committed_append_with_checkpoint_warning_has_success_receipt() {
    isolated(|| {
        let mut full = Session::create(None, None);
        full.add_message(
            crate::message::Role::User,
            vec![crate::message::ContentBlock::Text {
                text: "x".repeat(1_100_000),
                cache_control: None,
            }],
        );
        full.save().unwrap();
        // Public startup loader supplies a transcript-stripped stub. Its checkpoint
        // guard deterministically refuses rewriting the persisted full transcript.
        let mut session = Session::load_startup_stub(&full.id).unwrap();
        let journal = crate::session::session_journal_path(&session.id).unwrap();
        let mut padding = vec![b' '; 530_000];
        padding.push(b'\n');
        std::fs::write(&journal, padding).unwrap();
        let request = invocation(&session, TITLE_SET, Some(("title", "committed")));
        let data = committed(authorized(&mut session, &request));
        assert_eq!(
            data["maintenance_warning"],
            "session.metadata.maintenance_warning"
        );
        assert_eq!(session.custom_title.as_deref(), Some("committed"));
        let loaded = Session::load(&session.id).unwrap();
        assert_eq!(loaded.custom_title.as_deref(), Some("committed"));
        assert_eq!(loaded.messages.len(), 1);
    });
}
