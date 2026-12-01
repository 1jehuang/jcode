//! Purpose: Verify /compact routing: local focus reaches the summary prompt, refusals show the concrete reason with the status block, unsupported or invalid forms say so truthfully, and remote instructions reach only servers that apply them.
//! Invariants: Uses an in-process fake provider only; never reaches a network endpoint.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/commands_compact_tests.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/provider/mod.rs
//! ├── crates/jcode-protocol/src/lib.rs
//! ├── crates/jcode-tui/src/tui/app/commands_compact.rs
//! ├── crates/jcode-tui/src/tui/backend.rs
//! ├── crates/jcode-tui/src/tui/app/tests/support_failover/part_01.rs
//! ├── external: anyhow [test]
//! ├── external: async_trait [test]
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tokio [test]
use super::*;
use crate::message::Message;
use crate::provider::{EventStream, Provider};
use crate::tui::app::tests::create_test_app;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct SummaryFake {
    prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl Provider for SummaryFake {
    async fn complete(
        &self,
        _: &[Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        anyhow::bail!("no network in tests")
    }
    fn name(&self) -> &str {
        "summary-fake"
    }
    fn supports_compaction(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    async fn complete_simple_with_usage(
        &self,
        prompt: &str,
        _: &str,
    ) -> anyhow::Result<(String, jcode_provider_core::SimpleCompletionUsage)> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        Ok(("summary".into(), Default::default()))
    }
}

fn app_with(messages: usize, fake: &SummaryFake) -> App {
    let mut app = create_test_app();
    app.provider = Arc::new(fake.clone());
    app.messages = (0..messages)
        .map(|i| Message::user(&format!("turn {i} {}", "x".repeat(200))))
        .collect();
    app.registry
        .compaction()
        .try_write()
        .unwrap()
        .set_budget(1_000);
    app
}

fn submit(app: &mut App, input: &str) -> (String, String) {
    app.input = input.to_string();
    app.submit_input();
    assert!(!app.pending_turn, "{input} must not start a turn");
    let last = app.display_messages().last().expect("a message");
    (last.role.clone(), last.content.clone())
}

#[test]
fn compact_with_instructions_sends_them_into_the_summary_prompt() {
    let fake = SummaryFake::default();
    let mut app = app_with(30, &fake);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();

    let (role, content) = submit(&mut app, "/compact keep the failing test output");
    assert_eq!(role, "system");
    assert!(
        content.starts_with("Context Status:\n• Messages: 30 (active)"),
        "{content}"
    );
    assert!(
        content.contains("📦 Compacting context (manual)"),
        "{content}"
    );
    assert!(
        content.ends_with("Use /help compact for details."),
        "{content}"
    );

    let prompt = rt.block_on(async {
        for _ in 0..500 {
            if let Some(prompt) = fake.prompts.lock().unwrap().first().cloned() {
                return prompt;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("summary request never sent");
    });
    assert!(
        prompt.contains("<user_focus>\nkeep the failing test output\n</user_focus>"),
        "{prompt}"
    );
}

#[test]
fn refused_compaction_shows_the_reason_and_recovery_hint() {
    let fake = SummaryFake::default();
    let mut app = app_with(4, &fake);
    let (role, content) = submit(&mut app, "/compact the auth bug");
    assert_eq!(role, "system");
    assert!(
        content.starts_with("Context Status:\n• Messages: 4 (active)"),
        "{content}"
    );
    assert!(
        content.contains("\n\n⚠ Cannot compact: Not enough messages to compact (need more than"),
        "{content}"
    );
    assert!(
        content.ends_with("Try /fix for emergency recovery."),
        "{content}"
    );
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[test]
fn unsupported_and_invalid_forms_say_what_happened() {
    let mut app = create_test_app();
    assert_eq!(
        submit(&mut app, "/compact"),
        (
            "system".into(),
            "Manual compaction is not available for this provider.".into()
        )
    );
    let (role, content) = submit(&mut app, "/compact threshold 80%");
    assert_eq!(role, "system");
    assert!(
        content.contains("threshold is not supported yet"),
        "{content}"
    );
    assert_eq!(
        submit(&mut app, "/compact mode fast"),
        (
            "error".into(),
            "Usage: /compact mode <reactive|proactive|semantic>".into()
        )
    );
    assert_eq!(compact_args("/compact-notifications"), None);
    assert_eq!(compact_args("/compact  focus"), Some("  focus"));
}

#[test]
fn remote_instructions_go_only_to_a_server_that_applies_them() {
    let mut app = create_test_app();
    app.is_remote = true;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        use tokio::io::AsyncBufReadExt;
        let mut remote = RemoteConnection::dummy();
        let mut peer = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        handle_remote_compact_command(&mut app, &mut remote, " keep auth")
            .await
            .unwrap();
        let last = app.display_messages().last().unwrap();
        assert_eq!(last.role, "error");
        assert!(
            last.content.contains("Nothing was compacted."),
            "{}",
            last.content
        );

        remote.note_server_capabilities(&[crate::protocol::COMPACT_FOCUS_CAPABILITY.into()]);
        handle_remote_compact_command(&mut app, &mut remote, " keep auth")
            .await
            .unwrap();
        // The first request on the wire is the focused one: the refusal sent nothing.
        let mut line = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(1), peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["type"], "compact", "{line}");
        assert_eq!(request["focus"], "keep auth", "{line}");
    });
}
