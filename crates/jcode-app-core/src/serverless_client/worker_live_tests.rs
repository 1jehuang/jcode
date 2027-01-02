//! The model is scripted. The gateway, worker dispatch, SSE stream, client and
//! submitting daemon's transient todo mirror are real.
use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{EventStream, Provider};
use futures::StreamExt;

#[cfg(unix)]
#[path = "worker_live_tests/background_receipts.rs"]
mod background_receipts;

#[path = "worker_live_tests/jarvis.rs"]
mod jarvis;

#[path = "worker_live_tests/tool_images.rs"]
mod tool_images;

#[path = "worker_live_tests/tool_scope.rs"]
mod tool_scope;

struct LaneProvider {
    child: bool,
    release: tokio::sync::watch::Receiver<u8>,
}

#[async_trait::async_trait]
impl Provider for LaneProvider {
    fn name(&self) -> &str {
        "lane-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            child: true,
            release: self.release.clone(),
        })
    }

    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let child = self.child;
        let mut release = self.release.clone();
        Ok(Box::pin(async_stream::try_stream! {
            if child {
                yield StreamEvent::ThinkingDelta("private worker text".into());
                yield StreamEvent::TokenUsage {
                    input_tokens: Some(1200), output_tokens: Some(42),
                    cache_read_input_tokens: None, cache_creation_input_tokens: None,
                };
            }
            let required = if child { 1 } else { 2 };
            release.wait_for(|stage| *stage >= required).await.map(drop)?;
            yield StreamEvent::TextDelta(if child { "finished" } else { "coordinator" }.into());
            yield StreamEvent::MessageEnd { stop_reason: Some("end_turn".into()) };
        }))
    }
}

async fn live_worker(
    session: &str,
    storage: &std::path::Path,
    workspace: &std::path::Path,
    model: Arc<dyn Provider>,
) -> Result<(ServerlessGateway, Arc<dyn Provider>, String)> {
    let signer = TenantGrantSigner::new(SecretString::new("worker-test"));
    let tenant = TenantId::remote("worker-test")?;
    let grant = signer.issue(&tenant, "anthropic", 60);
    let scoped = crate::serverless_runtime::scoped_session_id(&tenant, session);
    let gateway = crate::serverless_runtime::start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |_, _| Ok(model.clone())),
    )
    .await?;
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", gateway.addr()),
        grant: grant.expose().to_owned(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        execution: exec_worker::ExecutionWorker::new(workspace.to_owned()),
        serving: Default::default(),
        interrupts: Default::default(),
    };
    provider.set_session_id(session);
    Ok((gateway, Arc::new(provider), scoped))
}

// The connection identity is a single display event, not model output.
// Check it explicitly rather than ignoring arbitrary status or worker frames.
async fn expect_runtime(stream: &mut EventStream) -> Result<()> {
    let event = tokio::time::timeout(Duration::from_secs(15), stream.next())
        .await?
        .context("missing runtime identity")??;
    assert!(
        matches!(event, StreamEvent::StatusDetail { ref detail }
        if detail.starts_with(&format!("Cloud v{} (", jcode_build_meta::semver()))
            && detail.ends_with(" · protocol v2")),
        "unexpected first event: {event:?}"
    );
    Ok(())
}

#[tokio::test]
async fn execution_machine_follows_selected_worker_during_a_quiet_turn() -> Result<()> {
    use crate::tool::remote_exec;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let (release, rx) = tokio::sync::watch::channel(0);
    let model = Arc::new(LaneProvider {
        child: false,
        release: rx,
    });
    let (_gateway, provider, scoped) =
        live_worker("live-executor", storage.path(), workspace.path(), model).await?;
    let mut peers = Vec::new();
    for name in ["desk", "jcode-cloud"] {
        let (socket, peer) = tokio::io::duplex(512);
        let (read, write) = tokio::io::split(socket);
        let _disconnect = remote_exec::attach_named_session_worker_stream(
            &scoped,
            Some(name.into()),
            None,
            read,
            write,
            None,
        )
        .await;
        peers.push(peer);
    }
    let mut stream = provider
        .complete(&[Message::user("start")], &[], "", None)
        .await?;
    expect_runtime(&mut stream).await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        for expected in [Some("desk"), Some("jcode-cloud"), None] {
            while provider.execution_machine().as_deref() != expected {
                tokio::select! {
                    event = stream.next() => panic!("executor is not model output: {event:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
            assert!(provider.fork().execution_machine().is_none());
            match expected {
                Some("desk") => {
                    remote_exec::switch_env(&scoped, "jcode-cloud").await?;
                }
                Some(_) => drop(peers.pop()),
                None => {
                    release.send_replace(2);
                }
            };
        }
        while let Some(event) = stream.next().await {
            event?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}

#[tokio::test]
async fn a_reconnected_native_device_updates_only_previously_visited_rows() -> Result<()> {
    use crate::tool::remote_exec;
    use jcode_provider_core::ExecutionEnvironmentState::{Idle, Offline};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let (release, rx) = tokio::sync::watch::channel(0);
    let model = Arc::new(LaneProvider {
        child: false,
        release: rx,
    });
    let session = "live-activity";
    let (_gateway, provider, scoped) =
        live_worker(session, storage.path(), workspace.path(), model).await?;
    let attach = async |name: &str| {
        let (socket, peer) = tokio::io::duplex(512);
        let (read, write) = tokio::io::split(socket);
        let _disconnect = remote_exec::attach_named_session_worker_stream(
            &scoped,
            Some(name.into()),
            None,
            read,
            write,
            None,
        )
        .await;
        peer
    };
    let desk = attach("desk").await;
    let _unvisited = attach("spare").await;
    let mut stream = provider
        .complete(&[Message::user("start")], &[], "", None)
        .await?;
    expect_runtime(&mut stream).await?;
    let rows = || provider.execution_environments(session);
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut first = Some(desk);
        let mut replacement = None;
        for state in [None, Some(Idle), Some(Offline), Some(Idle)] {
            while !rows().is_some_and(|rows| match state {
                None => rows.is_empty(),
                Some(expected) => {
                    rows.len() == 1 && rows[0].name == "desk" && rows[0].state == expected
                }
            }) {
                tokio::select! {
                    event = stream.next() => panic!("unexpected model output: {event:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
            match state {
                None => {
                    remote_exec::switch_env(&scoped, "desk").await?;
                }
                Some(Idle) => drop(first.take()),
                Some(Offline) => replacement = Some(attach("desk").await),
                _ => unreachable!(),
            }
        }
        assert!(replacement.is_some());
        release.send_replace(2);
        while let Some(event) = stream.next().await {
            event?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .with_context(|| format!("unexpected execution activity: {:?}", rows()))??;
    remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}

#[tokio::test]
async fn video_preview_crosses_the_live_stream_before_any_model_output() -> Result<()> {
    use crate::message::video::{PREVIEW, PREVIEW_OMITTED};

    #[derive(Clone, Default)]
    struct PreviewProvider(Arc<tokio::sync::Notify>);

    #[async_trait::async_trait]
    impl Provider for PreviewProvider {
        fn name(&self) -> &str {
            "preview-test"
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
            let release = self.0.clone();
            Ok(Box::pin(async_stream::try_stream! {
                for detail in ["private diagnostic", PREVIEW] {
                    yield StreamEvent::StatusDetail { detail: detail.into() };
                }
                // Force a notice-only progress frame, not a piggyback on the answer.
                release.notified().await;
                for detail in [PREVIEW, PREVIEW_OMITTED, PREVIEW_OMITTED] {
                    yield StreamEvent::StatusDetail { detail: detail.into() };
                }
                yield StreamEvent::TextDelta("purple, yellow, blue".into());
                yield StreamEvent::MessageEnd { stop_reason: Some("end_turn".into()) };
            }))
        }
    }

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let model = Arc::new(PreviewProvider::default());
    let (_gateway, provider, scoped) = live_worker(
        "live-preview",
        storage.path(),
        workspace.path(),
        model.clone(),
    )
    .await?;
    let mut stream = provider
        .complete(&[Message::user("colors?")], &[], "", None)
        .await?;
    expect_runtime(&mut stream).await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        let first = stream.next().await.context("missing preview notice")??;
        assert!(matches!(first, StreamEvent::StatusDetail { detail } if detail == PREVIEW));
        model.0.notify_one();
        let omitted = stream.next().await.context("missing omission notice")??;
        assert!(
            matches!(omitted, StreamEvent::StatusDetail { detail } if detail == PREVIEW_OMITTED)
        );
        let mut answer = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta(text) => answer.push_str(&text),
                StreamEvent::StatusDetail { .. } => panic!("duplicate or private notice"),
                _ => {}
            }
        }
        assert_eq!(answer, "purple, yellow, blue");
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}

#[tokio::test]
async fn gateway_lane_status_reaches_relay_during_a_quiet_coordinator_turn() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let session = "live-worker";
    let (release, rx) = tokio::sync::watch::channel(0);
    let model = Arc::new(LaneProvider {
        child: false,
        release: rx,
    });
    let (_gateway, provider, scoped) =
        live_worker(session, storage.path(), workspace.path(), model).await?;
    crate::todo::save_todos(
        &scoped,
        &[crate::todo::TodoItem {
            id: "task".into(),
            content: "Read files".into(),
            priority: "high".into(),
            status: "pending".into(),
            group: Some("checks".into()),
            stage: Some(1),
            lane_owner: Some("worker".into()),
            ..Default::default()
        }],
    )?;
    let mut stream = provider
        .complete(&[Message::user("start")], &[], "", None)
        .await?;
    expect_runtime(&mut stream).await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let workers = crate::serverless_todos::workers(session);
            if let Some((id, live)) = workers.live.first_key_value()
                && live.phase == "thinking"
                && live.elapsed_ms >= 1000
            {
                assert_eq!(workers.statuses[id], "running");
                assert_eq!(live.input_tokens, Some(1200));
                assert_eq!(live.output_tokens, Some(42));
                assert_eq!(
                    crate::todo::load_todos(session)?[0].assigned_to.as_ref(),
                    Some(id)
                );
                break;
            }
            tokio::select! {
                Some(event) = stream.next() => panic!("unexpected coordinator event: {event:?}"),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
        release.send_replace(1);
        loop {
            let workers = crate::serverless_todos::workers(session);
            if workers
                .statuses
                .values()
                .any(|status| status == "completed")
            {
                assert!(workers.live.is_empty());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        release.send_replace(2);
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta(text) => assert_eq!(text, "coordinator"),
                StreamEvent::ThinkingDelta(_) | StreamEvent::TokenUsage { .. } => {
                    panic!("worker leaked into coordinator")
                }
                _ => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    assert!(
        crate::serverless_todos::workers(session)
            .statuses
            .is_empty()
    );
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}
