//! Purpose: Exercise typed session lookup and transcript export over real same-user Unix sockets.
//! Invariants: Isolated home and test-session environment protect user history; client-claimed capabilities, authorities, scopes and paths never widen access; exports land only as new files under the daemon-owned exports directory.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/server/client_lifecycle_tests/session_services.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/session_metadata.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/system_prompt.rs
//! ├── crates/jcode-app-core/src/server/session_manager.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/wire/events.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tokio [test]

#![cfg(unix)]

use super::session_metadata::{SocketClient, TestSessionEnv};
use super::system_prompt::SystemPromptSocketFixture;
use super::*;
use crate::message::{ContentBlock, Role};
use crate::protocol::command::*;
use crate::session_commands::{SESSION_LOOKUP, TRANSCRIPT_EXPORT};
use serde_json::{Value, json};

fn request(
    binding: &Value,
    command: &str,
    target: CommandTarget,
    args: Vec<(&str, ArgumentValue)>,
) -> CommandInvocation {
    CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId(format!("socket-{command}")),
        command_id: CommandId(command.into()),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: args.into_iter().map(|(k, v)| (k.into(), vec![v])).collect(),
        target,
        expected_revision: None,
        caller_identity: binding["caller_identity"].as_str().unwrap().into(),
        // Claimed capabilities are ignored; the daemon supplies its own.
        capabilities: vec!["*".into()],
        request_scope: binding["request_scope"].as_str().unwrap().into(),
        idempotency: None,
    }
}

fn authority(binding: &Value) -> AuthorityId {
    AuthorityId(binding["target"]["authority"].as_str().unwrap().into())
}

fn lookup(binding: &Value, query: &str) -> CommandInvocation {
    let host = CommandTarget::Host {
        authority: authority(binding),
    };
    request(
        binding,
        SESSION_LOOKUP,
        host,
        vec![("query", ArgumentValue::String(query.into()))],
    )
}

async fn invoke(
    client: &mut SocketClient,
    command: &str,
    request: &CommandInvocation,
) -> CommandOutcome {
    match client
        .runtime(command, vec![serde_json::to_string(request).unwrap()])
        .await
    {
        ServerEvent::RuntimeCommandResult { data, .. } => serde_json::from_value(data).unwrap(),
        other => panic!("expected typed outcome: {other:?}"),
    }
}

fn saved(title: &str) -> crate::session::Session {
    let mut session = crate::session::Session::create(None, None);
    session.custom_title = Some(title.into());
    session.save().unwrap();
    session
}

fn rejected(outcome: CommandOutcome, codes: &[ErrorCode]) {
    match outcome {
        CommandOutcome::Rejected { error } => {
            assert!(codes.contains(&error.code), "{error:?}");
            assert!(error.committed_effects.is_empty());
        }
        other => panic!("expected rejection: {other:?}"),
    }
}

#[tokio::test]
async fn lookup_socket_resolves_exact_targets_and_never_guesses() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = TestSessionEnv::new();
    let fixture = SystemPromptSocketFixture::new();
    let mut client = SocketClient::new(&fixture);
    client.subscribe(&home, None).await;
    let binding = client.inspect().await;
    let unique = saved("Socket ✓ unique");
    let first = saved("dup title");
    let second = saved("dup\ttitle");
    let disk = || std::fs::read(crate::session::session_path(&first.id).unwrap()).unwrap();
    let before = disk();
    // Lookup is read-only host work: it neither waits for nor needs the Agent.
    let agent =
        fixture.sessions.read().await[binding["target"]["session"].as_str().unwrap()].clone();
    let busy = agent.lock().await;
    for (query, by, id) in [
        (unique.id.as_str(), "id", &unique.id),
        ("Socket ✓ unique", "title", &unique.id),
    ] {
        match invoke(
            &mut client,
            "session_lookup_invoke",
            &lookup(&binding, query),
        )
        .await
        {
            CommandOutcome::Completed { data, receipts, .. } => {
                assert!(receipts.is_empty());
                assert_eq!(
                    (data["status"].as_str(), data["by"].as_str()),
                    (Some("found"), Some(by))
                );
                assert_eq!(data["session"]["session_id"], id.as_str());
            }
            other => panic!("{other:?}"),
        }
    }
    drop(busy);
    match invoke(
        &mut client,
        "session_lookup_invoke",
        &lookup(&binding, "dup title"),
    )
    .await
    {
        CommandOutcome::Completed { data, .. } => {
            assert_eq!(data["status"], "ambiguous");
            let mut ids: Vec<_> = data["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["session_id"].as_str().unwrap().to_owned())
                .collect();
            ids.sort();
            let mut want = vec![first.id.clone(), second.id.clone()];
            want.sort();
            assert_eq!(ids, want);
        }
        other => panic!("{other:?}"),
    }
    rejected(
        invoke(
            &mut client,
            "session_lookup_invoke",
            &lookup(&binding, "missing"),
        )
        .await,
        &[ErrorCode::NotFound],
    );
    let mut forged = lookup(&binding, "dup title");
    forged.target = CommandTarget::Host {
        authority: AuthorityId("daemon:foreign".into()),
    };
    rejected(
        invoke(&mut client, "session_lookup_invoke", &forged).await,
        &[ErrorCode::InvalidTarget],
    );
    let mut forged = lookup(&binding, "dup title");
    forged.request_scope = "conn-forged".into();
    rejected(
        invoke(&mut client, "session_lookup_invoke", &forged).await,
        &[ErrorCode::Unauthorized],
    );
    let mut forged = lookup(&binding, "dup title");
    forged.caller_identity = "conn-forged".into();
    rejected(
        invoke(&mut client, "session_lookup_invoke", &forged).await,
        &[ErrorCode::Unauthorized],
    );
    // A lookup id sent through the metadata route is not a metadata command.
    rejected(
        invoke(
            &mut client,
            "session_metadata_invoke",
            &lookup(&binding, "dup title"),
        )
        .await,
        &[ErrorCode::UnknownCommand],
    );
    let mut provisional = SocketClient::new(&fixture);
    let event = provisional
        .runtime(
            "session_lookup_invoke",
            vec![serde_json::to_string(&lookup(&binding, "dup title")).unwrap()],
        )
        .await;
    assert!(
        matches!(event, ServerEvent::Error { .. }),
        "pre-Subscribe lookup: {event:?}"
    );
    drop(provisional);
    assert_eq!(disk(), before);
    client.close().await;
}

fn transcript() -> crate::session::Session {
    let text = |value: &str| {
        vec![ContentBlock::Text {
            text: value.into(),
            cache_control: None,
        }]
    };
    let mut session = saved("Export 🚀 socket");
    session.add_message(Role::User, text("héllo 世界 👨\u{200D}👩\u{200D}👧"));
    session.add_message(Role::Assistant, text("first\n```sh\necho hi\n```"));
    session.add_message(
        Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: "bash".into(),
            input: json!({"command": "ls"}),
            thought_signature: None,
        }],
    );
    session.add_message(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content: "file ```x```\u{1b}[2J".into(),
            is_error: None,
        }],
    );
    session.add_message(Role::Assistant, text("final ✅"));
    session.save().unwrap();
    session
}

#[tokio::test]
async fn export_socket_creates_new_files_only_under_daemon_root() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = TestSessionEnv::new();
    let fixture = SystemPromptSocketFixture::new();
    let source = transcript();
    let mut client = SocketClient::new(&fixture);
    client.subscribe(&home, Some(&source.id)).await;
    let binding = client.inspect().await;
    assert_eq!(binding["target"]["session"], source.id.as_str());
    let ServerEvent::RuntimeCommandResult { data, .. } =
        client.runtime("session_metadata_inspect", vec![]).await
    else {
        panic!("inspect failed");
    };
    let revision = data["services"]["transcript_revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let target: CommandTarget = serde_json::from_value(binding["target"].clone()).unwrap();
    let export = |args: Vec<(&str, ArgumentValue)>| {
        request(&binding, TRANSCRIPT_EXPORT, target.clone(), args)
    };
    let exports = home._home.path().join("exports");
    let mut valid = export(vec![(
        "file_name",
        ArgumentValue::String("socket.md".into()),
    )]);
    valid.expected_revision = Some(revision);
    match invoke(&mut client, "session_export_invoke", &valid).await {
        CommandOutcome::Completed { data, receipts, .. } => {
            assert_eq!(data["path"], exports.join("socket.md").to_str().unwrap());
            assert_eq!(receipts[0].target, target);
            assert!(!receipts[0].durable);
        }
        other => panic!("{other:?}"),
    }
    let written = std::fs::read_to_string(exports.join("socket.md")).unwrap();
    assert!(written.starts_with("# Transcript: Export 🚀 socket\n"));
    assert!(written.contains("héllo 世界 👨\u{200D}👩\u{200D}👧"));
    assert!(written.contains("first\n```sh\necho hi\n```"));
    assert!(written.contains("````\nfile ```x```\u{FFFD}[2J\n````"));
    // create-new: the second export of the same name conflicts and preserves bytes.
    assert!(matches!(
        invoke(&mut client, "session_export_invoke", &valid).await,
        CommandOutcome::Conflict { .. }
    ));
    assert_eq!(
        std::fs::read_to_string(exports.join("socket.md")).unwrap(),
        written
    );
    let mut stale = valid.clone();
    stale.expected_revision = Some("transcript-v1:0:0".into());
    assert!(matches!(
        invoke(&mut client, "session_export_invoke", &stale).await,
        CommandOutcome::Conflict { .. }
    ));
    let reply = export(vec![
        ("reply", ArgumentValue::Integer(2)),
        ("format", ArgumentValue::Enum("text".into())),
        ("file_name", ArgumentValue::String("reply.txt".into())),
    ]);
    assert!(matches!(
        invoke(&mut client, "session_export_invoke", &reply).await,
        CommandOutcome::Completed { .. }
    ));
    assert_eq!(
        std::fs::read_to_string(exports.join("reply.txt")).unwrap(),
        "first\n```sh\necho hi\n```"
    );
    rejected(
        invoke(
            &mut client,
            "session_export_invoke",
            &export(vec![(
                "file_name",
                ArgumentValue::String("../escape.md".into()),
            )]),
        )
        .await,
        &[ErrorCode::InvalidArguments],
    );
    assert!(!home._home.path().join("escape.md").exists());
    let mut forged = valid.clone();
    forged.target = CommandTarget::Session {
        authority: authority(&binding),
        session: SessionId("session_foreign".into()),
    };
    rejected(
        invoke(&mut client, "session_export_invoke", &forged).await,
        &[ErrorCode::InvalidTarget],
    );
    let agent = fixture.sessions.read().await[source.id.as_str()].clone();
    let busy = agent.lock().await;
    let late = export(vec![("file_name", ArgumentValue::String("late.md".into()))]);
    tokio::time::timeout(Duration::from_millis(500), async {
        let event = client.runtime("session_export_invoke", vec![serde_json::to_string(&late).unwrap()]).await;
        assert!(matches!(event, ServerEvent::Error { message, .. } if message.to_lowercase().contains("busy")));
    })
    .await
    .expect("busy export waited on the Agent lock");
    drop(busy);
    let mut names: Vec<_> = std::fs::read_dir(&exports)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["reply.txt", "socket.md"]);
    assert!(
        fixture.captured.lock().unwrap().is_empty(),
        "export must not start a model turn"
    );
    client.close().await;
}
