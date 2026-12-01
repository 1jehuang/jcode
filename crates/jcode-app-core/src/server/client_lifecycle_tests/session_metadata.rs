//! Purpose: Exercise typed metadata inspection and mutation over real same-user Unix sockets.
//! Invariants: Isolated home and test-session environment protect user history; rejected requests cannot persist or queue effects and receipts never claim power-loss durability.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/server/client_lifecycle_tests/session_metadata.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/system_prompt.rs
//! ├── crates/jcode-app-core/src/server/session_manager.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/wire.rs
//! ├── crates/jcode-protocol/src/wire/events.rs
//! ├── crates/jcode-transport/src/lib.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tokio [test]

#![cfg(unix)]

use super::system_prompt::SystemPromptSocketFixture;
use super::*;
use crate::protocol::command::*;
use crate::session_commands::{BOOKMARK_CLEAR, BOOKMARK_SET, TITLE_CLEAR, TITLE_SET};
use serde_json::{Value, json};

pub(super) struct TestSessionEnv(Option<std::ffi::OsString>);
impl TestSessionEnv {
    pub(super) fn new() -> Self {
        let previous = std::env::var_os("JCODE_TEST_SESSION");
        crate::env::set_var("JCODE_TEST_SESSION", "1");
        Self(previous)
    }
}
impl Drop for TestSessionEnv {
    fn drop(&mut self) {
        match self.0.take() {
            Some(previous) => crate::env::set_var("JCODE_TEST_SESSION", previous),
            None => crate::env::remove_var("JCODE_TEST_SESSION"),
        }
    }
}

pub(super) struct SocketClient {
    task: Option<tokio::task::JoinHandle<Result<()>>>,
    reader: BufReader<crate::transport::ReadHalf>,
    writer: crate::transport::WriteHalf,
    next_id: u64,
}
impl Drop for SocketClient {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
impl SocketClient {
    pub(super) fn new(fixture: &SystemPromptSocketFixture) -> Self {
        let (task, stream) = fixture.connect();
        let (reader, writer) = stream.into_split();
        Self {
            task: Some(task),
            reader: BufReader::new(reader),
            writer,
            next_id: 800,
        }
    }

    async fn exchange(&mut self, mut request: Value) -> ServerEvent {
        self.next_id += 1;
        let id = self.next_id;
        request["id"] = json!(id);
        tokio::time::timeout(Duration::from_secs(5), async {
            self.writer
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            loop {
                let mut line = String::new();
                assert!(
                    self.reader.read_line(&mut line).await.unwrap() > 0,
                    "socket closed"
                );
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                let value = serde_json::to_value(&event).unwrap();
                if value["id"].as_u64() == Some(id) {
                    if matches!(event, ServerEvent::Ack { .. }) {
                        continue;
                    }
                    return event;
                }
            }
        })
        .await
        .expect("metadata socket response timed out")
    }

    pub(super) async fn subscribe(
        &mut self,
        home: &IsolatedReloadRecoveryEnv,
        target: Option<&str>,
    ) {
        let event = self
            .exchange(json!({"type":"subscribe", "working_dir":home._home.path(),
            "target_session_id":target, "continue_on_disconnect":true}))
            .await;
        // Subscribe may send History before its terminal Done.
        if !matches!(event, ServerEvent::Done { .. }) {
            let id = self.next_id;
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let mut line = String::new();
                    assert!(self.reader.read_line(&mut line).await.unwrap() > 0);
                    let event: ServerEvent = serde_json::from_str(&line).unwrap();
                    assert!(!matches!(event, ServerEvent::Error { .. }), "{event:?}");
                    if matches!(event, ServerEvent::Done { id: done } if done == id) {
                        break;
                    }
                }
            })
            .await
            .expect("Subscribe Done timed out");
        }
        // Fresh Subscribe deliberately need not create a snapshot. Establish a
        // real persisted baseline before asserting rejection leaves disk intact.
        if target.is_none() {
            assert!(matches!(
                self.exchange(json!({"type":"persist_session"})).await,
                ServerEvent::Done { .. }
            ));
        }
    }

    pub(super) async fn runtime(&mut self, command: &str, args: Vec<String>) -> ServerEvent {
        let request = Request::RuntimeCommand {
            id: 0,
            command: command.into(),
            args,
        };
        self.exchange(serde_json::to_value(request).unwrap()).await
    }

    pub(super) async fn inspect(&mut self) -> Value {
        // Startup catalog work may briefly own the otherwise idle Agent.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match self.runtime("session_metadata_inspect", vec![]).await {
                    ServerEvent::RuntimeCommandResult { data, .. } => {
                        assert_eq!(
                            data["descriptors"],
                            serde_json::to_value(crate::session_commands::metadata_descriptors())
                                .unwrap()
                        );
                        assert_eq!(
                            data["binding"]["caller_identity"],
                            data["binding"]["request_scope"]
                        );
                        assert_eq!(
                            data["binding"]["capabilities"],
                            json!(["session.metadata.write"])
                        );
                        return data["binding"].clone();
                    }
                    ServerEvent::Error { message, .. } if message.contains("busy") => {
                        tokio::task::yield_now().await;
                    }
                    other => panic!("inspect failed: {other:?}"),
                }
            }
        })
        .await
        .expect("metadata inspect never became idle")
    }

    async fn invoke(&mut self, request: &CommandInvocation) -> CommandOutcome {
        match self
            .runtime(
                "session_metadata_invoke",
                vec![serde_json::to_string(request).unwrap()],
            )
            .await
        {
            ServerEvent::RuntimeCommandResult { data, .. } => serde_json::from_value(data).unwrap(),
            other => panic!("expected typed outcome: {other:?}"),
        }
    }

    pub(super) async fn close(mut self) {
        self.writer.shutdown().await.unwrap();
        let task = self.task.take().unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("socket handler did not close")
            .unwrap()
            .unwrap();
    }
}

fn invocation(binding: &Value, command: &str, argument: Option<(&str, &str)>) -> CommandInvocation {
    CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId(format!("socket-{command}")),
        command_id: CommandId(command.into()),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: argument
            .into_iter()
            .map(|(key, value)| (key.into(), vec![ArgumentValue::String(value.into())]))
            .collect(),
        target: serde_json::from_value(binding["target"].clone()).unwrap(),
        expected_revision: Some(binding["revision"].as_str().unwrap().into()),
        caller_identity: binding["caller_identity"].as_str().unwrap().into(),
        capabilities: vec!["session.metadata.write".into()],
        request_scope: binding["request_scope"].as_str().unwrap().into(),
        idempotency: None,
    }
}

fn session_id(binding: &Value) -> &str {
    binding["target"]["session"].as_str().unwrap()
}

fn disk_revision(binding: &Value) -> String {
    crate::session_commands::metadata_revision(
        &crate::session::Session::load(session_id(binding)).unwrap(),
    )
}

fn assert_completed(outcome: CommandOutcome, request: &CommandInvocation) {
    match outcome {
        CommandOutcome::Completed { receipts, .. } => {
            assert_eq!(receipts.len(), 1);
            assert_eq!(receipts[0].target, request.target);
            assert_eq!(
                receipts[0].committed_effects,
                vec![request.command_id.0.clone()]
            );
            assert!(!receipts[0].durable);
            assert!(receipts[0].revision.is_some());
        }
        other => panic!("expected completed mutation: {other:?}"),
    }
}

#[tokio::test]
async fn metadata_socket_literal_values_persist_and_revisions_conflict() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = TestSessionEnv::new();
    let fixture = SystemPromptSocketFixture::new();
    let mut client = SocketClient::new(&fixture);
    client.subscribe(&home, None).await;
    let initial = client.inspect().await;
    for (command, argument, saved, label, title) in [
        (
            BOOKMARK_SET,
            Some(("label", "\"release\"\nnotes")),
            true,
            Some("\"release\"\nnotes"),
            Some("\"release\"\nnotes"),
        ),
        (
            TITLE_SET,
            Some(("title", "'literal title' $(not-a-shell)")),
            true,
            Some("\"release\"\nnotes"),
            Some("'literal title' $(not-a-shell)"),
        ),
        (
            BOOKMARK_CLEAR,
            None,
            false,
            None,
            Some("'literal title' $(not-a-shell)"),
        ),
        (TITLE_CLEAR, None, false, None, None),
    ] {
        let binding = client.inspect().await;
        let request = invocation(&binding, command, argument);
        assert_completed(client.invoke(&request).await, &request);
        let loaded = crate::session::Session::load(session_id(&binding)).unwrap();
        assert_eq!(
            (
                loaded.saved,
                loaded.save_label.as_deref(),
                loaded.custom_title.as_deref()
            ),
            (saved, label, title)
        );
        let fresh = client.inspect().await;
        assert_eq!(fresh["revision"], disk_revision(&binding));
        assert_ne!(fresh["revision"], binding["revision"]);
        let mut stale = invocation(&binding, TITLE_SET, Some(("title", "must not commit")));
        for revision in [stale.expected_revision.clone(), None] {
            stale.expected_revision = revision;
            match client.invoke(&stale).await {
                CommandOutcome::Conflict { error } => {
                    assert_eq!(error.code, ErrorCode::Conflict);
                    assert!(error.committed_effects.is_empty());
                }
                other => panic!("expected revision conflict: {other:?}"),
            }
            assert_eq!(client.inspect().await["revision"], fresh["revision"]);
            assert_eq!(disk_revision(&binding), fresh["revision"].as_str().unwrap());
        }
    }
    assert_eq!(session_id(&client.inspect().await), session_id(&initial));
    client.close().await;
}

#[tokio::test]
async fn metadata_socket_rejects_forged_bindings_and_unsupported_requests() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = TestSessionEnv::new();
    let fixture = SystemPromptSocketFixture::new();
    let mut owner = SocketClient::new(&fixture);
    owner.subscribe(&home, None).await;
    let binding = owner.inspect().await;
    let valid = invocation(&binding, TITLE_SET, Some(("title", "forbidden title")));
    for field in ["session", "authority", "caller", "scope"] {
        let mut forged = valid.clone();
        match field {
            "session" => {
                if let CommandTarget::Session { session, .. } = &mut forged.target {
                    *session = SessionId("session_foreign_543".into());
                }
            }
            "authority" => {
                if let CommandTarget::Session { authority, .. } = &mut forged.target {
                    *authority = AuthorityId("daemon:foreign-543".into());
                }
            }
            "caller" => forged.caller_identity = "conn-forged-543".into(),
            "scope" => forged.request_scope = "conn-forged-scope-543".into(),
            _ => unreachable!(),
        }
        forged.capabilities.push("*".into());
        match owner.invoke(&forged).await {
            CommandOutcome::Rejected { error } => {
                assert!(matches!(
                    error.code,
                    ErrorCode::InvalidTarget | ErrorCode::Unauthorized
                ));
                assert!(error.committed_effects.is_empty());
            }
            other => panic!("forged {field} accepted: {other:?}"),
        }
        assert_eq!(owner.inspect().await["revision"], binding["revision"]);
        assert_eq!(
            disk_revision(&binding),
            binding["revision"].as_str().unwrap()
        );
    }
    let mut unsupported = valid.clone();
    let CommandTarget::Session { authority, .. } = &valid.target else {
        unreachable!()
    };
    unsupported.idempotency = Some(IdempotencyClaim {
        key: "socket-key-543".into(),
        request_hash: "socket-hash-543".into(),
        authority: authority.clone(),
        retained_until_unix_ms: u64::MAX,
    });
    match owner.invoke(&unsupported).await {
        CommandOutcome::Unsupported { error } => {
            assert_eq!(error.code, ErrorCode::UnsupportedCapability);
            assert!(error.committed_effects.is_empty());
        }
        other => panic!("idempotency must be unsupported: {other:?}"),
    }
    let mut unknown = valid.clone();
    unknown.command_id = CommandId("jcode.session.metadata.future-543".into());
    match owner.invoke(&unknown).await {
        CommandOutcome::Rejected { error } => assert_eq!(error.code, ErrorCode::UnknownCommand),
        other => panic!("unknown typed command accepted: {other:?}"),
    }
    let mut observer = SocketClient::new(&fixture);
    observer.subscribe(&home, Some(session_id(&binding))).await;
    let other = observer.inspect().await;
    assert_eq!(other["target"], binding["target"]);
    assert_ne!(other["caller_identity"], binding["caller_identity"]);
    assert_ne!(other["request_scope"], binding["request_scope"]);
    assert!(matches!(
        observer.invoke(&valid).await,
        CommandOutcome::Rejected { .. }
    ));
    owner.close().await;
    let mut reconnect = SocketClient::new(&fixture);
    reconnect.subscribe(&home, Some(session_id(&binding))).await;
    let reconnected = reconnect.inspect().await;
    assert_eq!(reconnected["target"], binding["target"]);
    assert_ne!(reconnected["caller_identity"], binding["caller_identity"]);
    assert_ne!(reconnected["request_scope"], binding["request_scope"]);
    assert!(matches!(
        reconnect.invoke(&valid).await,
        CommandOutcome::Rejected { .. }
    ));
    assert_eq!(reconnect.inspect().await["revision"], binding["revision"]);
    assert_eq!(
        disk_revision(&binding),
        binding["revision"].as_str().unwrap()
    );
    observer.close().await;
    reconnect.close().await;
}

#[tokio::test]
async fn metadata_socket_requires_subscribe_and_busy_agent_never_queues() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let _test = TestSessionEnv::new();
    let fixture = SystemPromptSocketFixture::new();
    let mut owner = SocketClient::new(&fixture);
    owner.subscribe(&home, None).await;
    let binding = owner.inspect().await;
    let request = invocation(&binding, TITLE_SET, Some(("title", "never queued 812")));
    for (command, args) in [
        ("session_metadata_inspect", vec![]),
        (
            "session_metadata_invoke",
            vec![serde_json::to_string(&request).unwrap()],
        ),
    ] {
        // The first pre-Subscribe error may close this provisional connection.
        let mut provisional = SocketClient::new(&fixture);
        let event = provisional.runtime(command, args).await;
        assert!(
            matches!(event, ServerEvent::Error { .. }),
            "pre-Subscribe access: {event:?}"
        );
        drop(provisional);
    }
    let agent = fixture.sessions.read().await[session_id(&binding)].clone();
    let busy = tokio::time::timeout(Duration::from_secs(5), agent.lock())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_millis(500), async {
        for (command, args) in [
            ("session_metadata_inspect", vec![]),
            (
                "session_metadata_invoke",
                vec![serde_json::to_string(&request).unwrap()],
            ),
        ] {
            let event = owner.runtime(command, args).await;
            assert!(
                matches!(event, ServerEvent::Error { message, .. }
                if message.to_lowercase().contains("busy")),
                "must fail without waiting"
            );
        }
    })
    .await
    .expect("busy metadata command waited on the Agent lock");
    assert_eq!(
        disk_revision(&binding),
        binding["revision"].as_str().unwrap()
    );
    drop(busy);
    // An ordered inspect is a barrier after lock release, not a timing-based sleep.
    assert_eq!(owner.inspect().await["revision"], binding["revision"]);
    assert_eq!(
        disk_revision(&binding),
        binding["revision"].as_str().unwrap()
    );
    assert!(
        fixture.captured.lock().unwrap().is_empty(),
        "metadata must not start a model turn"
    );
    owner.close().await;
}
