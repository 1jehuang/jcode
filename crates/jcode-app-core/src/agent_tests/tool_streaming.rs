use super::*;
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
    let (tx, rx) = tokio_mpsc::channel(32);
    let provider = Arc::new(ChannelProvider(Arc::new(Mutex::new(Some(rx))), sender, sdk));
    let log = Arc::new(Mutex::new(Vec::new()));
    let registry = Registry::empty();
    registry
        .register("capture".into(), Arc::new(CaptureTool(log.clone())))
        .await;
    let mut agent = Agent::new(provider, registry);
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

#[tokio::test]
async fn both_agent_loops_preserve_absent_partial_and_zero_usage() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for (input, output, read) in [
            (None, None, None),
            (None, Some(9), None),
            (Some(12), None, None),
            (None, None, Some(4)),
            (Some(0), Some(0), Some(0)),
            (Some(12), Some(9), None),
        ] {
            let (mut agent, provider, _) = setup().await;
            // A discarded attempt cannot fill in an absent final output.
            if input.is_some() && output.is_none() {
                provider
                    .try_send(Ok(StreamEvent::TokenUsage {
                        input_tokens: None,
                        output_tokens: Some(42),
                        cache_read_input_tokens: None,
                        cache_creation_input_tokens: None,
                    }))
                    .unwrap();
                provider
                    .try_send(Ok(StreamEvent::RetryRollback { attempt: 1, max: 2 }))
                    .unwrap();
            }
            // Providers can report output first and fill in the prompt later.
            for (input_tokens, output_tokens, cache_read_input_tokens) in
                [(None, output, None), (input, None, read)]
            {
                if input_tokens.is_none()
                    && output_tokens.is_none()
                    && cache_read_input_tokens.is_none()
                {
                    continue;
                }
                provider
                    .try_send(Ok(StreamEvent::TokenUsage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens: None,
                    }))
                    .unwrap();
            }
            provider
                .try_send(Ok(StreamEvent::TextDelta("done".into())))
                .unwrap();
            provider
                .try_send(Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                }))
                .unwrap();
            drop(provider);
            if streaming {
                let (tx, _rx) = tokio_mpsc::unbounded_channel();
                agent.run_turn_streaming_mpsc(tx).await.unwrap();
            } else {
                agent.run_turn(false).await.unwrap();
            }
            let restored: Session =
                serde_json::from_slice(&serde_json::to_vec(&agent.session).unwrap()).unwrap();
            let assistant = restored
                .messages
                .iter()
                .find(|m| m.role == Role::Assistant)
                .unwrap();
            if input.is_none() && output.is_none() && read.is_none() {
                assert!(assistant.token_usage.is_none());
                continue;
            }
            let usage = assistant.token_usage.as_ref().unwrap();
            assert_eq!(usage.partial, input.is_none() || output.is_none());
            assert_eq!(usage.input_tokens, input.unwrap_or(0));
            assert_eq!(usage.output_tokens, output.unwrap_or(0));
            assert_eq!(usage.cache_read_input_tokens, read);
            assert_eq!(usage.prompt_tokens, input);
            assert!(usage.request_elapsed_ms.is_some());
            assert_eq!(usage.metered_cost_nanos, None);
        }
    }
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
            provider_tx
                .send(Ok(StreamEvent::TokenUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                }))
                .await
                .unwrap();
            // Do not release any more output until the client sees this report.
            let got = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let ServerEvent::TokenUsage { input, output, .. } =
                        rx.recv().await.expect("turn remains open")
                    {
                        break (input, output);
                    }
                }
            })
            .await
            .expect("usage must arrive during inference");
            assert_eq!(got, expected);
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
            provider
                .send(Ok(StreamEvent::SoftInterruptRelayed {
                    content: text.into(),
                    display_role: Some(role.into()),
                    client_ids: vec![],
                }))
                .await
                .unwrap();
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
            .filter(|m| matches!(&m.content[..], [ContentBlock::Text { text: t, .. }] if t == text))
            .map(|m| {
                assert_eq!(m.role, Role::User);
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
