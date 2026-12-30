use super::*;
use crate::protocol::UsagePricingStatus;
use jcode_message_types::CacheWriteTtls;
use serde_json::{Value, json};
use std::sync::Mutex;

type InputLog = Arc<Mutex<Vec<Value>>>;

#[derive(Clone)]
struct ChannelProvider(
    Arc<Mutex<Option<tokio_mpsc::Receiver<Result<StreamEvent>>>>>,
    Option<crate::provider::NativeToolResultSender>,
    bool,
);

#[async_trait]
impl Provider for ChannelProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        if let Some(rx) = self.0.lock().unwrap().take() {
            Ok(Box::pin(ReceiverStream::new(rx)))
        } else {
            Ok(Box::pin(futures::stream::iter([
                Ok(StreamEvent::TextDelta("done".into())),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                }),
            ])))
        }
    }
    fn native_result_sender(&self) -> Option<crate::provider::NativeToolResultSender> {
        self.1.clone()
    }
    fn handles_tools_internally(&self) -> bool {
        self.2
    }
    fn name(&self) -> &str {
        "keyed-stream-test"
    }
    fn supports_compaction(&self) -> bool {
        false
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

struct CaptureTool(InputLog);
#[async_trait]
impl crate::tool::Tool for CaptureTool {
    fn name(&self) -> &str {
        "capture"
    }
    fn description(&self) -> &str {
        "Capture test input"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object"})
    }
    async fn execute(&self, input: Value, _: crate::tool::ToolContext) -> Result<ToolOutput> {
        self.0.lock().unwrap().push(input);
        Ok(ToolOutput::new("ok"))
    }
}

async fn setup() -> (Agent, tokio_mpsc::Sender<Result<StreamEvent>>, InputLog) {
    setup_with(None, false).await
}

#[path = "tool_receipts.rs"]
mod receipts;

async fn setup_with(
    sender: Option<crate::provider::NativeToolResultSender>,
    sdk: bool,
) -> (Agent, tokio_mpsc::Sender<Result<StreamEvent>>, InputLog) {
    setup_in_scope(sender, sdk, false).await
}

async fn setup_in_scope(
    sender: Option<crate::provider::NativeToolResultSender>,
    sdk: bool,
    hosted: bool,
) -> (Agent, tokio_mpsc::Sender<Result<StreamEvent>>, InputLog) {
    let (tx, rx) = tokio_mpsc::channel(32);
    let provider = Arc::new(ChannelProvider(Arc::new(Mutex::new(Some(rx))), sender, sdk));
    let log = Arc::new(Mutex::new(Vec::new()));
    let registry = Registry::empty();
    registry
        .register("capture".into(), Arc::new(CaptureTool(log.clone())))
        .await;
    let mut agent = if hosted {
        let id = format!("receipt-test::{}", uuid::Uuid::new_v4());
        let session = crate::session::Session::create_with_id(id, None, None);
        Agent::new_with_session(provider, registry, session, None)
    } else {
        Agent::new(provider, registry)
    };
    agent.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "capture both".into(),
            cache_control: None,
        }],
    );
    (agent, tx, log)
}

fn start(id: &str) -> StreamEvent {
    StreamEvent::ToolUseStart {
        id: id.into(),
        name: "capture".into(),
    }
}
fn delta(id: &str, delta: &str) -> StreamEvent {
    StreamEvent::ToolInputDeltaFor {
        id: id.into(),
        delta: delta.into(),
    }
}
fn end(id: &str) -> StreamEvent {
    StreamEvent::ToolUseEndFor { id: id.into() }
}
fn finish() -> StreamEvent {
    StreamEvent::MessageEnd {
        stop_reason: Some("tool_use".into()),
    }
}

async fn next_tool_event(rx: &mut tokio_mpsc::UnboundedReceiver<ServerEvent>) -> ServerEvent {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = rx.recv().await.expect("turn remains open");
            if matches!(
                event,
                ServerEvent::ToolStart { .. }
                    | ServerEvent::ToolInput { .. }
                    | ServerEvent::ToolExec { .. }
            ) {
                return event;
            }
        }
    })
    .await
    .expect("tool event must arrive without more provider output")
}

fn token_report(
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
) -> StreamEvent {
    StreamEvent::TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct LiveUsage {
    input: u64,
    output: u64,
    prompt_tokens: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
    ttls: Option<CacheWriteTtls>,
    budget: Option<usize>,
    pricing: Option<UsagePricingStatus>,
}

async fn usage_round(
    streaming: bool,
    events: impl IntoIterator<Item = StreamEvent>,
    late_receipts: &[Option<u64>],
) -> (Option<crate::session::StoredTokenUsage>, Vec<LiveUsage>) {
    let (mut agent, provider, _) = setup().await;
    for event in events
        .into_iter()
        .chain([
            StreamEvent::TextDelta("done".into()),
            StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            },
        ])
        .chain(late_receipts.iter().copied().map(StreamEvent::MeteredCost))
    {
        provider.try_send(Ok(event)).unwrap();
    }
    drop(provider);
    let mut reports = Vec::new();
    if streaming {
        let (tx, mut rx) = tokio_mpsc::unbounded_channel();
        agent.run_turn_streaming_mpsc(tx).await.unwrap();
        while let Ok(event) = rx.try_recv() {
            if let ServerEvent::TokenUsage {
                input,
                output,
                response_only: false,
                prompt_tokens,
                cache_read_input,
                cache_creation_input,
                cache_write_ttls,
                effective_budget,
                pricing,
            } = event
            {
                reports.push(LiveUsage {
                    input,
                    output,
                    prompt_tokens,
                    read: cache_read_input,
                    write: cache_creation_input,
                    ttls: cache_write_ttls,
                    budget: effective_budget,
                    pricing,
                });
            }
        }
    } else {
        agent.run_turn(false).await.unwrap();
    }
    let restored = Session::load(agent.session_id()).unwrap();
    let assistant = restored
        .messages
        .into_iter()
        .find(|m| m.role == Role::Assistant)
        .unwrap();
    let latest = agent.last_usage();
    let row = assistant.token_usage.as_ref();
    assert_eq!(latest.prompt_tokens, row.and_then(|r| r.prompt_tokens));
    assert_eq!(
        latest.pricing == Some(UsagePricingStatus::Partial),
        row.is_none_or(|r| r.partial)
    );
    if let Some(UsagePricingStatus::Metered { nanos }) = latest.pricing {
        assert_eq!(row.and_then(|r| r.metered_cost_nanos), Some(nanos));
    }
    if let Some(last) = reports.last() {
        assert_eq!(latest.pricing, last.pricing);
        assert_eq!(latest.prompt_tokens, last.prompt_tokens);
    }
    (assistant.token_usage, reports)
}

#[tokio::test]
async fn both_agent_loops_preserve_absent_partial_and_zero_usage() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for (input, output, read, receipt, snapshots) in [
            (None, None, None, None, 1),
            (None, None, None, Some(123), 1),
            (None, Some(9), None, Some(123), 1),
            (Some(12), None, None, Some(123), 2),
            (None, None, Some(4), Some(123), 1),
            (Some(0), Some(0), Some(0), None, 2),
            (Some(12), Some(9), None, None, 2),
        ] {
            let mut events = Vec::new();
            // A discarded attempt cannot fill in an absent final output.
            if input.is_some() && output.is_none() {
                events.push(token_report(None, Some(42), None, None));
                events.push(StreamEvent::RetryRollback { attempt: 1, max: 2 });
            }
            // Providers can report output first and fill in the prompt later.
            if output.is_some() {
                events.push(token_report(None, output, None, None));
            }
            if input.is_some() || read.is_some() {
                events.push(token_report(input, None, read, None));
            }
            let partial = input.is_none() || output.is_none();
            // A receipt cannot fill in missing usage or make a partial report complete.
            let late = receipt.map(Some);
            let (stored, reports) = usage_round(streaming, events, late.as_slice()).await;
            assert_eq!(reports.len(), if streaming { snapshots } else { 0 });
            if input.is_none() && output.is_none() && read.is_none() {
                assert!(stored.is_none());
                if streaming {
                    let last = &reports[0];
                    assert_eq!((last.input, last.output, last.prompt_tokens), (0, 0, None));
                    assert_eq!(last.pricing, Some(UsagePricingStatus::Partial));
                }
                continue;
            }
            let usage = stored.unwrap();
            assert_eq!(usage.partial, partial);
            assert_eq!(usage.input_tokens, input.unwrap_or(0));
            assert_eq!(usage.output_tokens, output.unwrap_or(0));
            assert_eq!(usage.cache_read_input_tokens, read);
            assert_eq!(usage.prompt_tokens, input);
            assert!(usage.request_elapsed_ms.is_some());
            assert_eq!(usage.metered_cost_nanos, None);
            if streaming {
                let last = reports.last().unwrap();
                assert_eq!(last.input, input.unwrap_or(0));
                assert_eq!(last.output, output.unwrap_or(0));
                assert_eq!(last.prompt_tokens, usage.prompt_tokens);
                assert_eq!(last.read, read);
                assert_eq!(last.pricing, partial.then_some(UsagePricingStatus::Partial));
            }
        }
    }
}

#[tokio::test]
async fn both_agent_loops_price_only_complete_single_receipts() {
    use UsagePricingStatus::{Metered, Partial, Unpriced};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let ttls = CacheWriteTtls {
        five_minutes: 4,
        one_hour: 3,
    };
    let price = Some(Metered { nanos: 123_456_789 });
    for streaming in [false, true] {
        for (early, late, expected) in [
            (vec![], vec![], vec![None]),
            (vec![Some(0)], vec![], vec![Some(Metered { nanos: 0 })]),
            (vec![None], vec![], vec![Some(Unpriced)]),
            (vec![], vec![Some(123_456_789)], vec![None, price]),
            (vec![], vec![None], vec![None, Some(Unpriced)]),
            (
                vec![Some(123_456_789)],
                vec![None],
                vec![price, Some(Partial)],
            ),
            (vec![], vec![Some(1), Some(1)], vec![None, Some(Partial)]),
            (vec![None, Some(2)], vec![], vec![Some(Partial)]),
        ] {
            let events = early.into_iter().map(StreamEvent::MeteredCost).chain([
                StreamEvent::CacheWriteTtls(ttls),
                StreamEvent::InputIncludesCache(false),
                token_report(Some(60), None, Some(20), Some(7)),
                // A placeholder zero cannot rewind the prompt count.
                token_report(Some(0), Some(9), None, None),
                // A stale report must not change cache classification either.
                token_report(Some(40), Some(7), Some(0), Some(0)),
            ]);
            let (stored, reports) = usage_round(streaming, events, &late).await;
            let stored = stored.unwrap();
            assert_eq!((stored.input_tokens, stored.output_tokens), (60, 9));
            assert_eq!(stored.cache_read_input_tokens, Some(20));
            assert_eq!(stored.cache_creation_input_tokens, Some(7));
            let terminal = *expected.last().unwrap();
            assert_eq!(stored.partial, terminal == Some(Partial));
            assert_eq!(
                stored.metered_cost_nanos,
                match terminal {
                    Some(Metered { nanos }) => Some(nanos),
                    _ => None,
                }
            );
            if streaming {
                assert_eq!(reports.len(), expected.len());
                let budget = reports[0].budget;
                assert!(budget.is_some());
                for (report, pricing) in reports.into_iter().zip(expected) {
                    assert_eq!(
                        report,
                        LiveUsage {
                            input: 60,
                            output: 9,
                            prompt_tokens: Some(87),
                            read: Some(20),
                            write: Some(7),
                            ttls: Some(ttls),
                            budget,
                            pricing,
                        }
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn both_agent_loops_use_only_the_current_worker_counter_layout() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for (inclusive, expected) in [
            (Some(true), Some(100)),
            (Some(false), Some(185)),
            (None, None),
        ] {
            let events = [
                StreamEvent::InputIncludesCache(true),
                token_report(Some(500), Some(80), None, None),
                StreamEvent::RetryRollback { attempt: 1, max: 2 },
                StreamEvent::UpstreamProvider {
                    provider: "openai".into(),
                },
            ]
            .into_iter()
            .chain(inclusive.map(StreamEvent::InputIncludesCache))
            .chain([
                token_report(Some(100), None, Some(80), Some(5)),
                token_report(None, Some(7), None, None),
            ]);
            let (row, reports) = usage_round(streaming, events, &[]).await;
            let usage = row.unwrap();
            assert_eq!(usage.prompt_tokens, expected);
            assert_eq!(usage.partial, expected.is_none());
            assert_eq!((usage.input_tokens, usage.output_tokens), (100, 7));
            assert_eq!(usage.cache_read_input_tokens, Some(80));
            assert_eq!(usage.cache_creation_input_tokens, Some(5));
            assert_eq!(usage.metered_cost_nanos, None);
            if streaming {
                assert_eq!(reports.last().unwrap().prompt_tokens, expected);
            }
        }
    }
}

#[tokio::test]
async fn both_agent_loops_clear_receipts_and_counters_on_retry() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let events = [
            StreamEvent::MeteredCost(Some(123)),
            StreamEvent::InputIncludesCache(false),
            StreamEvent::CacheWriteTtls(CacheWriteTtls {
                five_minutes: 1,
                one_hour: 2,
            }),
            token_report(Some(30), Some(40), Some(5), Some(3)),
            StreamEvent::RetryRollback { attempt: 1, max: 2 },
            token_report(Some(0), Some(0), None, None),
        ];
        let (stored, reports) = usage_round(streaming, events, &[]).await;
        let usage = stored.unwrap();
        assert!(!usage.partial);
        assert_eq!(usage.metered_cost_nanos, None);
        assert_eq!((usage.input_tokens, usage.output_tokens), (0, 0));
        assert_eq!(usage.cache_read_input_tokens, None);
        assert_eq!(usage.cache_creation_input_tokens, None);
        if streaming {
            assert_eq!(reports.len(), 2);
            assert_eq!(
                reports[0].pricing,
                Some(UsagePricingStatus::Metered { nanos: 123 })
            );
            assert_eq!(reports[1].pricing, None);
            assert_eq!(reports[1].ttls, None);
            assert_eq!((reports[1].input, reports[1].output), (0, 0));
        }
    }
}

#[tokio::test]
async fn live_api_cost_clears_silent_retry_and_corrects_late_ttls() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let ttls = CacheWriteTtls {
        five_minutes: 1,
        one_hour: 2,
    };
    let initial = || {
        [
            StreamEvent::MeteredCost(Some(8)),
            StreamEvent::InputIncludesCache(false),
            token_report(Some(10), Some(2), Some(4), Some(3)),
        ]
    };
    let (stored, reports) = usage_round(
        true,
        initial()
            .into_iter()
            .chain([StreamEvent::RetryRollback { attempt: 2, max: 2 }]),
        &[],
    )
    .await;
    assert!(stored.is_none());
    assert_eq!(reports.len(), 2);
    assert_eq!(
        reports[0].pricing,
        Some(UsagePricingStatus::Metered { nanos: 8 })
    );
    assert_eq!(reports[1].pricing, Some(UsagePricingStatus::Partial));
    assert_eq!(reports[1].prompt_tokens, None);
    let (_, reports) = usage_round(
        true,
        initial()
            .into_iter()
            .chain([StreamEvent::CacheWriteTtls(ttls)]),
        &[],
    )
    .await;
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].pricing, reports[1].pricing);
    assert_eq!(reports[1].ttls, Some(ttls));
}

#[tokio::test]
async fn live_api_cost_forwards_output_before_prompt_or_stream_end() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for late_prompt in [false, true] {
        let (mut agent, provider_tx, _) = setup().await;
        let (tx, mut rx) = tokio_mpsc::unbounded_channel();
        let task = tokio::spawn(async move { agent.run_turn_streaming_mpsc(tx).await });
        let mut reports = vec![(None, Some(100), (0, 100)), (None, Some(200), (0, 200))];
        if late_prompt {
            reports.push((Some(500), None, (500, 200)));
        }
        for (input_tokens, output_tokens, expected) in reports {
            let pricing = if input_tokens.is_some() {
                // The receipt arrived after output, but the late prompt is
                // itself a new snapshot and must not need a final correction.
                provider_tx
                    .send(Ok(StreamEvent::MeteredCost(Some(17))))
                    .await
                    .unwrap();
                UsagePricingStatus::Metered { nanos: 17 }
            } else {
                UsagePricingStatus::Partial
            };
            provider_tx
                .send(Ok(token_report(input_tokens, output_tokens, None, None)))
                .await
                .unwrap();
            // Do not release any more output until the client sees this report.
            let got = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let ServerEvent::TokenUsage {
                        input,
                        output,
                        pricing,
                        ..
                    } = rx.recv().await.expect("turn remains open")
                    {
                        break ((input, output), pricing);
                    }
                }
            })
            .await
            .expect("usage must arrive during inference");
            assert_eq!(got, (expected, Some(pricing)));
        }
        provider_tx
            .send(Ok(StreamEvent::TextDelta("done".into())))
            .await
            .unwrap();
        provider_tx
            .send(Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }))
            .await
            .unwrap();
        drop(provider_tx);
        task.await.unwrap().unwrap();
        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, ServerEvent::TokenUsage { .. }),
                "duplicate final usage"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn swarm_parallelism_reminder_reaches_model_and_client_after_tool_result() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        check_swarm_parallelism_delivery(streaming).await;
    }
}

#[tokio::test]
async fn interleave_roles_survive_both_agent_loops() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let text = crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE;
    let roles = [
        ("background_task", Some(StoredDisplayRole::BackgroundTask)),
        ("user", None),
        ("jarvis_user", Some(StoredDisplayRole::JarvisUser)),
        ("system", Some(StoredDisplayRole::System)),
        ("file_activity", Some(StoredDisplayRole::FileActivity)),
    ];
    for streaming in [true, false] {
        let (mut agent, provider, _) = setup().await;
        for (role, _) in roles {
            let mut event = StreamEvent::SoftInterruptRelayed {
                content: text.into(),
                display_role: Some(role.into()),
                client_ids: vec![],
                local_attachments: Default::default(),
            };
            if role == "user"
                && let StreamEvent::SoftInterruptRelayed {
                    local_attachments, ..
                } = &mut event
            {
                local_attachments.0 = vec![
                    ("image/webp".into(), "private-image".into()),
                    ("video/mp4".into(), "private-clip".into()),
                ];
                assert!(!format!("{event:?}").contains("private-"));
                assert!(!serde_json::to_string(&event).unwrap().contains("private-"));
            }
            provider.send(Ok(event)).await.unwrap();
        }
        provider
            .send(Ok(StreamEvent::TextDelta("done".into())))
            .await
            .unwrap();
        provider
            .send(Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }))
            .await
            .unwrap();
        drop(provider);
        if streaming {
            let (tx, mut rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(tx).await.unwrap();
            let mut delivered = Vec::new();
            while let Ok(event) = rx.try_recv() {
                if let ServerEvent::SoftInterruptInjected {
                    content,
                    display_role,
                    point,
                    ..
                } = event
                    && point == "remote"
                {
                    assert_eq!(content, text);
                    delivered.push(display_role);
                }
            }
            assert_eq!(
                delivered,
                roles.map(|(name, role)| role.map(|_| name.to_owned()))
            );
        } else {
            agent.run_turn(false).await.unwrap();
        }
        let restored: Session =
            serde_json::from_slice(&serde_json::to_vec(&agent.session).unwrap()).unwrap();
        let stored = restored
            .messages
            .iter()
            .filter(|m| matches!(m.content.last(), Some(ContentBlock::Text { text: t, .. }) if t == text))
            .map(|m| {
                assert_eq!(m.role, Role::User);
                if m.display_role.is_none() {
                    assert!(matches!(&m.content[..], [
                        ContentBlock::Image { media_type: image, data },
                        ContentBlock::Video { media_type: video, data: clip },
                        ContentBlock::Text { .. },
                    ] if image == "image/webp" && data == "private-image" && video == "video/mp4" && clip == "private-clip"));
                } else {
                    assert_eq!(m.content.len(), 1);
                }
                m.display_role
            })
            .collect::<Vec<_>>();
        assert_eq!(stored, roles.map(|(_, role)| role));
    }
}

async fn check_swarm_parallelism_delivery(streaming: bool) {
    let (mut agent, provider_tx, _) = setup().await;
    agent
        .registry
        .register(
            "swarm".into(),
            Arc::new(crate::tool::CommunicateTool::new()),
        )
        .await;
    let lease = agent.claim_server_turn().unwrap();
    lease.swarm_nudge.watch(|| Some(0));
    tokio::time::advance(Duration::from_secs(300)).await;
    for event in [start("probe"), delta("probe", "{}"), end("probe"), finish()] {
        provider_tx.send(Ok(event)).await.unwrap();
    }
    drop(provider_tx);
    let (tx, mut rx) = tokio_mpsc::unbounded_channel();
    if streaming {
        agent
            .continue_turn_after_failover(&lease, None, tx)
            .await
            .unwrap();
    } else {
        agent.run_turn_observed(&lease, false, None).await.unwrap();
    }
    let reminder = crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE;
    let mut done = false;
    let mut injections = 0;
    while let Ok(event) = rx.try_recv() {
        match event {
            ServerEvent::ToolDone { .. } => done = true,
            ServerEvent::SoftInterruptInjected {
                content,
                display_role,
                point,
                ..
            } if content == reminder => {
                assert!(done);
                assert_eq!(point, "D");
                assert_eq!(display_role.as_deref(), Some("system"));
                injections += 1;
            }
            _ => {}
        }
    }
    assert_eq!(injections, usize::from(streaming));
    let (messages, _) = agent.messages_for_provider();
    let index = messages
        .iter()
        .position(|m| message_text(m) == reminder)
        .unwrap();
    assert_eq!(messages[index].role, Role::User);
    assert!(matches!(
        messages[index - 1].content[0],
        ContentBlock::ToolResult { .. }
    ));
    assert_eq!(message_text(&messages[index + 1]), "done");
}

#[tokio::test]
async fn keyed_tool_streaming_emits_each_name_before_args_and_executes_once() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let (mut agent, provider_tx, log) = setup().await;
    let (tx, mut rx) = tokio_mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        agent.run_turn_streaming_mpsc(tx).await.unwrap();
        agent
    });
    for id in ["a", "b"] {
        provider_tx.send(Ok(start(id))).await.unwrap();
        assert!(
            matches!(next_tool_event(&mut rx).await, ServerEvent::ToolStart { id: actual, name }
            if actual == id && name == "capture")
        );
        assert!(log.lock().unwrap().is_empty());
    }
    // Neither incomplete JSON nor another call's start may delay a fragment.
    for (id, fragment) in [
        ("b", "{\"value\":"),
        ("a", "{\"value\":\"a\"}"),
        ("b", "\"b\"}"),
    ] {
        provider_tx.send(Ok(delta(id, fragment))).await.unwrap();
        assert!(
            matches!(next_tool_event(&mut rx).await, ServerEvent::ToolInput { id: Some(actual), delta }
            if actual == id && delta == fragment)
        );
    }
    // A replayed start and duplicate/unknown ends must not execute twice.
    for event in [
        start("a"),
        end("a"),
        end("a"),
        end("missing"),
        end("b"),
        StreamEvent::ToolUseSignatureFor {
            id: "a".into(),
            signature: "signature-a".into(),
        },
        StreamEvent::ToolUseSignatureFor {
            id: "b".into(),
            signature: "signature-b".into(),
        },
        finish(),
    ] {
        provider_tx.send(Ok(event)).await.unwrap();
    }
    drop(provider_tx);
    let agent = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    let mut inputs = log.lock().unwrap().clone();
    inputs.sort_by_key(Value::to_string);
    assert_eq!(inputs, vec![json!({"value":"a"}), json!({"value":"b"})]);
    let mut executions = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let ServerEvent::ToolExec { id, .. } = event {
            executions.push(id);
        }
    }
    assert_eq!(executions, ["a", "b"]);
    for id in ["a", "b"] {
        assert!(agent.session.messages.iter().flat_map(|m| &m.content).any(
            |block| matches!(block,
            ContentBlock::ToolUse { id: actual, thought_signature: Some(signature), .. }
                if actual == id && signature == &format!("signature-{id}"))
        ));
    }
}

#[tokio::test]
async fn keyed_tool_streaming_blocking_loop_isolates_inputs_and_legacy_fallback() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let (mut agent, tx, log) = setup().await;
    for event in [
        start("a"),
        start("b"),
        delta("a", "{\"value\":1}"),
        delta("b", "{\"value\":2}"),
        end("b"),
        end("a"),
        end("a"),
        start("c"),
        StreamEvent::ToolInputDelta("{\"value\":3}".into()),
        StreamEvent::ToolUseEnd,
        finish(),
    ] {
        tx.send(Ok(event)).await.unwrap();
    }
    drop(tx);
    agent.run_turn(false).await.unwrap();
    let mut inputs = log.lock().unwrap().clone();
    inputs.sort_by_key(Value::to_string);
    assert_eq!(
        inputs,
        vec![json!({"value":1}), json!({"value":2}), json!({"value":3})]
    );
}

#[tokio::test]
async fn keyed_tool_streaming_rollback_discards_all_partial_calls() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let (mut agent, tx, log) = setup().await;
        for event in [
            start("a"),
            start("b"),
            delta("a", "{\"stale\":"),
            delta("b", "{\"stale\":"),
            StreamEvent::RetryRollback { attempt: 1, max: 2 },
            end("b"),
            start("a"),
            delta("a", "{\"fresh\":true}"),
            end("a"),
            finish(),
        ] {
            tx.send(Ok(event)).await.unwrap();
        }
        drop(tx);
        if streaming {
            let (events, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(events).await.unwrap();
        } else {
            agent.run_turn(false).await.unwrap();
        }
        assert_eq!(*log.lock().unwrap(), vec![json!({"fresh":true})]);
    }
}

fn native_citation_events() -> Vec<StreamEvent> {
    let mut events = vec![
        StreamEvent::TextDelta("Earlier commentary.".into()),
        StreamEvent::TextDone,
        StreamEvent::ProviderNative {
            provider: "openai".into(),
            item: json!({"type":"web_search_call", "id":"ws_citation", "status":"completed",
                "action":{"type":"search", "query":"native citation test"}}),
        },
    ];
    for label in ["B", "C"] {
        let old_text = format!("{label}. \u{e200}cite\u{e202}turn0search12\u{e201}");
        let new_text = format!("{label}. [{label}](<https://source.example/{label}>)");
        events.push(StreamEvent::TextDelta(old_text.clone()));
        events.push(StreamEvent::TextSuffixReplace { old_text, new_text });
        events.push(StreamEvent::TextDone);
    }
    events
}

#[tokio::test]
async fn native_citation_corrections_preserve_earlier_text_and_native_replay() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let (mut agent, tx, _) = setup().await;
        for event in native_citation_events()
            .into_iter()
            .chain([StreamEvent::MessageEnd { stop_reason: None }])
        {
            tx.send(Ok(event)).await.unwrap();
        }
        drop(tx);
        let (out, mut rx) = tokio_mpsc::unbounded_channel();
        if streaming {
            agent.run_turn_streaming_mpsc(out).await.unwrap();
        } else {
            agent.run_turn(false).await.unwrap();
        }
        let assistant = agent
            .session
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .unwrap();
        assert!(matches!(&assistant.content[..], [
            ContentBlock::Text { text: a, .. },
            ContentBlock::ProviderNative { provider, item },
            ContentBlock::Text { text: bc, .. },
        ] if a == "Earlier commentary." && provider == "openai" && item["id"] == "ws_citation"
            && bc == "B. [B](<https://source.example/B>)C. [C](<https://source.example/C>)"));
        if streaming {
            let mut corrections = 0;
            let mut correction_pending = false;
            while let Ok(event) = rx.try_recv() {
                match event {
                    ServerEvent::TextSuffixReplace { old_text, new_text } => {
                        assert!(old_text.contains("turn0search12"));
                        assert!(new_text.contains("https://source.example/"));
                        corrections += 1;
                        correction_pending = true;
                    }
                    ServerEvent::TextDone => correction_pending = false,
                    _ => assert!(!correction_pending, "correction must precede TextDone"),
                }
            }
            assert_eq!(corrections, 2);
        }
    }
}

#[tokio::test]
async fn retry_after_native_citation_correction_discards_the_entire_attempt() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let (mut agent, tx, _) = setup().await;
        for event in native_citation_events().into_iter().chain([
            StreamEvent::RetryRollback { attempt: 1, max: 2 },
            StreamEvent::TextDelta("Fresh response.".into()),
            StreamEvent::MessageEnd { stop_reason: None },
        ]) {
            tx.send(Ok(event)).await.unwrap();
        }
        drop(tx);
        if streaming {
            let (out, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(out).await.unwrap();
        } else {
            agent.run_turn(false).await.unwrap();
        }
        let assistant = agent
            .session
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .unwrap();
        assert!(
            matches!(&assistant.content[..], [ContentBlock::Text { text, .. }]
            if text == "Fresh response.")
        );
    }
}
