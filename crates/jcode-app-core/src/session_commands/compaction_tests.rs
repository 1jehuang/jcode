//! Purpose: Exercise compaction grammar, model-change recompute, capability outcomes, failed-summary preservation and tool-pair retention with in-process fake providers that record every summary request.
//! Invariants: Fake providers never reach the network; summary-running tests use the isolated JCODE_HOME and JCODE_TEST_SESSION helper.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/compaction_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction_outcome_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/tests.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/provider/mod.rs
//! ├── external: anyhow [test]
//! ├── external: async_trait [test]
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tokio [test]

use super::super::tests::isolated;
use super::*;
use crate::message::{ContentBlock, Role};
use crate::provider::EventStream;
use anyhow::Result;

const SCOPE: &str = "connection-1";

struct Fake {
    compacts: bool,
    summary_ok: bool,
    model: &'static str,
    /// Every summary request this provider saw: native input, then text prompt.
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl Provider for Fake {
    async fn complete(
        &self,
        _: &[Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("no network in tests")
    }
    fn name(&self) -> &str {
        "fake"
    }
    fn model(&self) -> String {
        self.model.into()
    }
    fn supports_compaction(&self) -> bool {
        self.compacts
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Fake {
            seen: self.seen.clone(),
            ..*self
        })
    }
    async fn native_compact(
        &self,
        messages: &[Message],
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<jcode_provider_core::NativeCompactionResult> {
        let last = serde_json::to_string(messages.last().expect("messages")).unwrap();
        self.seen.lock().unwrap().push(format!("native:{last}"));
        anyhow::bail!("no native compaction in tests")
    }
    async fn complete_simple_with_usage(
        &self,
        prompt: &str,
        system: &str,
    ) -> Result<(String, jcode_provider_core::SimpleCompletionUsage)> {
        let mut seen = self.seen.lock().unwrap();
        seen.push(format!("system:{system}"));
        seen.push(format!("prompt:{prompt}"));
        anyhow::ensure!(self.summary_ok, "summary provider failed");
        Ok(("summary".into(), Default::default()))
    }
}

fn provider(compacts: bool, summary_ok: bool) -> Arc<dyn Provider> {
    Arc::new(Fake {
        compacts,
        summary_ok,
        model: "model-a",
        seen: Default::default(),
    })
}

fn msg(role: Role, block: ContentBlock) -> Message {
    Message {
        role,
        content: vec![block].into(),
        timestamp: None,
        tool_duration_ms: None,
    }
}

/// 30 messages with a tool call at 19 and its result at 20, straddling the
/// default cut (30 - RECENT_TURNS_TO_KEEP = 20).
fn history() -> Vec<Message> {
    (0..30)
        .map(|i| match i {
            19 => msg(
                Role::Assistant,
                ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "ls"}),
                    thought_signature: None,
                },
            ),
            20 => msg(
                Role::User,
                ContentBlock::ToolResult {
                    tool_use_id: "call-1".into(),
                    content: "ok".into(),
                    is_error: None,
                },
            ),
            _ => msg(
                if i % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                },
                ContentBlock::Text {
                    text: format!("{i} {}", "x".repeat(200)),
                    cache_control: None,
                },
            ),
        })
        .collect()
}

fn invoke(args: &[(&str, ArgumentValue)], revision: Option<String>) -> CommandInvocation {
    CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId("compact-1".into()),
        command_id: CommandId(CONTEXT_COMPACT.into()),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: args
            .iter()
            .map(|(k, v)| ((*k).into(), vec![v.clone()]))
            .collect(),
        target: CommandTarget::Session {
            authority: AuthorityId("owner".into()),
            session: SessionId("s1".into()),
        },
        expected_revision: revision,
        caller_identity: "authenticated".into(),
        capabilities: vec!["*".into()],
        request_scope: SCOPE.into(),
        idempotency: None,
    }
}

fn with_trusted<T>(f: impl FnOnce(&MetadataAuthorityContext<'_>) -> T) -> T {
    let authority = AuthorityId("owner".into());
    let caps = vec![COMPACT_CAPABILITY.to_string()];
    f(&MetadataAuthorityContext {
        owning_authority: &authority,
        caller_identity: "authenticated",
        capabilities: &caps,
        request_scope: SCOPE,
    })
}

fn run(
    manager: &mut CompactionManager,
    provider: Arc<dyn Provider>,
    messages: &[Message],
    invocation: &CommandInvocation,
) -> CommandOutcome {
    let lock = tokio::sync::RwLock::new(std::mem::take(manager));
    let outcome = with_trusted(|trusted| {
        execute_compact("s1", &lock, provider, messages, invocation, trusted)
    });
    *manager = lock.into_inner();
    outcome
}

/// The slash route: text, parsed and bound like the TUI and daemon do.
fn run_text(
    manager: &mut CompactionManager,
    provider: Arc<dyn Provider>,
    messages: &[Message],
    text: &str,
) -> CommandOutcome {
    let intent = parse_compact_text(text).expect("valid /compact text");
    let invocation = with_trusted(|trusted| compact_invocation("s1", &intent, trusted));
    run(manager, provider, messages, &invocation)
}

fn key(outcome: &CommandOutcome) -> String {
    match outcome {
        CommandOutcome::Completed { display_key, .. } => display_key.clone(),
        CommandOutcome::Unsupported { error }
        | CommandOutcome::Rejected { error }
        | CommandOutcome::Conflict { error }
        | CommandOutcome::Failed { error } => error.message_key.clone(),
        other => format!("{other:?}"),
    }
}

async fn settle(manager: &mut CompactionManager, messages: &[Message]) {
    for _ in 0..500 {
        manager.check_and_apply_compaction_with(messages);
        if !manager.is_compacting() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("background summary did not finish");
}

fn in_runtime(f: impl std::future::Future<Output = ()>) {
    isolated(|| tokio::runtime::Runtime::new().unwrap().block_on(f));
}

#[test]
fn threshold_grammar_is_disjoint_from_mode_and_focus() {
    use RequestedThreshold::*;
    assert_eq!(parse_threshold("80%"), Some(Fraction(0.8)));
    assert_eq!(parse_threshold("120k"), Some(Tokens(120_000)));
    assert_eq!(parse_threshold("1M"), Some(Tokens(1_000_000)));
    assert_eq!(parse_threshold("5000"), Some(Tokens(5000)));
    for bad in ["", "0%", "101%", "-5", "0", "abc", "80 %x", "1.5k"] {
        assert_eq!(parse_threshold(bad), None, "{bad}");
    }
    assert_eq!(
        parse_compact_text(""),
        Ok(CompactIntent::Run { focus: None })
    );
    assert_eq!(
        parse_compact_text("mode status"),
        Ok(CompactIntent::ModeStatus)
    );
    assert_eq!(
        parse_compact_text("mode semantic"),
        Ok(CompactIntent::SetMode(CompactionMode::Semantic))
    );
    assert_eq!(
        parse_compact_text("threshold 75%"),
        Ok(CompactIntent::SetThreshold(Fraction(0.75)))
    );
    // Anything not led by `mode` or `threshold` is focus text, as written.
    for focus in ["focus mode threshold 80%", "the auth bug", "80%"] {
        assert_eq!(
            parse_compact_text(focus),
            Ok(CompactIntent::Run {
                focus: Some(focus.into())
            })
        );
    }
    assert!(parse_compact_text("mode 80%").is_err());
    assert!(parse_compact_text("threshold semantic").is_err());
    // Typed form: two of the three arguments at once is rejected.
    let mut manager = CompactionManager::new();
    let both = invoke(
        &[
            ("mode", ArgumentValue::Enum("semantic".into())),
            ("focus", ArgumentValue::String("x".into())),
        ],
        None,
    );
    let outcome = run(&mut manager, provider(true, true), &[], &both);
    assert_eq!(key(&outcome), "command.session.compact.invalid_arguments");
}

#[test]
fn thresholds_recompute_when_model_changes() {
    let pct = ThresholdBudget::new(RequestedThreshold::Fraction(0.8), 200_000);
    assert_eq!(pct.effective_tokens, 160_000);
    let bigger = pct.for_model(1_000_000);
    assert_eq!(bigger.requested, pct.requested);
    assert_eq!(bigger.effective_tokens, 800_000);

    let tokens = ThresholdBudget::new(RequestedThreshold::Tokens(150_000), 100_000);
    assert!(tokens.clamped);
    assert_eq!(tokens.effective_tokens, 95_000);
    let wider = tokens.for_model(200_000);
    assert!(!wider.clamped);
    assert_eq!(wider.effective_tokens, 150_000);

    // A model switch changes the revision, so a stale invocation conflicts.
    let manager = CompactionManager::new();
    let old = compaction_revision("s1", &manager, "model-a");
    assert_ne!(old, compaction_revision("s1", &manager, "model-b"));
    let mut manager = manager;
    let stale = Arc::new(Fake {
        compacts: true,
        summary_ok: true,
        model: "model-b",
        seen: Default::default(),
    });
    let outcome = run(&mut manager, stale, &[], &invoke(&[], Some(old)));
    assert!(
        matches!(outcome, CommandOutcome::Conflict { .. }),
        "{outcome:?}"
    );
}

#[test]
fn provider_without_compaction_returns_capability_outcome() {
    let messages = history();
    let mut manager = CompactionManager::new().with_budget(1_000);
    let outcome = run(
        &mut manager,
        provider(false, true),
        &messages,
        &invoke(&[], None),
    );
    assert!(matches!(outcome, CommandOutcome::Unsupported { .. }));
    assert_eq!(
        key(&outcome),
        "command.session.compact.provider_unsupported"
    );
    assert!(!manager.is_compacting());
    let outcome = run_text(
        &mut manager,
        provider(true, true),
        &messages,
        "threshold 80%",
    );
    assert!(matches!(outcome, CommandOutcome::Unsupported { .. }));
    assert_eq!(key(&outcome), "command.session.compact.threshold_unwired");
    assert_eq!(
        compact_notice(&key(&outcome)),
        "A per-session compaction threshold is not supported yet; nothing was changed."
    );
    assert!(!manager.is_compacting());
}

#[test]
fn failed_summary_keeps_last_usable_request_state() {
    in_runtime(async {
        let messages = history();
        let mut manager = CompactionManager::new().with_budget(1_000);
        let before = manager.messages_for_api_with(&messages);
        let outcome = run(
            &mut manager,
            provider(true, false),
            &messages,
            &invoke(&[], None),
        );
        assert_eq!(key(&outcome), "command.session.compact.started");
        settle(&mut manager, &messages).await;
        assert_eq!(manager.compacted_count(), 0);
        let after = manager.messages_for_api_with(&messages);
        assert_eq!(
            serde_json::to_value(&before).unwrap(),
            serde_json::to_value(&after).unwrap()
        );
    });
}

#[test]
fn retention_keeps_tool_pairs_and_summary_first() {
    in_runtime(async {
        let messages = history();
        let mut manager = CompactionManager::new().with_budget(1_000);
        let outcome = run(
            &mut manager,
            provider(true, true),
            &messages,
            &invoke(&[], None),
        );
        assert_eq!(key(&outcome), "command.session.compact.started");
        settle(&mut manager, &messages).await;
        // The cut moved back from 20 to 19 so the call stays with its result.
        assert_eq!(manager.compacted_count(), 19);
        let api = manager.messages_for_api_with(&messages);
        let text = serde_json::to_string(&api[0]).unwrap();
        assert!(
            text.contains("summary"),
            "summary must lead the request: {text}"
        );
        let mut calls = std::collections::HashSet::new();
        for block in api.iter().flat_map(|m| m.content.iter()) {
            match block {
                ContentBlock::ToolUse { id, .. } => {
                    calls.insert(id.clone());
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    assert!(calls.contains(tool_use_id), "orphan result {tool_use_id}")
                }
                _ => {}
            }
        }
        assert!(calls.contains("call-1"));
    });
}

#[path = "compaction_outcome_tests.rs"]
mod outcomes;
