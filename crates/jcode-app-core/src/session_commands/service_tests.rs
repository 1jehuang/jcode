//! Purpose: Exercise session lookup, transcript export rendering, typed admission and create-new destinations against isolated storage.
//! Invariants: Tests use isolated JCODE_HOME and JCODE_TEST_SESSION through the shared helper and temporary destination roots, never normal user data.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/service_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/destination.rs
//! ├── crates/jcode-app-core/src/session_commands/export.rs
//! ├── crates/jcode-app-core/src/session_commands/lookup.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/services.rs
//! ├── crates/jcode-app-core/src/session_commands/tests.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tempfile [test]

use super::destination::{DestinationError, write_create_new};
use super::tests::isolated;
use super::*;
use crate::message::{ContentBlock, Role};
use crate::session::{Session, StoredCompactionState, TranscriptSelection, TranscriptSnapshot};

const OWNER: &str = "owner";
const SCOPE: &str = "connection-1";

fn text(value: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text {
        text: value.into(),
        cache_control: None,
    }]
}

fn titled(title: &str) -> Session {
    let mut session = Session::create(None, None);
    session.custom_title = Some(title.into());
    session.save().unwrap();
    session
}

fn invocation(
    command: &str,
    target: CommandTarget,
    args: &[(&str, ArgumentValue)],
) -> CommandInvocation {
    CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId("service-1".into()),
        command_id: CommandId(command.into()),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: args
            .iter()
            .map(|(k, v)| ((*k).into(), vec![v.clone()]))
            .collect(),
        target,
        expected_revision: None,
        caller_identity: "authenticated".into(),
        capabilities: vec!["*".into()],
        request_scope: SCOPE.into(),
        idempotency: None,
    }
}

fn trusted<'a>(
    authority: &'a AuthorityId,
    capabilities: &'a [String],
) -> MetadataAuthorityContext<'a> {
    MetadataAuthorityContext {
        owning_authority: authority,
        caller_identity: "authenticated",
        capabilities,
        request_scope: SCOPE,
    }
}

fn host() -> CommandTarget {
    CommandTarget::Host {
        authority: AuthorityId(OWNER.into()),
    }
}

fn query(value: &str) -> [(&'static str, ArgumentValue); 1] {
    [("query", ArgumentValue::String(value.into()))]
}

#[test]
fn title_sanitization_is_stable_and_preserves_unicode() {
    for (raw, clean) in [
        ("  Plan\n\tv2\u{1b}[31m  ", "Plan v2 [31m"),
        ("\u{202E}evil\u{2066} name\u{FEFF}", "evil name"),
        (
            "家族 👨\u{200D}👩\u{200D}👧 Café",
            "家族 👨\u{200D}👩\u{200D}👧 Café",
        ),
        ("\u{0}\u{200B}\n", ""),
    ] {
        assert_eq!(sanitize_title(raw), clean);
        assert_eq!(sanitize_title(&sanitize_title(raw)), sanitize_title(raw));
    }
    assert_ne!(sanitize_title("Plan"), sanitize_title("plan"));
}

#[test]
fn lookup_resolves_id_unique_and_duplicate_titles_without_writing() {
    isolated(|| {
        let unique = titled("Release  notes\u{7}");
        let first = titled("Shared 名前");
        let second = titled(" Shared\n名前 ");
        let snapshots: Vec<_> = [&unique, &first, &second]
            .iter()
            .map(|s| std::fs::read(crate::session::session_path(&s.id).unwrap()).unwrap())
            .collect();
        match lookup_session(&unique.id).unwrap() {
            LookupOutcome::Found { by, session, .. } => {
                assert_eq!(
                    (by, session.session_id.as_str()),
                    ("id", unique.id.as_str())
                );
                assert_eq!(session.title.as_deref(), Some("Release notes"));
            }
            other => panic!("{other:?}"),
        }
        match lookup_session("Release notes").unwrap() {
            LookupOutcome::Found {
                by: "title",
                session,
                skipped: 0,
            } => assert_eq!(session.session_id, unique.id),
            other => panic!("{other:?}"),
        }
        match lookup_session("Shared 名前").unwrap() {
            LookupOutcome::Ambiguous { candidates, .. } => {
                let mut ids: Vec<_> = candidates.iter().map(|c| c.session_id.clone()).collect();
                ids.sort();
                let mut want = vec![first.id.clone(), second.id.clone()];
                want.sort();
                assert_eq!(ids, want);
            }
            other => panic!("duplicate title must not guess: {other:?}"),
        }
        assert!(matches!(
            lookup_session("shared 名前").unwrap(),
            LookupOutcome::NotFound { .. }
        ));
        assert!(matches!(
            lookup_session("../sessions/x").unwrap(),
            LookupOutcome::NotFound { .. }
        ));
        assert_eq!(
            lookup_session(" \u{200B}\n").unwrap(),
            LookupOutcome::InvalidQuery
        );
        for (session, before) in [&unique, &first, &second].iter().zip(snapshots) {
            let path = crate::session::session_path(&session.id).unwrap();
            assert_eq!(
                std::fs::read(path).unwrap(),
                before,
                "lookup must be read-only"
            );
        }
    });
}

#[test]
fn lookup_skips_corrupt_and_recovery_pending_sessions_without_completing_them() {
    isolated(|| {
        let kept = titled("dup");
        let pending = titled("dup");
        let path = crate::session::session_path(&pending.id).unwrap();
        let marker = path.with_extension("rewind-pending.json");
        std::fs::copy(&path, &marker).unwrap();
        let dir = path.parent().unwrap();
        std::fs::write(dir.join("broken.json"), b"{not json").unwrap();
        match lookup_session("dup").unwrap() {
            LookupOutcome::Found {
                session, skipped, ..
            } => {
                assert_eq!(session.session_id, kept.id);
                assert_eq!(skipped, 2, "incomplete scans must say so");
            }
            other => panic!("{other:?}"),
        }
        assert!(marker.exists(), "lookup must not finish rewind recovery");
        assert_eq!(
            lookup_session(&pending.id).unwrap(),
            LookupOutcome::NotFound { skipped: 1 }
        );
        // The recovery marker itself is never addressable as a session ID.
        assert!(matches!(
            lookup_session(&format!("{}.rewind-pending", pending.id)).unwrap(),
            LookupOutcome::NotFound { .. }
        ));
    });
}

#[test]
fn typed_lookup_trusts_only_owner_context() {
    isolated(|| {
        let session = titled("typed");
        let authority = AuthorityId(OWNER.into());
        let caps = [LOOKUP_CAPABILITY.to_owned()];
        let valid = invocation(SESSION_LOOKUP, host(), &query("typed"));
        match execute_lookup(&valid, &trusted(&authority, &caps)) {
            CommandOutcome::Completed { data, receipts, .. } => {
                assert!(receipts.is_empty());
                assert_eq!(data["status"], "found");
                assert_eq!(data["session"]["session_id"], session.id.as_str());
            }
            other => panic!("{other:?}"),
        }
        // Client-claimed "*" capability cannot replace the trusted one.
        assert!(matches!(
            execute_lookup(&valid, &trusted(&authority, &[])),
            CommandOutcome::Rejected { .. }
        ));
        let mut forged = Vec::new();
        let mut request = valid.clone();
        request.request_scope = "other".into();
        forged.push(request);
        let mut request = valid.clone();
        request.caller_identity = "spoof".into();
        forged.push(request);
        let mut request = valid.clone();
        request.target = CommandTarget::Host {
            authority: AuthorityId("elsewhere".into()),
        };
        forged.push(request);
        let mut request = valid.clone();
        request.command_id = CommandId(TRANSCRIPT_EXPORT.into());
        forged.push(request);
        for request in forged {
            assert!(matches!(
                execute_lookup(&request, &trusted(&authority, &caps)),
                CommandOutcome::Rejected { .. }
            ));
        }
        let missing = invocation(SESSION_LOOKUP, host(), &query("absent"));
        match execute_lookup(&missing, &trusted(&authority, &caps)) {
            CommandOutcome::Rejected { error } => assert_eq!(error.code, ErrorCode::NotFound),
            other => panic!("{other:?}"),
        }
    });
}

/// user, assistant(fenced code), assistant(tool-only), user(tool result), assistant(final).
fn transcript_session() -> Session {
    let mut session = Session::create(None, None);
    session.custom_title = Some("Exp\u{1b}ort 🚀".into());
    session.add_message(Role::User, text("héllo 世界 👨\u{200D}👩\u{200D}👧"));
    session.add_message(Role::Assistant, text("first\n```rust\nfn main() {}\n```\n"));
    session.add_message(
        Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "ls"}),
            thought_signature: None,
        }],
    );
    session.add_message(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content: "out ```inner``` \u{1b}[2J done\r\n".into(),
            is_error: None,
        }],
    );
    session.add_message(Role::Assistant, text("final ✅"));
    session
}

#[test]
fn export_renders_unicode_fences_tools_and_compaction_provenance() {
    let mut session = transcript_session();
    session.compaction = Some(std::sync::Arc::new(StoredCompactionState {
        summary_text: "summary".into(),
        openai_encrypted_content: None,
        covers_up_to_turn: 1,
        original_turn_count: 1,
        compacted_count: 2,
    }));
    let before = serde_json::to_string(&session.messages).unwrap();
    let snapshot = ExportSnapshot::capture(&session, ExportSelection::All).unwrap();
    let markdown = render(&snapshot, ExportFormat::Markdown);
    assert!(markdown.starts_with("# Transcript: Exp ort 🚀\n"));
    assert!(markdown.contains("héllo 世界 👨\u{200D}👩\u{200D}👧"));
    assert!(markdown.contains("first\n```rust\nfn main() {}\n```\n"));
    assert!(
        markdown.contains("## Tool result: bash\n\n````\nout ```inner``` \u{FFFD}[2J done\n````\n")
    );
    assert!(markdown.contains("final ✅"));
    assert!(!markdown.contains('\u{1b}') && !markdown.contains('\r'));
    let provenance = markdown.find("Compacted history: the first 2").unwrap();
    let first = markdown.find("héllo").unwrap();
    let boundary = markdown.find("--- End of compacted history ---").unwrap();
    assert!(
        provenance < first && first < boundary && boundary < markdown.find("Tool result").unwrap()
    );
    assert!(
        !markdown.contains("Redraw"),
        "UI lazy-window text must not leak"
    );
    let plain = render(&snapshot, ExportFormat::Text);
    assert!(plain.contains("[Tool result: bash]\nout ```inner```"));
    assert_eq!(serde_json::to_string(&session.messages).unwrap(), before);
}

#[test]
fn reply_ordinals_count_assistant_replies_not_tool_messages() {
    let session = transcript_session();
    for (from_latest, from_start, body) in [(1, 1, "final ✅"), (2, 0, "first\n```rust")] {
        let snapshot =
            ExportSnapshot::capture(&session, ExportSelection::LatestReply(from_latest)).unwrap();
        assert!(render(&snapshot, ExportFormat::Text).starts_with(body));
        let oracle = TranscriptSnapshot::from_session(
            &session,
            TranscriptSelection::AssistantReply(from_start),
        )
        .unwrap();
        let index = snapshot.rows[0].stored_index.unwrap();
        assert_eq!(session.messages[index].id, oracle.messages[0].id);
    }
    assert!(ExportSnapshot::capture(&session, ExportSelection::LatestReply(3)).is_none());
}

#[test]
fn export_redacts_secrets() {
    let mut session = Session::create(None, None);
    let secret = format!("ghp_{}", "a".repeat(36));
    session.add_message(Role::Assistant, text(&format!("key {secret}")));
    let snapshot = ExportSnapshot::capture(&session, ExportSelection::All).unwrap();
    assert!(!render(&snapshot, ExportFormat::Markdown).contains(&secret));
}

#[test]
fn destination_is_create_new_and_never_overwrites() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("exports");
    let path = write_create_new(&dir, "a.md", "één".as_bytes()).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "één");
    assert!(matches!(
        write_create_new(&dir, "a.md", b"other"),
        Err(DestinationError::Exists)
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "één");
    for name in [
        "", "../x.md", "a/b.md", "..", ".hidden", "/abs.md", "x\n.md", "c\\d.md",
    ] {
        assert!(
            matches!(
                write_create_new(&dir, name, b"x"),
                Err(DestinationError::InvalidName)
            ),
            "{name:?}"
        );
    }
    #[cfg(unix)]
    {
        let victim = root.path().join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("link.md")).unwrap();
        assert!(matches!(
            write_create_new(&dir, "link.md", b"evil"),
            Err(DestinationError::Exists)
        ));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        let swapped = root.path().join("swapped");
        std::os::unix::fs::symlink(root.path(), &swapped).unwrap();
        assert!(matches!(
            write_create_new(&swapped, "b.md", b"x"),
            Err(DestinationError::Unavailable)
        ));
        assert!(!root.path().join("b.md").exists());
    }
    let leftovers = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn concurrent_create_new_has_exactly_one_complete_winner() {
    let root = tempfile::tempdir().unwrap();
    for round in 0..16 {
        let name = format!("race-{round}.txt");
        let results: Vec<_> = (0..4u8)
            .map(|writer| {
                let (dir, name) = (root.path().to_owned(), name.clone());
                std::thread::spawn(move || {
                    write_create_new(&dir, &name, &vec![b'a' + writer; 256 * 1024]).map(|_| writer)
                })
            })
            .map(|handle| handle.join().unwrap())
            .collect();
        let winners: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(winners.len(), 1);
        assert!(
            results
                .iter()
                .filter(|r| matches!(r, Err(DestinationError::Exists)))
                .count()
                == 3
        );
        let bytes = std::fs::read(root.path().join(&name)).unwrap();
        assert_eq!(bytes, vec![b'a' + *winners[0]; 256 * 1024]);
    }
}

#[test]
fn typed_export_binds_revision_authority_and_destination() {
    isolated(|| {
        let mut session = transcript_session();
        session.save().unwrap();
        let root = tempfile::tempdir().unwrap();
        let authority = AuthorityId(OWNER.into());
        let caps = [EXPORT_CAPABILITY.to_owned()];
        let target = CommandTarget::Session {
            authority: authority.clone(),
            session: SessionId(session.id.clone()),
        };
        let name = [("file_name", ArgumentValue::String("t.md".into()))];
        let mut valid = invocation(TRANSCRIPT_EXPORT, target.clone(), &name);
        valid.expected_revision = Some(transcript_revision(&session));
        let prepared = prepare_export(&session, &valid, &trusted(&authority, &caps)).unwrap();
        match commit_export(prepared, root.path()) {
            CommandOutcome::Completed { receipts, .. } => {
                assert_eq!(receipts[0].target, target);
                assert_eq!(
                    receipts[0].committed_effects,
                    vec![TRANSCRIPT_EXPORT.to_owned()]
                );
                assert!(!receipts[0].durable);
            }
            other => panic!("{other:?}"),
        }
        let written = std::fs::read_to_string(root.path().join("t.md")).unwrap();
        let prepared = prepare_export(&session, &valid, &trusted(&authority, &caps)).unwrap();
        assert!(matches!(
            commit_export(prepared, root.path()),
            CommandOutcome::Conflict { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(root.path().join("t.md")).unwrap(),
            written
        );
        let mut stale = valid.clone();
        stale.expected_revision = Some("transcript-v1:0:0".into());
        assert!(matches!(
            prepare_export(&session, &stale, &trusted(&authority, &caps)),
            Err(CommandOutcome::Conflict { .. })
        ));
        assert!(matches!(
            prepare_export(&session, &valid, &trusted(&authority, &[])),
            Err(CommandOutcome::Rejected { .. })
        ));
        for (key, value) in [
            ("file_name", ArgumentValue::String("../escape.md".into())),
            ("reply", ArgumentValue::Integer(0)),
            ("format", ArgumentValue::Enum("html".into())),
        ] {
            let request = invocation(TRANSCRIPT_EXPORT, target.clone(), &[(key, value)]);
            assert!(matches!(
                prepare_export(&session, &request, &trusted(&authority, &caps)),
                Err(CommandOutcome::Rejected { .. })
            ));
        }
        let missing = invocation(
            TRANSCRIPT_EXPORT,
            target,
            &[("reply", ArgumentValue::Integer(9))],
        );
        match prepare_export(&session, &missing, &trusted(&authority, &caps)) {
            Err(CommandOutcome::Rejected { error }) => assert_eq!(error.code, ErrorCode::NotFound),
            _ => panic!("missing reply must be rejected"),
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    });
}
