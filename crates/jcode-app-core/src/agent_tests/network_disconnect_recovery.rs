use super::*;
use crate::network_retry::test_hooks::{TestNetworkHooks, with_test_network_hooks};
use jcode_provider_core::transport::TenantOpenAIHttpsEof;

#[derive(Clone)]
enum MockCallScript {
    Events(Vec<StreamEvent>),
    ConnectError(String),
    StreamErrorAfterPartial { partial: String, error: String },
    StreamEventError { message: String },
    TenantEof(Vec<StreamEvent>, Option<&'static str>),
    SuccessText(String),
}

struct ScriptedNetworkProvider {
    relay: bool,
    internal_tools: bool,
    scripts: Arc<std::sync::Mutex<std::collections::VecDeque<MockCallScript>>>,
    calls: Arc<std::sync::Mutex<usize>>,
}

impl ScriptedNetworkProvider {
    fn new(scripts: Vec<MockCallScript>) -> Self {
        Self {
            relay: false,
            internal_tools: false,
            scripts: Arc::new(std::sync::Mutex::new(scripts.into())),
            calls: Arc::new(std::sync::Mutex::new(0)),
        }
    }
}

#[async_trait]
impl Provider for ScriptedNetworkProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        drop(calls);

        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| MockCallScript::SuccessText("fallback done".to_string()));

        match script {
            MockCallScript::Events(events) => {
                Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
            }
            MockCallScript::ConnectError(err) => Err(anyhow::anyhow!(err)),
            MockCallScript::TenantEof(events, context) => {
                let mut error = anyhow::Error::new(TenantOpenAIHttpsEof);
                if let Some(context) = context {
                    error = error.context(context);
                }
                Ok(Box::pin(futures::stream::iter(
                    events.into_iter().map(Ok).chain([Err(error)]),
                )))
            }
            MockCallScript::StreamErrorAfterPartial { partial, error } => {
                let events: Vec<Result<StreamEvent>> = vec![
                    Ok(StreamEvent::TextDelta(partial)),
                    Err(anyhow::anyhow!(error)),
                ];
                Ok(Box::pin(futures::stream::iter(events)))
            }
            MockCallScript::StreamEventError { message } => {
                let events: Vec<Result<StreamEvent>> = vec![Ok(StreamEvent::Error {
                    message,
                    retry_after_secs: None,
                })];
                Ok(Box::pin(futures::stream::iter(events)))
            }
            MockCallScript::SuccessText(text) => {
                let events: Vec<Result<StreamEvent>> = vec![
                    Ok(StreamEvent::TextDelta(text)),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }),
                ];
                Ok(Box::pin(futures::stream::iter(events)))
            }
        }
    }

    fn name(&self) -> &'static str {
        "mock-network"
    }

    fn supports_compaction(&self) -> bool {
        true
    }
    fn owns_agent_loop(&self) -> bool {
        self.relay
    }
    fn handles_tools_internally(&self) -> bool {
        self.internal_tools
    }
    fn relays_remote_agent_activity(&self) -> bool {
        self.relay
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            relay: self.relay,
            internal_tools: self.internal_tools,
            scripts: self.scripts.clone(),
            calls: self.calls.clone(),
        })
    }
}

async fn run_script(agent: &mut Agent, streaming: bool) -> Result<()> {
    let hooks = TestNetworkHooks::from_probe_sequence(vec![true]);
    with_test_network_hooks(hooks, async {
        if streaming {
            let (tx, _rx) = tokio_mpsc::unbounded_channel();
            agent
                .run_once_streaming_mpsc("continue", Vec::new(), None, tx)
                .await
        } else {
            agent.run_once_capture("continue").await.map(|_| ())
        }
    })
    .await
}

#[tokio::test]
async fn live_status_capture_merges_native_fragments_before_projecting() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let report = |input_tokens, output_tokens, cache_read_input_tokens| StreamEvent::TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens: None,
    };
    let provider = ScriptedNetworkProvider::new(vec![MockCallScript::Events(vec![
        StreamEvent::InputIncludesCache(false),
        report(Some(20), None, Some(100)),
        report(None, Some(3), None),
        report(Some(0), Some(0), None),
        report(Some(10), Some(1), Some(0)),
        StreamEvent::TextDelta("answer".into()),
        StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".into()),
        },
    ])]);
    let mut agent = Agent::new(Arc::new(provider), Registry::empty());
    let capture = crate::server::CaptureStatus::new();
    agent
        .run_once_capture_observed("prompt", None, Some(&capture))
        .await?;
    let status = capture.snapshot();
    assert_eq!(
        (status.input_tokens, status.output_tokens),
        (Some(120), Some(3))
    );
    Ok(())
}

#[tokio::test]
async fn receipt_history_rewind_drops_context_not_lifetime_output() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let provider = ScriptedNetworkProvider::new(vec![MockCallScript::Events(vec![
        StreamEvent::TokenUsage {
            input_tokens: Some(20),
            output_tokens: Some(2),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        },
        StreamEvent::TextDelta("answer".into()),
        StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".into()),
        },
    ])]);
    let mut agent = Agent::new(Arc::new(provider), Registry::empty());
    let text = agent
        .run_once_capture_with_attachments("prompt", vec![])
        .await?;
    assert_eq!(text.trim(), "answer");
    let id = agent.session_id().to_string();
    assert_eq!(
        crate::session_metrics::snapshot(&id, std::time::Duration::from_secs(60))
            .unwrap()
            .turns,
        1
    );
    assert_eq!(
        crate::session_metrics::token_totals(&id),
        (Some(20), Some(2))
    );
    assert!(agent.rewind_to_message(0).is_err());
    assert!(crate::session_telemetry::load_context(&agent.session).is_some());
    let compaction = agent.registry.compaction();
    compaction.write().await.update_observed_input_tokens(9_999);
    {
        let lock = compaction.read().await;
        assert!(agent.rewind_to_message(1).is_err());
        assert_eq!(lock.stats().observed_input_tokens, Some(9_999));
        assert!(crate::session_telemetry::load_context(&agent.session).is_some());
    }
    assert_eq!(agent.rewind_to_message(1).unwrap(), 1);
    assert_eq!(compaction.read().await.stats().observed_input_tokens, None);
    assert!(crate::session_telemetry::load_context(&agent.session).is_none());
    assert_eq!(crate::session_metrics::token_totals(&id), (None, Some(2)));
    crate::session_telemetry::save_context(&agent.session, 9, None, "mock-network", None, None);
    {
        let mut lock = compaction.write().await;
        lock.update_observed_input_tokens(9);
        assert!(agent.undo_rewind().is_err());
        assert!(crate::session_telemetry::load_context(&agent.session).is_some());
    }
    assert_eq!(agent.undo_rewind().unwrap(), 1);
    assert_eq!(compaction.read().await.stats().observed_input_tokens, None);
    assert!(crate::session_telemetry::load_context(&agent.session).is_none());
    assert_eq!(agent.session.token_usage_totals().output_tokens, 2);
    Ok(())
}

#[tokio::test]
async fn both_agent_loops_forget_stale_compaction_input_on_accepted_missing_prompt() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for streaming in [false, true] {
        for input in [None, Some(0)] {
            let provider = ScriptedNetworkProvider::new(vec![MockCallScript::Events(vec![
                StreamEvent::TokenUsage {
                    input_tokens: input,
                    output_tokens: Some(10),
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                },
                StreamEvent::TextDelta("answer".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ])]);
            let mut agent = Agent::new(Arc::new(provider), Registry::empty());
            let compaction = agent.registry.compaction();
            compaction.write().await.update_observed_input_tokens(9_999);
            if streaming {
                agent.add_message(Role::User, Message::user("check").content);
                let (tx, _rx) = tokio_mpsc::unbounded_channel();
                agent.run_turn_streaming_mpsc(tx).await?;
            } else {
                agent
                    .run_once_capture_with_attachments("check", vec![])
                    .await?;
            }
            assert_eq!(compaction.read().await.stats().observed_input_tokens, input);
            assert_eq!(
                crate::session_telemetry::load_context(&agent.session).map(|v| v.context_tokens),
                input
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn both_agent_loops_keep_previous_observation_on_rejected_tool_stream() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for streaming in [false, true] {
        let provider = ScriptedNetworkProvider::new(vec![MockCallScript::Events(vec![
            StreamEvent::TokenUsage {
                input_tokens: Some(1234),
                output_tokens: Some(1),
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            StreamEvent::ToolUseStart {
                id: "x".into(),
                name: "read".into(),
            },
            StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            },
        ])]);
        let mut agent = Agent::new(Arc::new(provider), Registry::empty());
        let compaction = agent.registry.compaction();
        compaction.write().await.update_observed_input_tokens(999);
        crate::session_telemetry::save_context(
            &agent.session,
            999,
            None,
            "mock-network",
            None,
            None,
        );
        assert!(run_script(&mut agent, streaming).await.is_err());
        assert_eq!(
            compaction.read().await.stats().observed_input_tokens,
            Some(999)
        );
        assert_eq!(
            crate::session_telemetry::load_context(&agent.session)
                .unwrap()
                .context_tokens,
            999
        );
    }
    Ok(())
}

#[tokio::test]
async fn both_agent_loops_keep_omitted_response_history_incomplete() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for streaming in [false, true] {
        let end = StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".into()),
        };
        let counters = StreamEvent::TokenUsage {
            input_tokens: Some(20),
            output_tokens: Some(1),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        };
        let omitted = if streaming {
            vec![end.clone()]
        } else {
            vec![
                StreamEvent::TextDelta(" \t ".into()),
                counters.clone(),
                end.clone(),
            ]
        };
        let provider = ScriptedNetworkProvider::new(vec![
            MockCallScript::Events(omitted),
            MockCallScript::Events(vec![
                StreamEvent::TextDelta("recovered".into()),
                counters,
                StreamEvent::MeteredCost(Some(7)),
                end,
            ]),
        ]);
        let calls = provider.calls.clone();
        let mut agent = Agent::new(Arc::new(provider), Registry::empty());
        agent.add_message(Role::User, Message::user("check").content);
        agent.add_message_ext(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call".into(),
                name: "read".into(),
                input: serde_json::json!({}),
                thought_signature: None,
            }],
            None,
            Some(serde_json::from_value(serde_json::json!({
                "input_tokens": 10, "output_tokens": 1, "metered_cost_nanos": 3
            }))?),
        );
        agent.add_message(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call".into(),
                content: "ok".into(),
                is_error: None,
            }],
        );
        if streaming {
            let (tx, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(tx).await?;
        } else {
            agent.run_turn(false).await?;
        }
        assert_eq!(*calls.lock().unwrap(), 2);
        let restored = Session::load(agent.session_id())?;
        let receipts: Vec<_> = restored
            .messages
            .iter()
            .filter(|msg| msg.role == Role::Assistant)
            .map(|msg| {
                msg.token_usage
                    .as_ref()
                    .and_then(|u| u.response_cost_nanos())
            })
            .collect();
        assert_eq!(receipts, [Some(3), Some(7)]);
        let totals = restored.token_usage_totals();
        assert!(totals.partial);
        assert_eq!(totals.complete_cost_nanos(), None);
        assert!(
            crate::session::render_messages(&restored)
                .iter()
                .all(|row| row.response_stats.is_none())
        );
    }
    Ok(())
}

#[tokio::test]
async fn tenant_https_eof_rolls_back_only_the_current_draft_in_both_loops() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for streaming in [false, true] {
        let draft =
            MockCallScript::TenantEof(vec![StreamEvent::TextDelta("truncated".into())], None);
        let provider = ScriptedNetworkProvider::new(vec![
            draft.clone(),
            MockCallScript::SuccessText("clean answer".into()),
        ]);
        let calls = provider.calls.clone();
        let mut agent = Agent::new(Arc::new(provider), Registry::empty());
        if streaming {
            let (tx, mut rx) = tokio_mpsc::unbounded_channel();
            with_test_network_hooks(
                TestNetworkHooks::from_probe_sequence(vec![true]),
                agent.run_once_streaming_mpsc("continue", Vec::new(), None, tx),
            )
            .await?;
            let mut rollbacks = 0;
            let mut text = String::new();
            while let Ok(event) = rx.try_recv() {
                match event {
                    ServerEvent::RetryRollback { .. } => {
                        rollbacks += 1;
                        text.clear();
                    }
                    ServerEvent::TextDelta { text: delta } => text.push_str(&delta),
                    _ => {}
                }
            }
            assert_eq!(rollbacks, 1);
            assert_eq!(text, "clean answer");
        } else {
            run_script(&mut agent, false).await?;
        }
        assert_eq!(*calls.lock().unwrap(), 2);
        let answers: Vec<_> = agent
            .session
            .messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(answers, ["clean answer"]);

        let max = crate::network_retry::MAX_ONLINE_NETWORK_RETRIES as usize + 1;
        let provider = ScriptedNetworkProvider::new(vec![draft; max + 1]);
        let calls = provider.calls.clone();
        let mut agent = Agent::new(Arc::new(provider), Registry::empty());
        run_script(&mut agent, streaming).await.unwrap_err();
        assert_eq!(*calls.lock().unwrap(), max);
    }
    Ok(())
}

#[tokio::test]
async fn tenant_https_eof_cannot_override_ownership_or_execution_fences() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for streaming in [false, true] {
        let draft = StreamEvent::TextDelta("truncated".into());
        let eof = |context| MockCallScript::TenantEof(vec![draft.clone()], context);
        let after = |event| MockCallScript::TenantEof(vec![draft.clone(), event], None);
        let untyped = |error| MockCallScript::StreamErrorAfterPartial {
            partial: "draft".into(),
            error,
        };
        let local = |script| (false, false, script);
        for (relay, internal_tools, script) in [
            (true, false, eof(None)),
            (false, true, eof(None)),
            local(after(StreamEvent::MessageEnd { stop_reason: None })),
            local(after(StreamEvent::ToolResult {
                tool_use_id: "already-ran".into(),
                content: "ok".into(),
                is_error: false,
            })),
            local(eof(Some("wrapped"))),
            local(eof(Some(
                "hosted turn outcome unknown: worker failed after dispatch",
            ))),
            local(eof(Some("hosted turn not replayable"))),
            local(untyped(TenantOpenAIHttpsEof.to_string())),
            local(untyped(format!("provider quoted '{TenantOpenAIHttpsEof}'"))),
            local(untyped(format!(
                "turn execution or persistence failed: hosted turn not replayable: {TenantOpenAIHttpsEof}"
            ))),
            local(MockCallScript::Events(vec![
                draft.clone(),
                StreamEvent::Error {
                    message: TenantOpenAIHttpsEof.to_string(),
                    retry_after_secs: Some(1),
                },
            ])),
        ] {
            let mut provider = ScriptedNetworkProvider::new(vec![script]);
            provider.relay = relay;
            provider.internal_tools = internal_tools;
            let calls = provider.calls.clone();
            let mut agent = Agent::new(Arc::new(provider), Registry::empty());
            run_script(&mut agent, streaming).await.unwrap_err();
            assert_eq!(*calls.lock().unwrap(), 1);
        }
    }
    Ok(())
}

#[tokio::test]
async fn neither_agent_loop_retries_an_overload_after_visible_output() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let message =
        "Stream error: service_unavailable_error (server_is_overloaded): upstream connection reset";
    for streaming in [false, true] {
        let provider =
            ScriptedNetworkProvider::new(vec![MockCallScript::StreamErrorAfterPartial {
                partial: "visible draft".into(),
                error: message.into(),
            }]);
        let calls = provider.calls.clone();
        let mut agent = Agent::new(Arc::new(provider), Registry::empty());
        let error = run_script(&mut agent, streaming).await.unwrap_err();
        assert!(format!("{error:#}").contains(message));
        assert_eq!(*calls.lock().unwrap(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn streamed_errors_cannot_replay_a_relay_or_a_completed_tool() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for relay in [false, true] {
            for message in [
                "connection reset by peer",
                "context_length_exceeded: prompt is too long",
            ] {
                let mut events = vec![];
                if !relay {
                    events.push(StreamEvent::ToolResult {
                        tool_use_id: "already-ran".into(),
                        content: "ok".into(),
                        is_error: false,
                    });
                }
                events.push(StreamEvent::Error {
                    message: message.into(),
                    retry_after_secs: None,
                });
                let mut provider =
                    ScriptedNetworkProvider::new(vec![MockCallScript::Events(events)]);
                provider.relay = relay;
                let calls = provider.calls.clone();
                let mut agent = Agent::new(Arc::new(provider), Registry::empty());
                for _ in 0..20 {
                    agent.add_message(Role::User, Message::user("old").content);
                    agent.add_message(Role::Assistant, Message::user("reply").content);
                }
                let error = run_script(&mut agent, streaming).await.unwrap_err();
                assert!(format!("{error:#}").contains(message));
                assert_eq!(*calls.lock().unwrap(), 1);
                assert!(agent.session.compaction.is_none());
                if !relay {
                    assert_eq!(
                        crate::network_retry::hosted_turn_stop(&error.to_string()),
                        Some(crate::network_retry::HostedTurnStop::CommittedWork)
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn relay_keeps_completed_tool_round_across_rollback_or_terminal_error() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for failed in [false, true] {
            let mut events = vec![
                StreamEvent::TextDelta("checked once".into()),
                StreamEvent::ToolUseStart {
                    id: "unique".into(),
                    name: "read".into(),
                },
                StreamEvent::ToolInputDelta("{}".into()),
                StreamEvent::ToolUseEnd,
                StreamEvent::ToolResult {
                    tool_use_id: "unique".into(),
                    content: "stored".into(),
                    is_error: false,
                },
            ];
            if failed {
                events.push(StreamEvent::Error {
                    message: "hosted turn not replayable: 429".into(),
                    retry_after_secs: Some(1),
                });
            } else {
                events.extend([
                    StreamEvent::TextDelta("discard".into()),
                    StreamEvent::RetryRollback { attempt: 2, max: 3 },
                    StreamEvent::TextDelta("clean answer".into()),
                    StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".into()),
                    },
                ]);
            }
            let mut provider = ScriptedNetworkProvider::new(vec![MockCallScript::Events(events)]);
            provider.relay = true;
            let mut agent = Agent::new(Arc::new(provider), Registry::empty());
            assert_eq!(run_script(&mut agent, streaming).await.is_err(), failed);
            let blocks: Vec<_> = agent
                .session
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .collect();
            assert_eq!(
                blocks
                    .iter()
                    .filter(|b| matches!(b,ContentBlock::ToolUse{id,..} if id=="unique"))
                    .count(),
                1
            );
            assert_eq!(blocks.iter().filter(|b| matches!(b,ContentBlock::ToolResult{tool_use_id,content,..} if tool_use_id=="unique" && content=="stored")).count(), 1);
            assert!(
                !blocks
                    .iter()
                    .any(|b| matches!(b,ContentBlock::Text{text,..} if text.contains("discard")))
            );
            assert_eq!(
                blocks
                    .iter()
                    .any(|b| matches!(b,ContentBlock::Text{text,..} if text=="clean answer")),
                !failed
            );
        }
    }
}

#[tokio::test]
async fn opening_another_stream_does_not_reset_the_compaction_budget() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let provider = ScriptedNetworkProvider::new(vec![
            MockCallScript::StreamEventError {
                message: "context_length_exceeded: prompt is too long".into()
            };
            12
        ]);
        let calls = provider.calls.clone();
        let mut agent = Agent::new(Arc::new(provider), Registry::empty());
        for _ in 0..256 {
            agent.add_message(Role::User, Message::user("older context").content);
            agent.add_message(Role::Assistant, Message::user("previous response").content);
        }
        run_script(&mut agent, streaming).await.unwrap_err();
        let count = *calls.lock().unwrap();
        assert!(
            (2..=Agent::MAX_CONTEXT_LIMIT_RETRIES as usize + 1).contains(&count),
            "requests: {count}"
        );
    }
}

#[tokio::test]
async fn streaming_turn_waits_for_network_on_connect_error_and_resumes() {
    let _guard = crate::storage::lock_test_env();
    let provider_impl = ScriptedNetworkProvider::new(vec![
        MockCallScript::ConnectError(
            "Failed to send Antigravity generateContent request".to_string(),
        ),
        MockCallScript::SuccessText("recovered after offline disconnect".to_string()),
    ]);
    let calls = provider_impl.calls.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);

    let hooks = TestNetworkHooks::from_probe_sequence(vec![false, false, true]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    with_test_network_hooks(hooks, async {
        agent
            .run_once_streaming_mpsc("keep going", Vec::new(), None, tx)
            .await
            .expect("turn should recover automatically once connectivity returns");
    })
    .await;

    let mut saw_waiting_phase = false;
    let mut saw_connecting_after_wait = false;
    let mut text = String::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            ServerEvent::ConnectionPhase { phase } => {
                if crate::network_retry::parse_waiting_for_network_connection_phase(&phase)
                    .is_some()
                {
                    saw_waiting_phase = true;
                } else if saw_waiting_phase && phase == "connecting" {
                    saw_connecting_after_wait = true;
                }
            }
            ServerEvent::TextDelta { text: delta } => text.push_str(&delta),
            _ => {}
        }
    }

    assert_eq!(*calls.lock().unwrap(), 2);
    let metrics =
        crate::session_metrics::snapshot(agent.session_id(), std::time::Duration::from_secs(60))
            .unwrap();
    assert_eq!(metrics.turns, 1, "reconnecting is not a second prompt");
    assert!(
        saw_waiting_phase,
        "server must emit WaitingForNetwork ConnectionPhase while offline"
    );
    assert!(
        saw_connecting_after_wait,
        "server must emit Connecting phase when resuming after connectivity returns"
    );
    assert_eq!(text, "recovered after offline disconnect");
}

#[tokio::test]
async fn streaming_turn_rolls_back_partial_stream_and_resumes_after_disconnect() {
    let _guard = crate::storage::lock_test_env();
    let provider_impl = ScriptedNetworkProvider::new(vec![
        MockCallScript::StreamErrorAfterPartial {
            partial: "partial before drop ".to_string(),
            error: "connection reset by peer".to_string(),
        },
        MockCallScript::SuccessText("clean full answer".to_string()),
    ]);
    let calls = provider_impl.calls.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);

    let hooks = TestNetworkHooks::from_probe_sequence(vec![false, true]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    with_test_network_hooks(hooks, async {
        agent
            .run_once_streaming_mpsc("write response", Vec::new(), None, tx)
            .await
            .expect("turn should roll back partial stream and recover cleanly");
    })
    .await;

    let mut saw_rollback = false;
    let mut saw_waiting = false;
    let mut text_after_rollback = String::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            ServerEvent::RetryRollback { .. } => saw_rollback = true,
            ServerEvent::ConnectionPhase { phase }
                if crate::network_retry::parse_waiting_for_network_connection_phase(&phase)
                    .is_some() =>
            {
                saw_waiting = true;
            }
            ServerEvent::TextDelta { text } if saw_rollback => text_after_rollback.push_str(&text),
            _ => {}
        }
    }

    assert_eq!(*calls.lock().unwrap(), 2);
    assert!(
        saw_rollback,
        "partial stream must emit RetryRollback so clients wipe truncated output"
    );
    assert!(saw_waiting);
    assert_eq!(text_after_rollback, "clean full answer");
    let assistant_messages: Vec<String> = agent
        .session
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(|m| {
            m.content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect();
    assert_eq!(assistant_messages, vec!["clean full answer".to_string()]);
}

#[tokio::test]
async fn streaming_turn_recovers_from_stream_event_error_mid_turn() {
    let _guard = crate::storage::lock_test_env();
    let provider_impl = ScriptedNetworkProvider::new(vec![
        MockCallScript::StreamEventError {
            message: "client error (SendRequest): http2 error: stream error received".to_string(),
        },
        MockCallScript::SuccessText("resumed after stream event error".to_string()),
    ]);
    let calls = provider_impl.calls.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);

    let hooks = TestNetworkHooks::from_probe_sequence(vec![false, true]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    with_test_network_hooks(hooks, async {
        agent
            .run_once_streaming_mpsc("continue", Vec::new(), None, tx)
            .await
            .expect("turn should recover from network StreamEvent::Error");
    })
    .await;

    let mut text = String::new();
    while let Ok(event) = rx.try_recv() {
        if let ServerEvent::TextDelta { text: delta } = event {
            text.push_str(&delta);
        }
    }
    assert_eq!(*calls.lock().unwrap(), 2);
    assert_eq!(text, "resumed after stream event error");
}

#[tokio::test]
async fn streaming_turn_cancels_cleanly_while_waiting_for_network() {
    let _guard = crate::storage::lock_test_env();
    let provider_impl = ScriptedNetworkProvider::new(vec![MockCallScript::ConnectError(
        "dns error: temporary failure in name resolution".to_string(),
    )]);
    let calls = provider_impl.calls.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    let shutdown = agent.graceful_shutdown_signal();

    let wait_entered = Arc::new(tokio::sync::Notify::new());
    let wait_entered_for_hook = wait_entered.clone();
    let hooks = TestNetworkHooks {
        probe: Arc::new(|| false),
        wait: Arc::new(move |_| {
            let notify = wait_entered_for_hook.clone();
            Box::pin(async move {
                notify.notify_one();
                std::future::pending::<bool>().await
            })
        }),
        online_backoff: std::time::Duration::from_millis(1),
    };

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel_task = tokio::spawn(async move {
        wait_entered.notified().await;
        shutdown.fire();
    });

    with_test_network_hooks(hooks, async {
        agent
            .run_once_streaming_mpsc("cancel me", Vec::new(), None, tx)
            .await
            .expect("cancelled wait should exit cleanly with Ok(())");
    })
    .await;
    cancel_task.await.unwrap();

    assert_eq!(
        *calls.lock().unwrap(),
        1,
        "cancelled turn must not start another API call"
    );
}

#[tokio::test]
async fn streaming_turn_gives_up_after_online_retry_budget_exhausted() {
    let _guard = crate::storage::lock_test_env();
    let provider_impl = ScriptedNetworkProvider::new(vec![
        MockCallScript::ConnectError("connection refused".to_string()),
        MockCallScript::ConnectError("connection refused".to_string()),
        MockCallScript::ConnectError("connection refused".to_string()),
        MockCallScript::ConnectError("connection refused".to_string()),
    ]);
    let calls = provider_impl.calls.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);

    let hooks = TestNetworkHooks::from_probe_sequence(vec![true]);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

    let result = with_test_network_hooks(hooks, async {
        agent
            .run_once_streaming_mpsc("dead endpoint", Vec::new(), None, tx)
            .await
    })
    .await;

    assert!(result.is_err(), "exhausted online retries must return Err");
    assert_eq!(
        *calls.lock().unwrap(),
        (crate::network_retry::MAX_ONLINE_NETWORK_RETRIES + 1) as usize,
        "must try initial request + MAX_ONLINE_NETWORK_RETRIES and then stop"
    );
}

#[tokio::test]
async fn blocking_run_turn_waits_for_network_and_resumes() {
    let _guard = crate::storage::lock_test_env();
    let provider_impl = ScriptedNetworkProvider::new(vec![
        MockCallScript::ConnectError(
            "Failed to send request to Anthropic API: network is unreachable".to_string(),
        ),
        MockCallScript::SuccessText("blocking turn recovered".to_string()),
    ]);
    let calls = provider_impl.calls.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);

    let hooks = TestNetworkHooks::from_probe_sequence(vec![false, true]);
    let output = with_test_network_hooks(hooks, async {
        agent
            .run_once_capture("cli prompt")
            .await
            .expect("blocking run_turn should wait for connectivity and resume")
    })
    .await;

    assert_eq!(*calls.lock().unwrap(), 2);
    assert_eq!(output, "blocking turn recovered");
}

#[derive(Clone)]
struct LateQuotaProvider;

#[async_trait]
impl Provider for LateQuotaProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamEvent::ConnectionPhase {
                phase: jcode_message_types::ConnectionPhase::WaitingForResponse,
            }),
            Ok(StreamEvent::Error {
                message: "usage_limit_reached; resets in 1h".into(),
                retry_after_secs: Some(3600),
            }),
        ])))
    }

    fn name(&self) -> &str {
        "OpenAI"
    }
    fn oauth_account_label(&self) -> Option<String> {
        Some("late-stream-quota-test".into())
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn late_quota_stream_error_records_recovery_for_both_loops() {
    let _guard = crate::storage::lock_test_env();
    for streaming in [true, false] {
        let previous = crate::provider::record_provider_rejection_for_account_label(
            "openai",
            Some("late-stream-quota-test"),
            "usage_limit_reached",
        )
        .unwrap();
        let provider: Arc<dyn Provider> = Arc::new(LateQuotaProvider);
        let registry = Registry::new(provider.clone()).await;
        let mut agent = Agent::new(provider, registry);
        let lease = agent.claim_server_turn().unwrap();
        let pin = lease.publication_pin();
        assert!(pin.usage_recovery_cursor().is_none());
        let error = if streaming {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            agent
                .run_reserved_streaming_mpsc(&lease, "continue", Vec::new(), None, tx, None)
                .await
        } else {
            agent.add_message(
                Role::User,
                vec![ContentBlock::Text {
                    text: "continue".into(),
                    cache_control: None,
                }],
            );
            agent
                .run_turn_observed(&lease, false, None)
                .await
                .map(|_| ())
        }
        .expect_err("structured quota error must end the turn");
        assert_eq!(
            error
                .downcast_ref::<StreamError>()
                .unwrap()
                .retry_after_secs,
            Some(3600)
        );
        let cursor = pin
            .usage_recovery_cursor()
            .expect("late quota denial must reach the turn envelope");
        assert!(
            cursor.sequence > previous.sequence,
            "a real provider reply must advance the previous account denial"
        );
        assert_eq!(
            crate::provider::record_provider_rejection_for_account_label(
                "openai",
                Some("late-stream-quota-test"),
                "usage_limit_reached"
            ),
            Some(cursor)
        );
        crate::provider::models::clear_openai_provider_unavailability_for_account_label(Some(
            "late-stream-quota-test",
        ));
    }
}
