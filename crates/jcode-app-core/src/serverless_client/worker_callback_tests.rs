//! A real client, gateway, reverse worker and registry. Only the SDK is scripted.
use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{EventStream, NativeToolResult, NativeToolResultSender};
use futures::StreamExt;
use jcode_serverless::{SecretString, TenantId, auth_proxy::TenantGrantSigner};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;

#[derive(Clone)]
struct Sdk {
    transport: &'static str,
    sender: NativeToolResultSender,
    replies: Arc<Mutex<Option<mpsc::Receiver<NativeToolResult>>>>,
    calls: Arc<AtomicUsize>,
    duplicate: bool,
    write_only: bool,
}

#[async_trait::async_trait]
impl Provider for Sdk {
    fn name(&self) -> &str {
        self.transport
    }
    fn display_name(&self) -> String {
        "SDK profile".into()
    }
    fn model(&self) -> String {
        "sdk-test".into()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn handles_tools_internally(&self) -> bool {
        true
    }
    fn native_result_sender(&self) -> Option<NativeToolResultSender> {
        Some(self.sender.clone())
    }
    async fn complete(
        &self,
        _: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut rx = self
            .replies
            .lock()
            .unwrap()
            .take()
            .context("repeated SDK inference")?;
        let duplicate = self.duplicate;
        let write_only = self.write_only;
        if write_only {
            anyhow::ensure!(
                tools.len() == 1 && tools[0].name == "write",
                "unexpected callback tools"
            );
        }
        Ok(Box::pin(async_stream::try_stream! {
            yield StreamEvent::ServingRoute { model: "sdk-test".into(), auth_method: jcode_provider_core::ServingAuth::ApiKey };
            yield StreamEvent::ResolvedModel { model: "sdk-actual".into() };
            yield StreamEvent::UpstreamProvider { provider: "Compute".into() };
            // Local metadata is never relayed as a charge or a transport override.
            yield StreamEvent::MeteredCost(Some(123));
            yield StreamEvent::InputIncludesCache(false);
            yield usage(Some(15), Some(1), Some(6), None);
            yield StreamEvent::NativeToolCall {
                request_id:"one".into(), tool_name:"write".into(),
                input:serde_json::json!({"file_path":"callback.txt","content":"first"}),
            };
            let first = rx.recv().await.context("no first result")?;
            if first.request_id != "one" || first.is_error || first.result.output.is_none() {
                Err(anyhow::anyhow!("invalid write receipt: {first:?}"))?;
            }
            if duplicate {
                yield StreamEvent::NativeToolCall {
                    request_id:"one".into(),tool_name:"write".into(),
                    input:serde_json::json!({"file_path":"callback.txt","content":"second"}),
                };
            } else {
                yield StreamEvent::NativeToolCall {
                    request_id:"two".into(), tool_name:"read".into(),
                    input:serde_json::json!({"file_path":if write_only { "callback.txt" } else { "nonexistent.txt" }}),
                };
                let second = rx.recv().await.context("no second result")?;
                if second.request_id != "two" || !second.is_error || second.result.error.is_none() {
                    Err(anyhow::anyhow!("invalid error receipt: {second:?}"))?;
                }
                if write_only && !second.result.error.as_deref().is_some_and(|e| e.contains("not allowed")) {
                    Err(anyhow::anyhow!("callback did not enforce turn scope: {second:?}"))?;
                }
            }
            yield StreamEvent::TextDelta("both receipts verified".into());
            yield StreamEvent::MessageEnd { stop_reason: Some("end_turn".into()) };
            yield usage(Some(15), Some(2), Some(4), Some(0));
        }))
    }
}

fn local_provider(transport: &'static str) -> Arc<dyn Provider> {
    Arc::new(Sdk {
        transport,
        sender: mpsc::channel(1).0,
        replies: Default::default(),
        calls: Default::default(),
        duplicate: false,
        write_only: false,
    })
}

fn usage(
    input: Option<u64>,
    output: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
) -> StreamEvent {
    StreamEvent::TokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_read_input_tokens: read,
        cache_creation_input_tokens: write,
    }
}

fn end() -> StreamEvent {
    StreamEvent::MessageEnd { stop_reason: None }
}

fn stage_call(
    binding: &Binding,
    coordinator: bool,
    events: impl IntoIterator<Item = StreamEvent>,
) -> Result<InferenceObserver> {
    let (provider, observer) = bound_inference_provider(&binding.0, "bound", coordinator)?;
    let observe = observer.observe(provider.as_ref());
    for event in events {
        observe(&Ok(event));
    }
    Ok(observer)
}

#[test]
fn live_binding_keeps_only_its_original_provider_until_retirement() -> Result<()> {
    for finished in [false, true] {
        let provider = local_provider("original");
        let original = Arc::downgrade(&provider);
        let binding = Binding::new("bound", &provider, watch::channel(WorkerRoute::default()).0);
        let key = binding.0.clone();
        drop(provider);
        assert!(bound_inference_provider(&key, "other", true).is_err());
        for coordinator in [true, false] {
            let (bound, _) = bound_inference_provider(&key, "bound", coordinator)?;
            assert!(original.ptr_eq(&Arc::downgrade(&bound)));
        }
        if finished {
            assert!(binding.take_response().is_none());
        } else {
            drop(binding);
        }
        assert!(original.upgrade().is_none());
        assert!(bound_inference_provider(&key, "bound", true).is_err());
    }
    Ok(())
}

#[test]
fn final_usage_belongs_only_to_the_current_bound_root() -> Result<()> {
    let local = local_provider("callback-test");
    let binding = Binding::new("bound", &local, watch::channel(WorkerRoute::default()).0);
    let measured = |root, n| stage_call(&binding, root, [usage(None, Some(n), None, None), end()]);
    let stale = measured(true, 111)?;
    let current = measured(true, 2)?;
    // A fork and a legacy worker both lack coordinator scope.
    let fork = measured(false, 333)?;
    assert!(binding.response_usage().is_none());
    assert!(current.finish(|| true));
    assert!(fork.finish(|| true));
    stale.observe(local.as_ref())(&Ok(usage(Some(999), None, None, None)));
    assert!(stale.finish(|| true));
    assert!(bound_inference_provider(&binding.0, "other", true).is_err());
    reset_response_usage(&binding.0, "other");
    assert_eq!(
        binding.response_usage().and_then(|u| u.output_tokens),
        Some(2)
    );

    let silent = stage_call(&binding, true, [end()])?;
    assert!(binding.response_usage().is_none());
    assert!(silent.finish(|| true));
    assert!(binding.response_usage().is_none());

    assert!(measured(true, 4)?.finish(|| true));
    reset_response_usage(&binding.0, "bound");
    assert!(binding.response_usage().is_none());
    let before_handoff = measured(true, 5)?;
    reset_response_usage(&binding.0, "bound");
    assert!(before_handoff.finish(|| true));
    assert!(binding.response_usage().is_none());

    let expired = measured(true, 6)?;
    let key = binding.0.clone();
    drop(binding);
    assert!(expired.finish(|| true));
    assert!(bound_inference_provider(&key, "bound", true).is_err());
    Ok(())
}

#[test]
fn final_usage_merges_partial_corrections_with_the_bound_layout_only() -> Result<()> {
    for (transport, layout) in [
        ("openai", Some(true)),
        ("anthropic", Some(false)),
        ("private", None),
    ] {
        let local = local_provider(transport);
        let binding = Binding::new("bound", &local, watch::channel(WorkerRoute::default()).0);
        let root = stage_call(
            &binding,
            true,
            [
                usage(Some(12), None, Some(3), None),
                StreamEvent::ResolvedModel {
                    model: "claude-future".into(),
                },
                StreamEvent::InputIncludesCache(layout != Some(true)),
                usage(None, Some(2), None, None),
                end(),
                usage(Some(12), Some(4), Some(0), None),
                usage(Some(12), Some(2), Some(3), Some(1)),
                usage(Some(0), Some(0), None, None),
            ],
        )?;
        assert!(root.finish(|| true));
        assert_eq!(
            binding.response_usage(),
            Some(ResponseUsage {
                input_tokens: Some(12),
                output_tokens: Some(4),
                cache_read_input_tokens: Some(0),
                cache_creation_input_tokens: None,
                input_includes_cache: layout,
            })
        );
        assert!(
            stage_call(&binding, true, [usage(None, None, None, None), end()])?.finish(|| true)
        );
        assert!(binding.response_usage().is_none());
        let zero = stage_call(&binding, true, [usage(Some(0), Some(0), None, None), end()])?;
        assert!(zero.finish(|| true));
        let measured = binding.response_usage().context("missing measured zero")?;
        assert_eq!(
            (measured.input_tokens, measured.output_tokens),
            (Some(0), Some(0))
        );
    }
    Ok(())
}

#[test]
fn rollback_and_changed_serving_route_discard_every_earlier_counter() -> Result<()> {
    let local = local_provider("anthropic");
    let binding = Binding::new("bound", &local, watch::channel(WorkerRoute::default()).0);
    for reset in [
        StreamEvent::RetryRollback { attempt: 1, max: 2 },
        StreamEvent::ServingRoute {
            model: "gpt-future".into(),
            auth_method: jcode_provider_core::ServingAuth::ApiKey,
        },
    ] {
        let previous = usage(Some(7), Some(8), Some(9), Some(10));
        let silent = stage_call(&binding, true, [previous.clone(), reset.clone(), end()])?;
        assert!(silent.finish(|| true));
        assert!(binding.response_usage().is_none());
        let partial = stage_call(
            &binding,
            true,
            [previous, reset, usage(None, None, None, Some(0)), end()],
        )?;
        assert!(partial.finish(|| true));
        assert_eq!(
            binding.response_usage(),
            Some(ResponseUsage {
                cache_creation_input_tokens: Some(0),
                input_includes_cache: Some(false),
                ..Default::default()
            })
        );
    }
    Ok(())
}

#[test]
fn incomplete_failed_or_cancelled_calls_never_commit_usage() -> Result<()> {
    let local = local_provider("openai");
    let binding = Binding::new("bound", &local, watch::channel(WorkerRoute::default()).0);
    let count = || usage(Some(1), None, None, None);
    let completed = || stage_call(&binding, true, [count(), end()]);
    drop(completed()?);
    assert!(binding.response_usage().is_none());
    assert!(!completed()?.finish(|| false));
    assert!(binding.response_usage().is_none());
    assert!(stage_call(&binding, true, [count()])?.finish(|| true));
    assert!(binding.response_usage().is_none());
    for error in [
        Ok(StreamEvent::MessageEnd {
            stop_reason: Some("cancelled".into()),
        }),
        Ok(StreamEvent::Error {
            message: "failed".into(),
            retry_after_secs: None,
        }),
        Err(anyhow::anyhow!("stream failed")),
    ] {
        let root = completed()?;
        root.observe(local.as_ref())(&error);
        assert!(root.finish(|| true));
        assert!(binding.response_usage().is_none());
    }
    Ok(())
}

fn bound_worker(local: &Arc<dyn Provider>) -> ServerlessGatewayProvider {
    let provider = ServerlessGatewayProvider {
        inference: Some(Local::Dedicated(local.clone())),
        gateway_url: String::new(),
        grant: String::new(),
        grant_lifecycle: None,
        selection: Mutex::new(exact_route::Selection::new("worker".into())),
        execution: exec_worker::ExecutionWorker::new(Default::default()),
        serving: Default::default(),
        interrupts: Default::default(),
    };
    provider.set_session_id("bound");
    provider
}

#[tokio::test]
async fn worker_receipts_follow_only_the_current_root_and_survive_delayed_rollback() -> Result<()> {
    use jcode_provider_core::ServingAuth::ApiKey;
    use live_relay::RelayItem::Event;
    let local = local_provider("openai");
    let provider = bound_worker(&local);
    let route = || StreamEvent::ServingRoute {
        model: "gpt-5.4".into(),
        auth_method: ApiKey,
    };
    for receipts in [
        vec![],
        vec![Some(0)],
        vec![Some(17)],
        vec![None],
        vec![Some(1), Some(1)],
        vec![None, Some(2), Some(3)],
    ] {
        let (tx, rx) = mpsc::channel(8);
        let (mut stream, routes, measured) = live_relay::worker_stream(&provider, rx);
        let binding = Binding::new("bound", &local, routes);
        let stale = stage_call(
            &binding,
            true,
            [
                route(),
                usage(Some(100), Some(10), None, None),
                StreamEvent::MeteredCost(Some(88)),
                end(),
            ],
        )?;
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::ServingRoute { .. }
        ));
        let rollback = StreamEvent::RetryRollback { attempt: 1, max: 2 };
        let root = stage_call(
            &binding,
            true,
            [
                route(),
                StreamEvent::MeteredCost(Some(77)),
                rollback.clone(),
                route(),
                usage(Some(200), Some(20), None, None),
                end(),
            ]
            .into_iter()
            .chain(receipts.iter().copied().map(StreamEvent::MeteredCost)),
        )?;
        assert!(root.finish(|| true));
        assert!(stale.finish(|| true));
        assert!(
            stage_call(
                &binding,
                false,
                [
                    StreamEvent::MeteredCost(Some(44)),
                    usage(Some(9), Some(9), None, None),
                    end()
                ]
            )?
            .finish(|| true)
        );
        // The watch wins before a delayed gateway rollback. Finish also closes
        // the watch sender. Replaying the latest route must not require a wake.
        tx.try_send(Event(Ok(rollback))).unwrap();
        tx.try_send(Event(Ok(StreamEvent::MeteredCost(Some(999)))))
            .unwrap();
        let key = binding.0.clone();
        live_relay::finish(
            &tx,
            handoff::FinishedTurn {
                response: String::new(),
                served_account: Some("openai-api".into()),
                served_model: Some("gpt-stale".into()),
                session_api_cost: None,
                response_usage: Some(ResponseUsage {
                    input_tokens: Some(999),
                    ..Default::default()
                }),
            },
            "worker",
            &Default::default(),
            Some((binding, measured)),
        )
        .await;
        drop(tx);
        assert!(bound_inference_provider(&key, "bound", true).is_err());
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::ServingRoute { .. }
        ));
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::RetryRollback { .. }
        ));
        assert_eq!(provider.serving_auth_method(), None);
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::ServingRoute { .. }
        ));
        for expected in receipts.into_iter().take(2) {
            assert!(
                matches!(stream.next().await.unwrap()?, StreamEvent::MeteredCost(value) if value == expected)
            );
        }
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::InputIncludesCache(true)
        ));
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::TokenUsage {
                input_tokens: Some(200),
                output_tokens: Some(20),
                ..
            }
        ));
        assert!(matches!(
            stream.next().await.unwrap()?,
            StreamEvent::MessageEnd { .. }
        ));
        assert!(stream.next().await.is_none());
        assert_eq!(provider.serving_model().as_deref(), Some("gpt-5.4"));
        assert_eq!(provider.serving_auth_method(), Some(ApiKey));
    }
    Ok(())
}

#[tokio::test]
async fn worker_new_model_less_root_cannot_inherit_or_revive_old_route() -> Result<()> {
    let local = local_provider("openai");
    let provider = bound_worker(&local);
    let (tx, rx) = mpsc::channel(3);
    let (mut stream, routes, measured) = live_relay::worker_stream(&provider, rx);
    let binding = Binding::new("bound", &local, routes);
    let previous = stage_call(
        &binding,
        true,
        [
            StreamEvent::ServingRoute {
                model: "gpt-old".into(),
                auth_method: jcode_provider_core::ServingAuth::ApiKey,
            },
            usage(Some(1), Some(2), None, None),
            StreamEvent::MeteredCost(Some(98)),
            end(),
        ],
    )?;
    assert!(matches!(
        stream.next().await.unwrap()?,
        StreamEvent::ServingRoute { .. }
    ));
    assert!(
        stage_call(
            &binding,
            true,
            [usage(Some(200), Some(20), None, None), end()]
        )?
        .finish(|| true)
    );
    previous.observe(local.as_ref())(&Ok(StreamEvent::ResolvedModel {
        model: "old-late".into(),
    }));
    assert!(previous.finish(|| true));
    live_relay::finish(
        &tx,
        handoff::FinishedTurn {
            response: String::new(),
            served_account: None,
            served_model: None,
            response_usage: None,
            session_api_cost: None,
        },
        "worker",
        &Default::default(),
        Some((binding, measured)),
    )
    .await;
    drop(tx);
    assert!(matches!(
        stream.next().await.unwrap()?,
        StreamEvent::InputIncludesCache(true)
    ));
    assert_eq!(provider.serving_model(), None);
    assert_eq!(provider.serving_auth_method(), None);
    assert!(matches!(
        stream.next().await.unwrap()?,
        StreamEvent::TokenUsage {
            input_tokens: Some(200),
            output_tokens: Some(20),
            ..
        }
    ));
    assert!(matches!(
        stream.next().await.unwrap()?,
        StreamEvent::MessageEnd { .. }
    ));
    assert!(stream.next().await.is_none());
    Ok(())
}

#[tokio::test]
async fn delegated_model_requires_a_current_local_coordinator_observation() -> Result<()> {
    let local = local_provider("callback-test");
    let provider = bound_worker(&local);
    let (gateway, rx) = mpsc::channel(5);
    let (mut stream, models, _) = live_relay::worker_stream(&provider, rx);
    let binding = Binding::new("bound", &local, models);
    assert!(bound_inference_provider(&binding.0, "other", true).is_err());
    let (_, old) = bound_inference_provider(&binding.0, "bound", true)?;
    let (_, root) = bound_inference_provider(&binding.0, "bound", true)?;
    let (_, fork) = bound_inference_provider(&binding.0, "bound", false)?;
    let old = old.observe(local.as_ref());
    let root = root.observe(local.as_ref());
    let fork = fork.observe(local.as_ref());
    let model = |id: &str| Ok(StreamEvent::ResolvedModel { model: id.into() });
    root(&model("sdk-real"));
    old(&model("superseded"));
    fork(&model("child"));
    root(&model("https://invalid"));
    drop(binding);
    root(&model("expired"));
    for event in live_relay::identity_events(Some("openai:fake".into()), Some("gpt-fake".into()))
        .chain([
            StreamEvent::InputIncludesCache(true),
            usage(Some(99), Some(88), None, None),
            StreamEvent::MeteredCost(Some(123)),
        ])
    {
        gateway
            .try_send(live_relay::RelayItem::Event(Ok(event)))
            .unwrap();
    }
    drop(gateway);
    assert_eq!(provider.serving_model(), None);
    assert!(
        matches!(stream.next().await.unwrap()?, StreamEvent::ResolvedModel { model } if model == "sdk-real")
    );
    assert!(stream.next().await.is_none());
    assert_eq!(provider.serving_model().as_deref(), Some("sdk-real"));
    assert_eq!(provider.serving_account_key(), None);

    let (mut stale, late, _) = live_relay::worker_stream(&provider, mpsc::channel(1).1);
    late.send(WorkerRoute {
        resolved: Some("previous-call".into()),
        ..Default::default()
    })
    .unwrap();
    let (mut current, local, _) = live_relay::worker_stream(&provider, mpsc::channel(1).1);
    assert!(stale.next().await.is_none());
    local
        .send(WorkerRoute {
            resolved: Some("previous-workspace".into()),
            ..Default::default()
        })
        .unwrap();
    provider.set_working_dir(std::path::Path::new("elsewhere"));
    assert!(current.next().await.is_none());
    assert_eq!(provider.serving_model(), None);
    Ok(())
}

#[tokio::test]
async fn two_worker_rpcs_settle_once_at_provider_and_mirror_only_final_receipt() -> Result<()> {
    use crate::provider_activity::{self, UsageDestination};
    use crate::{
        agent::Agent,
        message::Role,
        protocol::{ServerEvent, UsagePricingStatus},
        tool::Registry,
    };
    const SOURCE: &str = "openai:api-key";
    const MODEL: &str = "gpt-5.4";

    #[derive(Clone, Default)]
    struct TwoRounds(Arc<AtomicUsize>);
    #[async_trait::async_trait]
    impl Provider for TwoRounds {
        fn name(&self) -> &str {
            "openai"
        }
        fn model(&self) -> String {
            MODEL.into()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<EventStream> {
            let round = self.0.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(round <= 1, "unexpected provider call");
            let input = Some(if round == 0 { 100 } else { 200 });
            let output = Some(if round == 0 { 10 } else { 20 });
            let mut events = if round == 0 {
                vec![
                    StreamEvent::ServingRoute {
                        model: "gpt-first".into(),
                        auth_method: jcode_provider_core::ServingAuth::ApiKey,
                    },
                    StreamEvent::ToolUseStart {
                        id: "tool-1".into(),
                        name: "read".into(),
                    },
                    StreamEvent::ToolInputDelta(r#"{"file_path":"probe.txt"}"#.into()),
                    StreamEvent::ToolUseEnd,
                ]
            } else {
                vec![StreamEvent::TextDelta("read complete".into())]
            };
            // Use the actual provider-owned write, including a late receipt.
            let receipt = UsageDestination::ApiKey(SOURCE.into())
                .record(
                    MODEL,
                    None,
                    provider_activity::ResponseUsage {
                        input,
                        output,
                        ..Default::default()
                    },
                )
                .await
                .context("missing provider receipt")?;
            events.extend([
                usage(input, output, None, None),
                StreamEvent::MessageEnd {
                    stop_reason: Some(if round == 0 { "tool_use" } else { "end_turn" }.into()),
                },
                receipt,
            ]);
            Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
        }
    }

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("probe.txt"), "ok")?;
    let signer = TenantGrantSigner::new(SecretString::new("worker-usage-test-signing-key"));
    let tenant = TenantId::remote("worker-usage-test")?;
    let grant = signer.issue(&tenant, "worker", 60);
    let gateway = crate::serverless_runtime::start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(|_, _| anyhow::bail!("unexpected hosted inference")),
    )
    .await?;
    let local = TwoRounds::default();
    let provider = Arc::new(ServerlessGatewayProvider {
        inference: Some(Local::Dedicated(Arc::new(local.clone()))),
        gateway_url: format!("http://{}", gateway.addr()),
        grant: grant.expose().to_owned(),
        grant_lifecycle: None,
        selection: Mutex::new(exact_route::Selection::new("worker".into())),
        execution: exec_worker::ExecutionWorker::new(directory.path().to_owned()),
        serving: Default::default(),
        interrupts: Default::default(),
    });
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    agent.add_message(Role::User, Message::user("read probe.txt").content);
    let session = agent.session_id().to_owned();
    let lease = agent.claim_server_turn()?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::time::timeout(
        Duration::from_secs(20),
        agent.continue_turn_after_failover(&lease, None, tx),
    )
    .await??;
    assert_eq!(local.0.load(Ordering::SeqCst), 2);
    let mut reports = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let ServerEvent::TokenUsage {
            response_only,
            input,
            output,
            pricing,
            ..
        } = event
        {
            reports.push((response_only, input, output, pricing));
        }
    }
    assert_eq!(
        reports,
        [(
            true,
            200,
            20,
            Some(UsagePricingStatus::Metered { nanos: 800_000 })
        )]
    );
    let stored = crate::session::Session::load(&session)?;
    let receipt = stored
        .messages
        .last()
        .and_then(|m| m.token_usage.as_ref())
        .context("missing local receipt")?;
    assert!(receipt.response_only && !receipt.partial);
    assert_eq!(receipt.response_cost_nanos(), Some(800_000));
    let totals = stored.token_usage_totals();
    assert!(totals.partial);
    assert_eq!(totals.complete_cost_nanos(), None);
    assert_eq!(totals.prompt_tokens(), None);
    assert_eq!(totals.observed_prompt_tokens(), Some(200));
    assert!(
        agent
            .get_history()
            .iter()
            .all(|row| row.response_stats.is_none())
    );
    assert_eq!(provider.serving_model(), None);
    assert_eq!(provider.serving_auth_method(), None);
    let spend = provider_activity::spend_snapshot(SOURCE).context("missing provider ledger")?;
    assert!((spend.all_time_usd - 0.0012).abs() < 1e-12, "{spend:?}");
    assert_eq!(spend.all_time_unpriced_requests, 0);
    assert!(provider_activity::spend_snapshot("serverless").is_none());
    crate::tool::remote_exec::unregister_session_worker(
        &crate::serverless_runtime::scoped_session_id(&tenant, &session),
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn reverse_worker_delivers_both_result_kinds_and_rejects_duplicate_callbacks() -> Result<()> {
    check_callbacks(
        &[(false, false), (true, false), (false, true)],
        false,
        false,
    )
    .await
}

#[tokio::test]
async fn tool_scope_applies_to_reverse_worker_callbacks() -> Result<()> {
    check_callbacks(&[(false, false)], true, false).await
}

#[path = "worker_callback_tests/fault.rs"]
mod fault;

#[tokio::test]
async fn inference_rejoins_after_callback_receipt_is_lost_without_repeating_sdk_or_write()
-> Result<()> {
    check_callbacks(&[(false, false)], false, true).await
}

async fn check_callbacks(cases: &[(bool, bool)], write_only: bool, disconnect: bool) -> Result<()> {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", sandbox.root());
    let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", sandbox.root().join("callback.sock"));
    let _test = jcode_env::EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    let storage = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("callback-test-signing-key"));
    let tenant = TenantId::remote("callback-test")?;
    let grant = signer.issue(&tenant, "worker", 60);
    let gateway = crate::serverless_runtime::start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(|_, _| anyhow::bail!("a worker inference cannot use a host provider")),
    )
    .await?;
    for &(duplicate, temporary) in cases {
        let directory = tempfile::tempdir()?;
        let session = format!("callback-{duplicate}-{temporary}-{write_only}");
        let _policy = write_only.then(|| {
            crate::tool::register_session_tool_policy(
                &session,
                Some(["write".into()].into()),
                Default::default(),
            )
        });
        let (sender, rx) = mpsc::channel(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let sdk = Sdk {
            transport: "openai",
            sender,
            replies: Arc::new(Mutex::new(Some(rx))),
            calls: calls.clone(),
            duplicate,
            write_only,
        };
        let cut = if disconnect {
            Some(fault::Cut::start(gateway.addr()).await?)
        } else {
            None
        };
        let provider = ServerlessGatewayProvider {
            inference: Some(Local::Dedicated(Arc::new(sdk))),
            gateway_url: cut
                .as_ref()
                .map(|c| c.url.clone())
                .unwrap_or_else(|| format!("http://{}", gateway.addr())),
            grant: grant.expose().to_owned(),
            grant_lifecycle: None,
            selection: Mutex::new(exact_route::Selection::new("worker".into())),
            execution: exec_worker::ExecutionWorker::new(directory.path().to_owned()),
            serving: Default::default(),
            interrupts: Default::default(),
        };
        provider.set_session_id(&session);
        assert_eq!(provider.serving_provider().as_deref(), Some("SDK profile"));
        assert_eq!(provider.serving_model(), None);
        assert_eq!(provider.model(), "sdk-test");
        let original = Arc::downgrade(provider.dedicated().unwrap());
        let mut owner = Some(provider);
        let mut observed = Vec::new();
        let mut measurements = Vec::new();
        let mut upstream = None;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let mut stream = owner
                .as_ref()
                .unwrap()
                .complete(&[Message::user("write once")], &[], "", None)
                .await?;
            // complete() returns an owned stream before the worker attaches.
            // A short-lived wrapper must not revoke the still-live turn.
            if temporary {
                drop(owner.take());
            }
            let mut text = String::new();
            while let Some(event) = stream.next().await {
                match event? {
                    StreamEvent::UpstreamProvider { provider } => upstream = Some(provider),
                    StreamEvent::ResolvedModel { model } => {
                        if let Some(provider) = &owner {
                            assert_eq!(provider.serving_model().as_ref(), Some(&model));
                            assert_eq!(
                                provider.serving_auth_method(),
                                Some(jcode_provider_core::ServingAuth::ApiKey)
                            );
                        }
                        observed.push(model);
                    }
                    StreamEvent::TextDelta(delta) => text.push_str(&delta),
                    StreamEvent::InputIncludesCache(inclusive) => {
                        assert!(inclusive);
                        measurements.push("layout");
                    }
                    StreamEvent::TokenUsage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    } => {
                        assert_eq!((input_tokens, output_tokens), (Some(15), Some(2)));
                        assert_eq!(
                            (cache_read_input_tokens, cache_creation_input_tokens),
                            (Some(4), Some(0))
                        );
                        measurements.push("usage");
                    }
                    StreamEvent::MeteredCost(nanos) => {
                        assert_eq!(nanos, Some(123));
                        assert!(serde_json::to_vec(&StreamEvent::MeteredCost(nanos)).is_err());
                        measurements.push("local receipt");
                    }
                    StreamEvent::MessageEnd { .. } => measurements.push("end"),
                    StreamEvent::Error { message, .. } => anyhow::bail!(message),
                    StreamEvent::NativeToolCall { .. } => {
                        anyhow::bail!("callback leaked to the client loop")
                    }
                    _ => {}
                }
            }
            Ok::<_, anyhow::Error>(text)
        })
        .await?;
        if duplicate {
            assert!(measurements.is_empty(), "{measurements:?}");
            let error = format!("{:#}", result.unwrap_err());
            assert!(
                crate::network_retry::hosted_turn_stop(&error).is_some(),
                "{error}"
            );
        } else {
            assert_eq!(result?, "both receipts verified");
            assert_eq!(measurements, ["local receipt", "layout", "usage", "end"]);
            assert_eq!(observed, ["sdk-actual"]);
            assert_eq!(upstream.as_deref(), Some("Compute"));
            if let Some(provider) = &owner {
                assert_eq!(provider.fork().serving_auth_method(), None);
                assert_eq!(provider.serving_model().as_deref(), Some("sdk-actual"));
                assert_eq!(provider.model(), "sdk-test");
                assert_eq!(provider.fork().serving_model(), None);
            }
        }
        if let Some(cut) = cut {
            let ledger = std::fs::read(
                storage
                    .path()
                    .join(format!("tenants/callback-test/inference/{session}.json")),
            )?;
            let saved: serde_json::Value = serde_json::from_slice(&ledger)?;
            assert_eq!(saved["dispatched"], 1);
            assert_eq!(saved["finished"], 1);
            assert_eq!(saved["reattachments"], 1);
            assert_eq!(saved["interrupted"], 0);
            assert_eq!(saved["pending"], serde_json::json!({}));
            assert!(!String::from_utf8(ledger)?.contains("callback.txt"));
            assert_eq!(
                cut.answers.load(Ordering::SeqCst),
                2,
                "original and one reattached answer"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read_to_string(directory.path().join("callback.txt"))?,
            "first"
        );
        drop(owner);
        assert!(original.upgrade().is_none());
        crate::tool::remote_exec::unregister_session_worker(
            &crate::serverless_runtime::scoped_session_id(&tenant, &session),
        )
        .await;
    }
    Ok(())
}
