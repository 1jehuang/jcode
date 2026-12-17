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
    sender: NativeToolResultSender,
    replies: Arc<Mutex<Option<mpsc::Receiver<NativeToolResult>>>>,
    calls: Arc<AtomicUsize>,
    duplicate: bool,
}

#[async_trait::async_trait]
impl Provider for Sdk {
    fn name(&self) -> &str {
        "callback-test"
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
        _: &[ToolDefinition],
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
        Ok(Box::pin(async_stream::try_stream! {
            yield StreamEvent::ServingRoute { model: "sdk-test".into(), auth_method: jcode_provider_core::ServingAuth::ApiKey };
            yield StreamEvent::ResolvedModel { model: "sdk-actual".into() };
            yield StreamEvent::UpstreamProvider { provider: "Compute".into() };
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
                    input:serde_json::json!({"file_path":"nonexistent.txt"}),
                };
                let second = rx.recv().await.context("no second result")?;
                if second.request_id != "two" || !second.is_error || second.result.error.is_none() {
                    Err(anyhow::anyhow!("invalid error receipt: {second:?}"))?;
                }
            }
            yield StreamEvent::TextDelta("both receipts verified".into());
            yield StreamEvent::MessageEnd { stop_reason: Some("end_turn".into()) };
        }))
    }
}

#[tokio::test]
async fn delegated_model_requires_a_current_local_coordinator_observation() -> Result<()> {
    let local: Arc<dyn Provider> = Arc::new(Sdk {
        sender: mpsc::channel(1).0,
        replies: Default::default(),
        calls: Default::default(),
        duplicate: false,
    });
    let provider = ServerlessGatewayProvider {
        inference: Some(local.clone()),
        gateway_url: String::new(),
        grant: String::new(),
        grant_lifecycle: None,
        selection: Mutex::new(exact_route::Selection::new("worker".into())),
        execution: exec_worker::ExecutionWorker::new(Default::default()),
        serving: Default::default(),
        interrupts: Default::default(),
    };
    provider.set_session_id("bound");
    let (gateway, rx) = mpsc::channel(2);
    let (mut stream, models) = live_relay::worker_stream(&provider, rx);
    let binding = Binding::new("bound", &local, models);
    assert!(bound_inference_provider(&binding.0, "other", true).is_err());
    let (_, old) = bound_inference_provider(&binding.0, "bound", true)?;
    let (_, root) = bound_inference_provider(&binding.0, "bound", true)?;
    let (_, fork) = bound_inference_provider(&binding.0, "bound", false)?;
    let model = |id: &str| Ok(StreamEvent::ResolvedModel { model: id.into() });
    root(&model("sdk-real"));
    old(&model("superseded"));
    fork(&model("child"));
    root(&model("https://invalid"));
    drop(binding);
    root(&model("expired"));
    for event in live_relay::identity_events(Some("openai:fake".into()), Some("gpt-fake".into())) {
        gateway.try_send(Ok(event)).unwrap();
    }
    drop(gateway);
    assert_eq!(provider.serving_model(), None);
    assert!(
        matches!(stream.next().await.unwrap()?, StreamEvent::ResolvedModel { model } if model == "sdk-real")
    );
    assert!(stream.next().await.is_none());
    assert_eq!(provider.serving_model().as_deref(), Some("sdk-real"));
    assert_eq!(provider.serving_account_key(), None);

    let (mut stale, late) = live_relay::worker_stream(&provider, mpsc::channel(1).1);
    late.send(WorkerRoute {
        resolved: Some("previous-call".into()),
        ..Default::default()
    })
    .unwrap();
    let (mut current, local) = live_relay::worker_stream(&provider, mpsc::channel(1).1);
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
async fn reverse_worker_delivers_both_result_kinds_and_rejects_duplicate_callbacks() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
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
    for duplicate in [false, true] {
        let directory = tempfile::tempdir()?;
        let session = format!("callback-{duplicate}");
        let (sender, rx) = mpsc::channel(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let sdk = Sdk {
            sender,
            replies: Arc::new(Mutex::new(Some(rx))),
            calls: calls.clone(),
            duplicate,
        };
        let provider = ServerlessGatewayProvider {
            inference: Some(Arc::new(sdk)),
            gateway_url: format!("http://{}", gateway.addr()),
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
        let mut observed = Vec::new();
        let mut upstream = None;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let mut stream = provider
                .complete(&[Message::user("write once")], &[], "", None)
                .await?;
            let mut text = String::new();
            while let Some(event) = stream.next().await {
                match event? {
                    StreamEvent::UpstreamProvider { provider } => upstream = Some(provider),
                    StreamEvent::ResolvedModel { model } => {
                        assert_eq!(provider.serving_model().as_ref(), Some(&model));
                        assert_eq!(
                            provider.serving_auth_method(),
                            Some(jcode_provider_core::ServingAuth::ApiKey)
                        );
                        observed.push(model);
                    }
                    StreamEvent::TextDelta(delta) => text.push_str(&delta),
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
            let error = format!("{:#}", result.unwrap_err());
            assert!(
                crate::network_retry::hosted_turn_stop(&error).is_some(),
                "{error}"
            );
        } else {
            assert_eq!(result?, "both receipts verified");
            assert_eq!(observed, ["sdk-actual"]);
            assert_eq!(upstream.as_deref(), Some("Compute"));
            assert_eq!(provider.fork().serving_auth_method(), None);
            assert_eq!(provider.serving_model().as_deref(), Some("sdk-actual"));
            assert_eq!(provider.model(), "sdk-test");
            assert_eq!(provider.fork().serving_model(), None);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read_to_string(directory.path().join("callback.txt"))?,
            "first"
        );
        drop(provider);
        crate::tool::remote_exec::unregister_session_worker(
            &crate::serverless_runtime::scoped_session_id(&tenant, &session),
        )
        .await;
    }
    Ok(())
}
