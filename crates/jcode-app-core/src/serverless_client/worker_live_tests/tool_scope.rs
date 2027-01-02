use super::*;
use crate::config::ToolConfig;
use crate::tool::register_session_tool_policy;
use jcode_env::EnvVarGuard;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
struct Capture {
    names: tokio::sync::mpsc::UnboundedSender<Vec<String>>,
    try_write: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Provider for Capture {
    fn name(&self) -> &str {
        "scope-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    async fn complete(
        &self,
        _: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::ensure!(tools.iter().all(|t| t.description != "client schema"));
        self.names
            .send(tools.iter().map(|t| t.name.clone()).collect())?;
        let events = if self.try_write.swap(false, Ordering::SeqCst) {
            vec![
                StreamEvent::ToolUseStart {
                    id: "disallowed".into(),
                    name: "functions.file_write".into(),
                },
                StreamEvent::ToolInputDelta(
                    json!({"file_path":"blocked.txt", "content":"blocked"}).to_string(),
                ),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        } else {
            vec![
                StreamEvent::TextDelta("ok".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn client_selection_only_subtracts_on_each_resumed_turn() -> Result<()> {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _tmp = EnvVarGuard::set("TMPDIR", sandbox.root());
    let _socket = EnvVarGuard::set("JCODE_SOCKET", sandbox.root().join("tools.sock"));
    let _test = EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let session = "hosted-tool-scope";
    let (captured, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let try_write = Arc::new(AtomicBool::new(false));
    let (_gateway, relay, scoped) = live_worker(
        session,
        storage.path(),
        workspace.path(),
        Arc::new(Capture {
            names: captured,
            try_write: try_write.clone(),
        }),
    )
    .await?;
    let store = jcode_serverless::TenantStore::for_tenant(
        storage.path(),
        TenantId::remote("worker-test")?,
    )?;
    let mut history = vec![];
    let mut baseline = vec![];
    for (profile, enabled, disabled, expected) in [
        ("", vec![], vec![], None),
        ("none", vec![], vec![], Some(vec![])),
        (
            "minimal",
            vec![],
            vec![],
            Some(vec![
                "agentgrep",
                "apply_patch",
                "bash",
                "edit",
                "read",
                "write",
            ]),
        ),
        (
            "none",
            vec!["shell_exec", "read", "selfdev", "debug_socket", "custom"],
            vec![],
            Some(vec!["bash", "read"]),
        ),
        (
            "full",
            vec!["read", "bash"],
            vec!["Bash"],
            Some(vec!["read"]),
        ),
        ("full", vec![], vec!["file_write"], None),
        ("none", vec!["*"], vec![], None),
    ] {
        let selection = ToolConfig {
            profile: profile.into(),
            enabled: enabled.into_iter().map(str::to_owned).collect(),
            disabled: disabled.iter().copied().map(str::to_owned).collect(),
            ..Default::default()
        }
        .selection();
        // Only the submitting client has this selection. The real agent in
        // the same process uses the tenant-scoped ID and its own config.
        let _policy = register_session_tool_policy(
            session,
            selection.allowed_tools,
            selection.disabled_tools,
        );
        history.push(Message::user("show tools"));
        let untrusted = [
            ToolDefinition::new("custom", "client schema", json!({})),
            ToolDefinition::new("read", "client schema", json!({})),
        ];
        let mut stream = relay.complete(&history, &untrusted, "", None).await?;
        while let Some(event) = stream.next().await {
            event?;
        }
        history.push(Message::assistant_text("ok"));
        let names = calls.try_recv()?;
        if let Some(expected) = expected {
            assert_eq!(names, expected);
        } else if baseline.is_empty() {
            assert!(names.iter().any(|name| name == "write"));
            assert!(names.iter().any(|name| name == "swarm"));
            assert!(
                !names
                    .iter()
                    .any(|name| name == "custom" || name == "selfdev")
            );
            baseline = names;
        } else {
            let mut expected = baseline.clone();
            if !disabled.is_empty() {
                expected.retain(|name| name != "write");
            }
            assert_eq!(names, expected);
        }
        let saved = store.read_scoped(format!("sessions/{session}.json"))?;
        let transcript: serde_json::Value = serde_json::from_slice(&saved)?;
        assert!(transcript["context"].get("tool_scope").is_none());
    }
    let _policy =
        register_session_tool_policy(session, Some(Default::default()), Default::default());
    try_write.store(true, Ordering::SeqCst);
    history.push(Message::user("attempt write"));
    let mut stream = relay.complete(&history, &[], "", None).await?;
    let error = loop {
        if let Err(error) = stream.next().await.context("denied call succeeded")? {
            break error;
        }
    };
    assert!(error.to_string().contains("not allowed"), "{error:#}");
    assert!(calls.try_recv()?.is_empty());
    assert!(!workspace.path().join("blocked.txt").exists());
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}
