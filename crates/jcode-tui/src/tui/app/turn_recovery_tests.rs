use super::*;
use crate::network_retry::{INFERENCE_NO_REPLAY, NetworkRecoveryOutcome, NetworkWaitNotice};
use crate::provider::{NativeToolResult, NativeToolResultSender};
use crate::tool::{Tool, ToolOutput};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Raw,
    Owner,
    Relay,
    Sdk,
}

#[derive(Clone)]
struct Script {
    mode: Mode,
    provider_name: &'static str,
    events: Vec<StreamEvent>,
    sender: Option<NativeToolResultSender>,
    cancel_at_wait: Option<futures::channel::mpsc::UnboundedSender<std::io::Result<Event>>>,
    requests: Arc<AtomicUsize>,
}

impl Script {
    fn new(mode: Mode, events: Vec<StreamEvent>) -> Self {
        Self {
            mode,
            provider_name: "inline-test",
            events,
            sender: None,
            cancel_at_wait: None,
            requests: Arc::default(),
        }
    }
}

#[async_trait::async_trait]
impl Provider for Script {
    async fn complete(
        &self,
        _: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        if matches!(self.mode, Mode::Relay | Mode::Owner) {
            assert!(tools.is_empty(), "the remote agent owns its tool loop");
        }
        let events = if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
            self.events.clone()
        } else {
            vec![StreamEvent::TextDelta("final".into()), end()]
        };
        let keys = self.cancel_at_wait.clone();
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(
            move |event| {
                // Queue Escape while returning the triggering frame. wait_inline
                // polls keys first, before any connectivity probe or tool work.
                if let Some(keys) = &keys
                    && matches!(
                        event,
                        StreamEvent::NativeToolCall { .. } | StreamEvent::Error { .. }
                    )
                {
                    keys.unbounded_send(Ok(Event::Key(crossterm::event::KeyEvent::new(
                        KeyCode::Esc,
                        KeyModifiers::NONE,
                    ))))
                    .unwrap();
                }
                Ok(event)
            },
        ))))
    }
    fn name(&self) -> &str {
        self.provider_name
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn owns_agent_loop(&self) -> bool {
        self.mode == Mode::Owner
    }
    fn supports_compaction(&self) -> bool {
        self.mode == Mode::Raw
    }
    fn relays_remote_agent_activity(&self) -> bool {
        self.mode == Mode::Relay
    }
    fn handles_tools_internally(&self) -> bool {
        self.mode == Mode::Sdk
    }
    fn native_result_sender(&self) -> Option<NativeToolResultSender> {
        self.sender.clone()
    }
}

#[derive(Default)]
struct Counter(AtomicUsize);

#[async_trait::async_trait]
impl Tool for Counter {
    fn name(&self) -> &str {
        "inline_probe"
    }
    fn description(&self) -> &str {
        "Count local tool calls"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(&self, _: serde_json::Value, _: ToolContext) -> Result<ToolOutput> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::new("ran"))
    }
}

async fn fixture(script: &Script) -> (App, Arc<Counter>) {
    let registry = Registry::empty();
    let counter = Arc::new(Counter::default());
    for name in ["inline_probe", "selfdev", "write"] {
        registry.register(name.into(), counter.clone()).await;
    }
    let mut app = App::new_for_test_harness(Arc::new(script.clone()), registry);
    app.memory_enabled = false;
    app.is_processing = true;
    app.ambient_system_prompt = Some("test".to_string());
    app.session
        .add_message(Role::User, Message::user("test").content);
    (app, counter)
}

async fn run(script: &Script, effects: usize, requests: usize) -> (App, Result<()>) {
    let (mut app, counter) = fixture(script).await;
    let mut events = futures::stream::pending();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.run_inline_turn(wait::InlineView::default(), &mut events, None),
    )
    .await
    .expect("inline turn hung");
    assert_eq!(counter.0.load(Ordering::SeqCst), effects, "{result:?}");
    assert_eq!(
        script.requests.load(Ordering::SeqCst),
        requests,
        "{result:?}"
    );
    (app, result)
}

fn end() -> StreamEvent {
    StreamEvent::MessageEnd {
        stop_reason: Some("end_turn".into()),
    }
}
fn start(name: &str) -> StreamEvent {
    StreamEvent::ToolUseStart {
        id: "one".into(),
        name: name.into(),
    }
}
fn native() -> StreamEvent {
    StreamEvent::NativeToolCall {
        request_id: "request".into(),
        tool_name: "inline_probe".into(),
        input: serde_json::json!({}),
    }
}
fn fault() -> StreamEvent {
    StreamEvent::Error {
        message: "connection reset by peer".into(),
        retry_after_secs: None,
    }
}
fn rollback() -> StreamEvent {
    StreamEvent::RetryRollback { attempt: 2, max: 3 }
}

#[path = "turn_usage_tests.rs"]
mod usage;

#[tokio::test]
async fn request_progress_resets_on_inline_redirect() -> Result<()> {
    use crate::tui::TuiState;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let (mut app, _) = fixture(&Script::new(Mode::Raw, vec![end()])).await;
    let progress = app.request_progress.insert(Default::default());
    progress.update_todos(&[]);
    progress.observe(
        &ToolCall {
            id: "step".into(),
            name: "read".into(),
            input: serde_json::json!({"progress_pct":90}),
            intent: None,
            thought_signature: None,
        },
        false,
    );
    assert_eq!(app.request_progress_pct(), Some(90));
    app.interleave_message = Some("Change scope".into());
    app.run_inline_turn(
        wait::InlineView::default(),
        &mut futures::stream::pending(),
        None,
    )
    .await?;
    assert!(app.interleave_message.is_none());
    assert_eq!(app.request_progress_pct(), Some(0));
    assert!(!app.request_progress.as_ref().unwrap().tracking_todos);
    Ok(())
}

#[tokio::test]
async fn inline_provider_block_follows_partial_output_without_inventing_an_answer() -> Result<()> {
    use jcode_core::provider_block::ProviderBlock;

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for text in ["", "First part"] {
        let script = Script::new(
            Mode::Raw,
            vec![
                StreamEvent::TextDelta(text.into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("content_filter".into()),
                },
            ],
        );
        let (app, result) = run(&script, 0, 1).await;
        result?;
        let (last, before) = app.display_messages.split_last().unwrap();
        assert_eq!(last.role, "system");
        assert_eq!(
            last.title.as_deref(),
            Some(ProviderBlock::SafetyFilter.detail())
        );
        assert!(last.content.contains("content_filter"));
        assert_eq!(
            before
                .iter()
                .any(|m| m.role == "assistant" && m.content == text),
            !text.is_empty()
        );
        // The session also has a context reminder and a user prompt. The
        // notice is display-only and must not become an assistant response.
        let session = Session::load(&app.session.id)?;
        assert_eq!(session.has_omitted_response_since(0), text.is_empty());
        assert_eq!(
            session
                .messages
                .iter()
                .filter(|m| m.role == Role::Assistant)
                .count(),
            usize::from(!text.is_empty())
        );
    }
    Ok(())
}

#[tokio::test]
async fn inline_claude_keeps_signed_thinking_in_stream_order_after_rollback() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let events = vec![
        StreamEvent::ThinkingStart,
        StreamEvent::ThinkingDelta("discarded".into()),
        StreamEvent::ThinkingSignatureDelta("old".into()),
        StreamEvent::ThinkingEnd,
        StreamEvent::TextDelta("draft".into()),
        rollback(),
        StreamEvent::ThinkingStart,
        StreamEvent::ThinkingDelta("first".into()),
        StreamEvent::ThinkingSignatureDelta("a".into()),
        StreamEvent::ThinkingEnd,
        StreamEvent::TextDelta("café".into()),
        StreamEvent::ThinkingStart,
        StreamEvent::ThinkingDelta("second".into()),
        StreamEvent::ThinkingSignatureDelta("b".into()),
        StreamEvent::ThinkingEnd,
        StreamEvent::TextDelta("answer".into()),
        end(),
    ];
    let mut script = Script::new(Mode::Raw, events);
    script.provider_name = "claude";
    let (app, result) = run(&script, 0, 1).await;
    result?;

    let session = Session::load(&app.session.id)?;
    let mut assistants = session
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant);
    let assistant = assistants.next().expect("missing assistant response");
    assert!(
        assistants.next().is_none(),
        "rolled-back response persisted"
    );
    assert_eq!(
        assistant.content.as_slice(),
        &[
            ContentBlock::AnthropicThinking {
                thinking: "first".into(),
                signature: "a".into(),
            },
            ContentBlock::Text {
                text: "café".into(),
                cache_control: None,
            },
            ContentBlock::AnthropicThinking {
                thinking: "second".into(),
                signature: "b".into(),
            },
            ContentBlock::Text {
                text: "answer".into(),
                cache_control: None,
            },
        ]
    );
    Ok(())
}

#[tokio::test]
async fn receipt_history_inline_mirror_keeps_only_last_response_pricing() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for (receipts, nanos, unpriced, partial) in [
        (vec![], None, false, false),
        (vec![Some(0)], Some(0), false, false),
        (vec![Some(123)], Some(123), false, false),
        (vec![None], None, true, false),
        (vec![None, Some(123)], None, false, true),
    ] {
        let events = receipts
            .into_iter()
            .map(StreamEvent::MeteredCost)
            .chain([
                StreamEvent::InputIncludesCache(false),
                StreamEvent::TokenUsage {
                    input_tokens: Some(200),
                    output_tokens: Some(20),
                    cache_read_input_tokens: Some(30),
                    cache_creation_input_tokens: Some(10),
                },
                StreamEvent::TextDelta("answer".into()),
                end(),
            ])
            .collect();
        let (mut app, result) = run(&Script::new(Mode::Relay, events), 0, 1).await;
        result?;
        let session = Session::load(&app.session.id)?;
        let usage = session
            .messages
            .last()
            .and_then(|m| m.token_usage.as_ref())
            .unwrap();
        assert!(usage.response_only);
        assert_eq!(usage.request_elapsed_ms, None);
        assert_eq!(app.compute_streaming_tps(), None);
        assert_eq!(usage.partial, partial);
        assert_eq!(usage.unpriced, unpriced);
        assert_eq!(usage.metered_cost_nanos, nanos);
        assert_eq!(usage.prompt_tokens, Some(240));
        assert_eq!(
            crate::session_telemetry::load_context(&session)
                .unwrap()
                .context_tokens,
            240
        );
        assert!(session.token_usage_totals().partial);
        assert_eq!(session.token_usage_totals().metered_cost_nanos, None);
        assert_eq!(app.cost.total_cost, 0.0);
        assert!(app.cost.tokens_partial() && !app.cost.price_available());
        app.session = session;
        app.restore_local_usage();
        assert_eq!(app.observed_session_tokens(), (240, 20));
        assert!(app.cost.tokens_partial() && !app.cost.price_available());
    }
    Ok(())
}

#[tokio::test]
async fn omitted_response_history_inline_preserves_gap_without_a_fake_message() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for mode in [Mode::Raw, Mode::Relay] {
        let script = Script::new(mode, vec![end()]);
        let (mut app, _) = fixture(&script).await;
        let ids = |session: &Session| {
            session
                .messages
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>()
        };
        let before = ids(&app.session);
        crate::session_telemetry::save_context(&app.session, 777, None, script.name(), None, None);
        let mut events = futures::stream::pending();
        app.run_inline_turn(wait::InlineView::default(), &mut events, None)
            .await?;
        assert!(crate::session_telemetry::load_context(&app.session).is_none());
        let restored = Session::load(&app.session.id)?;
        assert_eq!(script.requests.load(Ordering::SeqCst), 1);
        assert_eq!(ids(&restored), before, "{:?}", restored.messages);
        assert!(restored.has_omitted_response_after(before.last().unwrap()));
        assert!(restored.token_usage_totals().partial);
        assert!(!app.cost.price_available());
        assert_eq!(app.cost.remote_call.response_only, mode == Mode::Relay);
    }
    Ok(())
}

#[tokio::test]
async fn receipt_history_inline_round_uses_only_its_own_counters_and_price() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let tokens = |input_tokens, output_tokens| StreamEvent::TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
    };
    for (events, expected, partial, missing) in [
        (
            vec![StreamEvent::MeteredCost(Some(0)), tokens(Some(0), Some(0))],
            Some(0),
            false,
            false,
        ),
        (
            vec![
                tokens(Some(20), None),
                tokens(None, Some(15)),
                StreamEvent::MeteredCost(Some(125_000_000)),
            ],
            Some(125_000_000),
            false,
            false,
        ),
        (
            vec![
                tokens(Some(50), Some(80)),
                StreamEvent::MeteredCost(Some(7)),
                rollback(),
                tokens(Some(20), Some(15)),
                StreamEvent::MeteredCost(Some(6)),
            ],
            Some(6),
            false,
            false,
        ),
        (
            vec![tokens(Some(20), Some(15)), StreamEvent::MeteredCost(None)],
            None,
            false,
            false,
        ),
        (
            vec![tokens(Some(20), None), StreamEvent::MeteredCost(Some(4))],
            None,
            true,
            false,
        ),
        (
            vec![
                tokens(Some(20), Some(15)),
                StreamEvent::MeteredCost(Some(4)),
                StreamEvent::MeteredCost(Some(3)),
            ],
            None,
            true,
            false,
        ),
        (vec![StreamEvent::MeteredCost(None)], None, true, true),
    ] {
        let mut events = events;
        events.extend([StreamEvent::TextDelta("answer".into()), end()]);
        let (mut app, result) = run(&Script::new(Mode::Raw, events), 0, 1).await;
        result.unwrap();
        let session = Session::load(&app.session.id).unwrap();
        let totals = session.token_usage_totals();
        assert_eq!(totals.metered_cost_nanos, expected);
        assert_eq!(totals.partial, partial);
        assert_eq!(totals.messages_with_token_usage, usize::from(!missing));
        if !missing && expected != Some(0) {
            assert_eq!(totals.input_tokens, 20);
        }
        app.session = session;
        app.restore_local_usage();
        assert_eq!(app.cost.priced, expected.is_some());
        assert_eq!(app.cost.tokens_partial(), partial);
        assert_eq!(app.cost.total_cost, expected.unwrap_or(0) as f64 / 1e9);
        assert_eq!(app.cost.incomplete, expected.is_none());
        assert_eq!(
            app.observed_session_tokens(),
            (totals.input_tokens, totals.output_tokens)
        );
    }
}

#[test]
fn connect_stream_errors_and_eof_have_one_recovery_policy() {
    let mut inference = recovery::Attempt::new(&Script::new(Mode::Raw, vec![]), 0);
    let mut ids = HashSet::new();
    for item in [
        Err(anyhow::anyhow!("connection reset by peer")),
        Ok(fault()),
    ] {
        let failure = inference.accept(Some(item), &mut ids).unwrap_err();
        let plan = inference.recovery(failure).unwrap();
        assert!(!plan.offline_only);
        let error = plan
            .retry(NetworkRecoveryOutcome::OnlineRetryBudgetExhausted { max: 3 })
            .unwrap_err();
        assert!(error.to_string().contains("connection reset by peer"));
    }
    let limited = StreamEvent::Error {
        message: "connection reset".into(),
        retry_after_secs: Some(7),
    };
    let error = inference.accept(Some(Ok(limited)), &mut ids).unwrap_err();
    assert!(inference.recovery(error).is_err());
    inference
        .accept(Some(Ok(start("inline_probe"))), &mut ids)
        .unwrap();
    let failure = inference.accept(None, &mut ids).unwrap_err();
    let plan = inference.recovery(failure).unwrap();
    assert!(plan.offline_only);
    assert_eq!(
        plan.retry(NetworkRecoveryOutcome::RestoredAfterOffline)
            .unwrap(),
        Some((1, 1))
    );
    inference.accept(Some(Ok(end())), &mut ids).unwrap();
    assert!(inference.accept(None, &mut ids).unwrap().is_none());
    assert!(
        inference
            .recovery(anyhow::anyhow!("connection reset"))
            .is_err()
    );
}

#[tokio::test]
async fn cancelling_online_backoff_or_offline_wait_drops_pending_work() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for notice in [
        NetworkWaitNotice::Offline {
            listener_summary: "offline".into(),
        },
        NetworkWaitNotice::OnlineRetry {
            attempt: 1,
            max: 3,
            delay_secs: 1,
        },
    ] {
        let mut app =
            App::new_for_test_harness(Arc::new(Script::new(Mode::Raw, vec![])), Registry::empty());
        app.is_processing = true;
        let (tx, notices) = tokio::sync::mpsc::unbounded_channel();
        tx.send(notice).unwrap();
        let (keys, mut events) = futures::channel::mpsc::unbounded();
        let mut saw_notice = false;
        let (work, pending) = tokio::sync::oneshot::channel::<()>();
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            app.wait_inline(
                &mut events,
                None,
                |app| {
                    saw_notice |= matches!(
                        app.status,
                        ProcessingStatus::WaitingForNetwork { .. }
                            | ProcessingStatus::Connecting(_)
                    );
                    keys.unbounded_send(Ok(Event::Key(crossterm::event::KeyEvent::new(
                        KeyCode::Esc,
                        KeyModifiers::NONE,
                    ))))?;
                    Ok(())
                },
                Some(notices),
                pending,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(saw_notice && outcome.is_none() && work.is_closed());
        assert!(!app.cancel_requested);
        assert_eq!(app.display_messages.last().unwrap().content, "Interrupted");
    }
}

#[tokio::test]
async fn provider_owned_and_relay_turns_never_resubmit_or_execute_tools() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for mode in [Mode::Owner, Mode::Relay, Mode::Sdk] {
        for events in [vec![], vec![fault()]] {
            let (_, result) = run(&Script::new(mode, events), 0, 1).await;
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains(INFERENCE_NO_REPLAY)
            );
        }
        let events = vec![start("inline_probe"), StreamEvent::ToolUseEnd, end()];
        let (app, result) = run(&Script::new(mode, events), 0, 1).await;
        result.unwrap();
        assert!(
            !app.session
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
        );
    }
}

#[tokio::test]
async fn session_metadata_does_not_hide_late_sdk_receipts() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let script = Script::new(
        Mode::Sdk,
        vec![
            start("selfdev"),
            StreamEvent::ToolUseEnd,
            end(),
            StreamEvent::SessionId("session".into()),
            StreamEvent::ToolResult {
                tool_use_id: "one".into(),
                content: "late error".into(),
                is_error: true,
            },
        ],
    );
    let (app, result) = run(&script, 0, 1).await;
    result.unwrap();
    assert!(app.session.messages.iter().flat_map(|m| &m.content).any(|block| {
        matches!(block, ContentBlock::ToolResult { content, is_error: Some(true), .. } if content == "late error")
    }));
}

#[tokio::test]
async fn sdk_error_receipt_survives_rollback_and_is_never_run_locally() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for mode in [Mode::Raw, Mode::Relay, Mode::Sdk] {
        for last in [end(), fault(), rollback()] {
            let rolled_back = matches!(last, StreamEvent::RetryRollback { .. });
            let success = matches!(last, StreamEvent::MessageEnd { .. })
                || (mode == Mode::Relay && rolled_back);
            let mut events = vec![
                start("selfdev"),
                StreamEvent::ToolUseEnd,
                StreamEvent::ToolResult {
                    tool_use_id: "one".into(),
                    content: "already attempted".into(),
                    is_error: true,
                },
                StreamEvent::TextDelta("draft".into()),
                last,
            ];
            if rolled_back {
                events.extend([StreamEvent::TextDelta("recovered".into()), end()]);
            }
            let (app, result) = run(&Script::new(mode, events), 0, 1).await;
            assert_eq!(result.is_ok(), success, "{result:?}");
            let blocks: Vec<_> = app
                .session
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .collect();
            assert_eq!(blocks.iter().filter(|block| matches!(block, ContentBlock::ToolResult { tool_use_id, content, is_error: Some(true) } if tool_use_id == "one" && content == "already attempted")).count(), 1);
            if rolled_back {
                assert!(
                    !blocks
                        .iter()
                        .any(|b| matches!(b, ContentBlock::Text { text, .. } if text == "draft"))
                );
            }
        }
    }
}

#[tokio::test]
async fn duplicate_incomplete_and_malformed_batches_are_rejected_before_effects() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for tail in [
        vec![start("inline_probe"), StreamEvent::ToolUseEnd, end()],
        vec![end(), StreamEvent::ToolUseEnd],
        vec![StreamEvent::MessageEnd {
            stop_reason: Some("cancelled".into()),
        }],
        vec![
            StreamEvent::ToolResult {
                tool_use_id: "unmatched".into(),
                content: "ran".into(),
                is_error: false,
            },
            end(),
        ],
        vec![
            StreamEvent::ToolUseStart {
                id: "two".into(),
                name: "inline_probe".into(),
            },
            end(),
        ],
        vec![
            StreamEvent::ToolUseStart {
                id: "two".into(),
                name: "inline_probe".into(),
            },
            StreamEvent::ToolInputDelta("{".into()),
            StreamEvent::ToolUseEnd,
            end(),
        ],
        vec![StreamEvent::MessageEnd {
            stop_reason: Some("max_tokens".into()),
        }],
    ] {
        let mut events = vec![start("inline_probe"), StreamEvent::ToolUseEnd];
        events.extend(tail);
        let (_, result) = run(&Script::new(Mode::Raw, events), 0, 1).await;
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn retried_draft_is_removed_before_valid_call_executes_once() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let script = Script::new(
        Mode::Raw,
        vec![
            StreamEvent::TextDelta("draft".into()),
            start("inline_probe"),
            StreamEvent::ToolUseEnd,
            rollback(),
            start("inline_probe"),
            StreamEvent::ToolUseEnd,
            end(),
        ],
    );
    let (app, result) = run(&script, 1, 2).await;
    result.unwrap();
    assert!(
        !app.display_messages
            .iter()
            .any(|row| row.content == "draft")
    );
    assert_eq!(
        app.display_messages
            .iter()
            .filter(|row| row.tool_data.is_some())
            .count(),
        1
    );
}

#[tokio::test]
async fn relay_rollback_keeps_receipt_but_not_a_sibling_draft_or_failed_session_id() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let script = Script::new(
        Mode::Relay,
        vec![
            start("inline_probe"),
            StreamEvent::ToolUseEnd,
            StreamEvent::ToolUseStart {
                id: "draft".into(),
                name: "inline_probe".into(),
            },
            StreamEvent::ToolUseEnd,
            StreamEvent::ToolResult {
                tool_use_id: "one".into(),
                content: "done".into(),
                is_error: false,
            },
            StreamEvent::SessionId("discard".into()),
            rollback(),
            StreamEvent::TextDelta("final".into()),
            end(),
        ],
    );
    let (app, result) = run(&script, 0, 1).await;
    result.unwrap();
    let ids: Vec<_> = app
        .display_messages
        .iter()
        .filter_map(|row| row.tool_data.as_ref().map(|tc| tc.id.as_str()))
        .collect();
    assert_eq!(ids, ["one"]);
    assert_ne!(app.provider_session_id.as_deref(), Some("discard"));
}

#[tokio::test]
async fn committed_provider_work_fences_errors_and_premature_eof() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let action = StreamEvent::ProviderNative {
        provider: "unknown".into(),
        item: serde_json::json!({"type":"not_a_search"}),
    };
    for events in [
        vec![action.clone()],
        vec![action.clone(), rollback()],
        vec![action, fault()],
        vec![end(), fault()],
    ] {
        let (_, result) = run(&Script::new(Mode::Raw, events), 0, 1).await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains(INFERENCE_NO_REPLAY)
        );
    }
}

#[tokio::test]
async fn lost_inline_worker_receipt_stops_siblings_and_survives_reload() {
    use crate::tool::remote_exec;
    use tokio::io::{AsyncBufReadExt, BufReader, duplex, split};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for callback in [false, true] {
        let input = serde_json::json!({"file_path":"fixture","content":"one"});
        let events = if callback {
            vec![
                StreamEvent::NativeToolCall {
                    request_id: "one".into(),
                    tool_name: "write".into(),
                    input,
                },
                native(),
                end(),
            ]
        } else {
            vec![
                start("write"),
                StreamEvent::ToolInputDelta(input.to_string()),
                StreamEvent::ToolUseEnd,
                StreamEvent::ToolUseStart {
                    id: "sibling".into(),
                    name: "inline_probe".into(),
                },
                StreamEvent::ToolUseEnd,
                end(),
            ]
        };
        let (tx, mut replies) = tokio::sync::mpsc::channel(2);
        let mut script = Script::new(if callback { Mode::Sdk } else { Mode::Raw }, events);
        script.sender = Some(tx);
        let (mut app, counter) = fixture(&script).await;
        let session = app.session.id.clone();
        let (local, peer) = duplex(8192);
        let (reader, writer) = split(local);
        remote_exec::attach_session_worker_stream(&session, reader, writer, None).await;
        let lose_reply = async move {
            let mut line = String::new();
            BufReader::new(peer).read_line(&mut line).await.unwrap();
            let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(frame["type"], "call");
            assert_eq!(frame["tool_call_id"], "one");
            assert_eq!(frame["name"], "write");
        };
        let mut events = futures::stream::pending();
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(
                app.run_inline_turn(wait::InlineView::default(), &mut events, None),
                lose_reply
            )
        })
        .await
        .unwrap();
        remote_exec::unregister_session_worker(&session).await;
        let error = result.unwrap_err();
        assert!(error.is::<remote_exec::UnknownToolOutcome>(), "{error:#}");
        assert_eq!(script.requests.load(Ordering::SeqCst), 1);
        assert_eq!(counter.0.load(Ordering::SeqCst), 0);
        assert!(replies.try_recv().is_err());
        let saved = crate::session::Session::load(&session).unwrap();
        let results: Vec<_> = saved
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error: Some(true),
                } => Some((tool_use_id.as_str(), content)),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), if callback { 1 } else { 2 });
        assert!(
            results
                .iter()
                .any(|&(id, text)| id == "one" && text.contains("outcome unknown"))
        );
        if !callback {
            assert!(
                results
                    .iter()
                    .any(|&(id, text)| id == "sibling" && text.contains("missing"))
            );
        }
    }
}

#[tokio::test]
async fn native_bridge_must_be_live_and_can_never_replay_or_repeat() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let (closed, rx) = tokio::sync::mpsc::channel(1);
    drop(rx);
    let (full, _rx) = tokio::sync::mpsc::channel(1);
    full.try_send(NativeToolResult::success("prior".into(), "filled".into()))
        .unwrap();
    for sender in [None, Some(closed), Some(full)] {
        let mut script = Script::new(Mode::Raw, vec![native(), end()]);
        script.sender = sender;
        let (_, result) = run(&script, 0, 1).await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains(INFERENCE_NO_REPLAY)
        );
    }
    for tail in [
        vec![native(), end()],
        vec![fault()],
        vec![rollback(), end()],
        vec![],
    ] {
        let (sender, mut rx) = tokio::sync::mpsc::channel(2);
        let mut script = Script::new(Mode::Raw, vec![native()]);
        script.events.extend(tail);
        script.sender = Some(sender);
        let (_, result) = run(&script, 1, 1).await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains(INFERENCE_NO_REPLAY)
        );
        assert_eq!(rx.try_recv().unwrap().result.output.as_deref(), Some("ran"));
        assert!(rx.try_recv().is_err());
    }
}
