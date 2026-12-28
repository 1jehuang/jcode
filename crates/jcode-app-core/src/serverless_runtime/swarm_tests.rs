use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use serde_json::json;
struct Mock;
#[async_trait::async_trait]
impl Provider for Mock {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let text = serde_json::to_string(messages)?;
        ensure!(text.contains("worker-test-task"), "missing lane task");
        if text.contains("worker-scope-probe") {
            let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
            ensure!(
                names == ["read", "swarm"],
                "unexpected worker tool surface: {names:?}"
            );
        }
        if text.contains("block-worker") {
            use futures::StreamExt;
            let stream = futures::stream::iter([
                Ok(StreamEvent::TokenUsage {
                    input_tokens: Some(1200),
                    output_tokens: None,
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                }),
                Ok(StreamEvent::ThinkingDelta("private worker text".into())),
                Ok(StreamEvent::TokenUsage {
                    input_tokens: None,
                    output_tokens: Some(42),
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                }),
            ]);
            return Ok(Box::pin(stream.chain(futures::stream::pending())));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamEvent::TextDelta("worker-test-finished".into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }
    fn name(&self) -> &str {
        "mock-swarm"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Mock)
    }
}
fn tenant(dir: &std::path::Path, id: &str) -> TenantContext {
    TenantContext::hosted(
        TenantId::remote(id).unwrap(),
        dir,
        "unused",
        &jcode_serverless::auth_proxy::TenantGrantSigner::new(jcode_serverless::SecretString::new(
            "test",
        )),
        "test",
        60,
    )
    .unwrap()
}
fn call(id: &str) -> ToolContext {
    ToolContext {
        session_id: id.into(),
        message_id: "msg".into(),
        tool_call_id: uuid::Uuid::new_v4().to_string(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
    }
}
#[tokio::test]
async fn swarm_tenant_and_session_boundaries_and_recovery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let a = tenant(dir.path(), "alpha");
    let b = tenant(dir.path(), "beta");
    let hub = Hub::default();
    let r = hub.room(&a, "same")?;
    let foreign = hub.room(&b, "same")?;
    let sibling = hub.room(&a, "other")?;
    assert!(Arc::ptr_eq(&r.limit, &sibling.limit));
    assert!(!Arc::ptr_eq(&r.limit, &foreign.limit));
    assert!(hub.room(&a, "../other").is_err());
    let worker = "gateway-swarm:::test";
    let token = CancellationToken::new();
    {
        let mut state = r.state.lock().unwrap();
        state.saved.members.insert(
            worker.into(),
            AgentInfo {
                session_id: worker.into(),
                status: Some("running".into()),
                ..Default::default()
            },
        );
        state.active.insert(worker.into(), token.clone());
        r.save(&state)?;
    }
    {
        let root = Endpoint::coordinator(
            r.clone(),
            a.clone(),
            Arc::new(Mock),
            SoftInterruptQueue::default(),
        )?;
        assert_eq!(root.active_workers_for_root(), Some(1));
        let child = Endpoint {
            caller: worker.into(),
            room: r.clone(),
            launch: None,
        };
        assert_eq!(child.active_workers_for_root(), None);
    }
    for (ctx, other) in [(&b, foreign), (&a, sibling)] {
        let session_id = other.root.clone();
        let endpoint = Endpoint::coordinator(
            other,
            ctx.clone(),
            Arc::new(Mock),
            SoftInterruptQueue::default(),
        )?;
        assert_eq!(endpoint.active_workers_for_root(), Some(0));
        for request in [
            Request::CommList {
                id: 1,
                session_id: r.root.clone(),
            },
            Request::CommStatus {
                id: 2,
                session_id: session_id.clone(),
                target_session: worker.into(),
            },
            Request::CommStop {
                id: 3,
                session_id: session_id.clone(),
                target_session: worker.into(),
                force: Some(true),
            },
            Request::CommMessage {
                id: 4,
                from_session: session_id.clone(),
                to_session: Some(r.root.clone()),
                message: "private".into(),
                to_swarm: None,
                delivery: None,
                channel: None,
                tldr: None,
                wake: None,
                require_target: true,
            },
        ] {
            assert!(endpoint.dispatch(request).await.is_err());
        }
    }
    assert!(!token.is_cancelled());
    assert!(Hub::default().room(&a, "same").is_err());
    drop(r);
    let recovered = Hub::default().room(&a, "same")?;
    let state = recovered.state.lock().unwrap();
    assert_eq!(
        state.saved.members[worker].status.as_deref(),
        Some("failed")
    );
    assert_eq!(state.saved.notices.len(), 1);
    assert!(
        Hub::default()
            .room(&b, "same")?
            .state
            .lock()
            .unwrap()
            .saved
            .members
            .is_empty()
    );
    Ok(())
}
#[tokio::test]
async fn swarm_upgrade_waits_for_final_report_without_replaying_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = tenant(dir.path(), "alpha");
    let old = Hub::default().room(&ctx, "upgrade")?;
    let worker = "gateway-swarm:::draining";
    {
        let mut state = old.state.lock().unwrap();
        state.active.insert(worker.into(), CancellationToken::new());
        state.saved.members.insert(
            worker.into(),
            AgentInfo {
                session_id: worker.into(),
                status: Some("running".into()),
                ..Default::default()
            },
        );
        old.save(&state)?;
    }
    let next = Hub::default();
    let mut pending = Box::pin(next.acquire_room(&ctx, "upgrade"));
    assert!(futures::poll!(&mut pending).is_pending());
    assert!(next.acquire_room(&ctx, "../invalid").await.is_err());
    let _other = next.acquire_room(&ctx, "unrelated").await?;
    old.finish(worker, "completed", "final report".into())?;
    drop(old);
    let resumed = tokio::time::timeout(Duration::from_secs(2), pending).await??;
    let queue = SoftInterruptQueue::default();
    resumed.attach(&resumed.root, queue.clone())?;
    resumed.attach(&resumed.root, queue.clone())?;
    assert_eq!(
        resumed.state.lock().unwrap().saved.members[worker]
            .status
            .as_deref(),
        Some("completed")
    );
    let notices = queue.lock().unwrap();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].content.contains("final report"));
    Ok(())
}

#[tokio::test]
async fn hosted_todo_auto_dispatches_once_and_unlocks_from_worker_mirror() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let hub = Hub::default();
    let room = hub.room(&ctx, "automated")?;
    let provider: Arc<dyn Provider> = Arc::new(Mock);
    let registry = serverless_registry(provider.clone()).await;
    let (client, _peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(client);
    let _disconnected = remote_exec::attach_named_session_worker_stream(
        &room.root, None, None, reader, writer, None,
    )
    .await;
    let root = &room.root;
    let endpoint = hub
        .attach(
            &ctx,
            "automated",
            &registry,
            &provider,
            SoftInterruptQueue::default(),
        )
        .await?;
    // Leave one slot: the second ready lane must wait. The later phase
    // depends only on the first lane, not the coordinator's unrelated task.
    let held = room.limit.clone().acquire_many_owned(7).await?;
    let lane = |name: &str, task: &str| {
        json!({"lane":name,"owner":"worker","items":[{
        "name":task,"status":"pending","priority":"high","confidence":"plausible"}]})
    };
    let first = "worker-test-task block-worker";
    let mut later = lane("later", "worker-test-task later");
    later["dependencies"] = json!([first]);
    let plan = json!({"intent":"test auto dispatch", "phases":[
        {"phase":1,"lanes":[lane("one",first),lane("two","worker-test-task two"),
            {"lane":"mine","items":[{"name":"self","status":"pending","priority":"high","confidence":"plausible"}]}]},
        {"phase":2,"lanes":[later]}]});
    registry
        .execute(
            "codemode",
            json!({
                "intent":"plan through codemode", "code":format!("await tools.todo({plan});")
            }),
            call(root),
        )
        .await?;
    let wait = |n: usize| {
        let room = &room;
        async move {
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    let state = room.state.lock().unwrap();
                    if state.saved.members.len() >= n && (n == 1 || state.active.len() == 1) {
                        break;
                    }
                    drop(state);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
        }
    };
    wait(1).await?;
    let todos = crate::todo::load_todos(root)?;
    let worker = todos[0]
        .assigned_to
        .as_ref()
        .context("worker not assigned at launch")?;
    assert_eq!(endpoint.statuses()[worker], "running");
    let sample = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(sample) = endpoint.live_statuses().remove(worker)
                && sample.output_tokens.is_some()
            {
                break sample;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert_eq!(sample.phase, "thinking");
    assert_eq!(
        (sample.input_tokens, sample.output_tokens),
        (Some(1200), Some(42))
    );
    assert!(!serde_json::to_string(&sample)?.contains("private worker text"));
    assert!(!serde_json::to_string(&room.state.lock().unwrap().saved)?.contains("output_tokens"));
    let mut event = crate::bus::ToolEvent {
        session_id: "foreign".into(),
        message_id: "m".into(),
        tool_call_id: "c".into(),
        tool_name: "bash".into(),
        status: crate::bus::ToolStatus::Running,
        intent: Some("Check packages\nother line".into()),
        title: None,
    };
    assert!(!endpoint.tool_activity(&event));
    event.session_id = worker.clone();
    assert!(endpoint.tool_activity(&event));
    assert_eq!(endpoint.statuses()[worker], "running:Check packages");
    let tool = endpoint.live_statuses().remove(worker).unwrap();
    assert_eq!(tool.phase, "running_tool");
    assert_eq!(tool.tool_name.as_deref(), Some("bash"));
    assert_eq!(tool.tool_intent.as_deref(), Some("Check packages"));
    assert_eq!(tool.output_tokens, sample.output_tokens);
    let status = registry
        .execute(
            "swarm",
            json!({"action":"status","intent":"check activity","to_session":worker}),
            call(root),
        )
        .await?;
    assert!(
        status.output.contains("Activity: busy (bash)"),
        "{}",
        status.output
    );
    let list = registry
        .execute(
            "swarm",
            json!({"action":"list","intent":"check activity"}),
            call(root),
        )
        .await?;
    assert!(
        list.output.contains("Activity: working (bash)"),
        "{}",
        list.output
    );
    event.status = crate::bus::ToolStatus::Completed;
    event.tool_call_id = "previous".into();
    assert!(!endpoint.tool_activity(&event));
    event.tool_call_id = "c".into();
    assert!(endpoint.tool_activity(&event));
    assert_eq!(endpoint.statuses()[worker], "running");
    assert_eq!(endpoint.live_statuses()[worker].phase, "thinking");
    assert!(todos[1..].iter().all(|t| t.assigned_to.is_none()));
    let denied = registry
        .execute(
            "swarm",
            json!({"action":"spawn", "intent":"over limit",
        "label":"phantom", "tasks":["worker-test-task should not persist"]}),
            call(root),
        )
        .await;
    assert!(
        denied
            .unwrap_err()
            .to_string()
            .contains("tenant worker limit")
    );
    assert_eq!(crate::todo::load_todos(root)?, todos);
    drop(held);
    wait(2).await?;
    for _ in 0..3 {
        registry
            .execute("todo", json!({"intent":"rescan", "update":[]}), call(root))
            .await?;
    }
    assert_eq!(endpoint.statuses().len(), 2);
    let child = serverless_registry(provider).await;
    let _child_endpoint = Endpoint {
        caller: worker.clone(),
        room: room.clone(),
        launch: None,
    }
    .install(&child)
    .await;
    let child_tools = child.definitions(None).await;
    let child_swarm = child_tools.iter().find(|t| t.name == "swarm").unwrap();
    assert!(
        child_swarm.input_schema["properties"]
            .get("timeout_minutes")
            .is_none()
    );
    child
        .execute(
            "todo",
            json!({
                "intent":"finish lane",
                "update":[{"name":first,"status":"completed","completion_confidence":"verified"}],
                "future_work":[]
            }),
            call(worker),
        )
        .await?;
    wait(3).await?;
    let todos = crate::todo::load_todos(root)?;
    assert_eq!(todos[0].status, "completed");
    assert!(todos[2].assigned_to.is_none());
    assert!(todos[3].assigned_to.is_some());
    assert_eq!(endpoint.statuses().len(), 3);
    registry
        .execute(
            "swarm",
            json!({"action":"stop","intent":"stop worker","to_session":worker}),
            call(root),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while endpoint.statuses()[worker] == "running" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    assert_eq!(endpoint.statuses()[worker], "stopped");
    assert!(!endpoint.live_statuses().contains_key(worker));
    Ok(())
}

/// Slot a has no weekly quota. Any attempt to fetch its credential, or use
/// another model, fails the loopback server's ordered request assertions.
async fn exhausted_primary_mock(
    expect_alternate: bool,
) -> (
    super::super::ByokTenantProvider,
    tokio::task::JoinHandle<()>,
) {
    use super::super::tests::{
        ALTERNATE_SECRET, credential, openai_mock, openai_routing_response, responses_sse,
    };
    let mut snapshot: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    snapshot["routing"]["routes"][0]["known_exhausted"] = true.into();
    let mut steps = vec![("get /v1/vault/routing ", 200, snapshot.to_string())];
    if expect_alternate {
        steps.extend([
            (
                "x-jcode-provider: openai#2\r\n",
                200,
                credential(ALTERNATE_SECRET),
            ),
            (
                "sk-alternate-regression-secret|model|gpt-future-native-2077|effort|high",
                200,
                responses_sse("worker on b"),
            ),
        ]);
    }
    openai_mock(steps).await
}

#[tokio::test]
async fn hosted_worker_inherits_automatic_source_or_exact_pin() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for (source, automatic, succeeds) in
        [("a", true, true), ("a", false, false), ("b", false, true)]
    {
        let dir = tempfile::tempdir()?;
        let ctx = TenantContext::local(dir.path().to_owned());
        let hub = Hub::default();
        let sid = format!("route-{source}-{automatic}");
        let room = hub.room(&ctx, &sid)?;
        let (native, server) = exhausted_primary_mock(succeeds).await;
        let provider: Arc<dyn Provider> = Arc::new(native);
        provider.set_model(&format!("openai-oauth@{source}:gpt-future-native-2077"))?;
        provider.set_automatic_account_failover(automatic);
        provider.set_reasoning_effort("high")?;
        let registry = serverless_registry(provider.clone()).await;
        let _endpoint = hub
            .attach(
                &ctx,
                &sid,
                &registry,
                &provider,
                SoftInterruptQueue::default(),
            )
            .await?;
        let (client, _peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(client);
        let _disconnected = remote_exec::attach_named_session_worker_stream(
            &room.root, None, None, reader, writer, None,
        )
        .await;
        let input = json!({"action":"spawn", "intent":"check worker routing", "label":"proof", "tasks":["worker-test-task"]});
        let result = registry.execute("swarm", input, call(&room.root)).await?;
        let id = result.metadata.unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        tokio::time::timeout(Duration::from_secs(15), async {
            while room.state.lock().unwrap().active.contains_key(&id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        server.await?;
        let state = room.state.lock().unwrap();
        let member = &state.saved.members[&id];
        let report = member
            .latest_completion_report
            .as_deref()
            .unwrap_or_default();
        if succeeds {
            assert_eq!(member.status.as_deref(), Some("completed"), "{report}");
            assert!(report.contains("worker on b"), "{report}");
            assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
        } else {
            assert_eq!(member.status.as_deref(), Some("failed"));
            assert!(report.contains("exhausted its usage quota"), "{report}");
            assert_eq!(provider.serving_account_key(), None);
        }
        assert_eq!(provider.oauth_account_label().as_deref(), Some(source));
    }
    Ok(())
}

#[tokio::test]
async fn tool_scope_applies_to_host_checks_detached_compounds_and_workers() -> Result<()> {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", sandbox.root());
    let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", sandbox.root().join("scope.sock"));
    let _test = jcode_env::EnvVarGuard::set("JCODE_TEST_SESSION", "1");
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let hub = Hub::default();
    let room = hub.room(&ctx, "scope")?;
    let provider: Arc<dyn Provider> = Arc::new(Mock);
    let req: TurnRequest = serde_json::from_value(json!({
        "prompt":"test", "context":{"tool_scope":{"only":["read", "batch", "codemode", "webfetch", "swarm", "selfdev"]}}
    }))?;
    let registry = tool_scope::for_turn(provider.clone(), &req).await?;
    let mut session = Session::create_with_id(room.root.clone(), None, None);
    session.use_external_store();
    let host = ["read", "batch", "codemode", "bash", "swarm"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let agent = Agent::new_with_session(provider.clone(), registry.clone(), session, Some(host));
    assert_eq!(
        agent.tool_names().await,
        ["batch", "codemode", "read", "swarm"]
    );
    for denied in ["webfetch", "functions.shell_exec"] {
        let error = agent.execute_tool(denied, json!({})).await.unwrap_err();
        assert!(error.to_string().contains("not allowed"), "{error:#}");
    }
    let _endpoint = hub
        .attach(
            &ctx,
            "scope",
            &registry,
            &provider,
            agent.soft_interrupt_queue(),
        )
        .await?;
    drop(agent);
    // A strong clone and both weak subcall registries retain the original
    // turn ceiling even when there is no longer any root session policy.
    let batch = registry
        .clone()
        .execute(
            "batch",
            json!({
                "tool_calls":[{"tool":"functions.shell_exec", "parameters":{}}]
            }),
            call(&room.root),
        )
        .await?;
    assert!(
        batch.output.contains("'bash' is not allowed"),
        "{}",
        batch.output
    );
    let script = registry
        .execute(
            "codemode",
            json!({"code":"return 'bash' in tools;"}),
            call(&room.root),
        )
        .await?;
    assert!(script.output.contains("false"), "{}", script.output);

    let (client, _peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(client);
    let _disconnect = remote_exec::attach_named_session_worker_stream(
        &room.root, None, None, reader, writer, None,
    )
    .await;
    let result = registry.execute("swarm", json!({
        "action":"spawn", "intent":"check worker tools", "label":"scope", "tasks":["worker-test-task worker-scope-probe"]
    }), call(&room.root)).await?;
    let id = result.metadata.unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::time::timeout(Duration::from_secs(10), async {
        while room.state.lock().unwrap().active.contains_key(&id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    remote_exec::unregister_session_worker(&room.root).await;
    let state = room.state.lock().unwrap();
    let worker = &state.saved.members[&id];
    assert_eq!(
        worker.status.as_deref(),
        Some("completed"),
        "{:?}",
        worker.latest_completion_report
    );
    Ok(())
}

#[tokio::test]
async fn swarm_real_registry_runs_and_stops_child() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let hub = Hub::default();
    let room = hub.room(&ctx, "real")?;
    let provider: Arc<dyn Provider> = Arc::new(Mock);
    let registry = serverless_registry(provider.clone()).await;
    let queue = SoftInterruptQueue::default();
    let _endpoint = hub
        .attach(&ctx, "real", &registry, &provider, queue.clone())
        .await?;
    let tools = registry.definitions(None).await;
    let swarm = tools.iter().find(|t| t.name == "swarm").unwrap();
    let waits = &swarm.input_schema["properties"];
    assert!(waits.get("working_dir").is_none());
    assert!(waits.get("model").is_none());
    assert_eq!(waits["timeout_minutes"]["maximum"], 60);
    assert!(!waits.to_string().contains("todo.waiting_on"));
    let todo = tools.iter().find(|t| t.name == "todo").unwrap();
    assert!(!todo.input_schema.to_string().contains("await_members"));
    let (client, _peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(client);
    let _disconnected = remote_exec::attach_named_session_worker_stream(
        &room.root, None, None, reader, writer, None,
    )
    .await;
    let root = &room.root;
    let list = json!({"action":"list","intent":"list workers"});
    assert!(
        registry
            .execute("swarm", list.clone(), call("foreign"))
            .await
            .is_err()
    );
    registry.execute("swarm", list, call(root)).await?;
    // Even when another worker owns the lock, obsolete spawn arguments
    // must fail without seeding a lane or poisoning the enclosing script.
    {
        let _busy = room.spawn_lock.lock().await;
        let before = crate::todo::load_todos(root)?;
        let script = r#"
            return Promise.all([1,2,3,4,5].map(i => tools.swarm({
                action:'spawn', intent:'test override', label:'invalid '+i,
                working_dir:'/work/'+i, tasks:['do not seed '+i]
            })));
        "#;
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            registry.execute(
                "codemode",
                json!({"intent":"reject obsolete spawn arguments", "code":script}),
                call(root),
            ),
        )
        .await??;
        assert!(out.output.contains(SPAWN_INHERITANCE), "{}", out.output);
        assert_eq!(crate::todo::load_todos(root)?, before);
        assert!(room.state.lock().unwrap().saved.members.is_empty());
    }
    // A long-lived room at the former history ceiling must still be able to
    // launch and stop workers without discarding earlier completion reports.
    {
        let mut state = room.state.lock().unwrap();
        for i in 0..256 {
            let session_id = format!("gateway-swarm:::past-{i}");
            state.saved.members.insert(
                session_id.clone(),
                AgentInfo {
                    session_id,
                    status: Some("completed".into()),
                    latest_completion_report: Some(format!("report {i}")),
                    ..Default::default()
                },
            );
        }
        room.save(&state)?;
    }
    for (label, expected) in [("Todo hello", "completed"), ("block-worker", "stopped")] {
        let input = json!({"action":"spawn", "intent":"test worker", "label":label,
            "working_dir":null, "model":null,
            "tasks":[format!("worker-test-task {label}")]});
        let out = registry.execute("swarm", input, call(root)).await?;
        let id = out.metadata.unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        if expected == "stopped" {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !room.state.lock().unwrap().queues.contains_key(&id) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await?;
            registry.execute("swarm",json!({"action":"message","intent":"direct message", "to_session":id,"message":"test mail"}),call(root)).await?;
            registry
                .execute(
                    "swarm",
                    json!({"action":"await_members","intent":"await worker", "session_ids":[id]}),
                    call(root),
                )
                .await?;
            registry
                .execute(
                    "swarm",
                    json!({"action":"stop","intent":"stop worker","to_session":id}),
                    call(root),
                )
                .await?;
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            while room.state.lock().unwrap().active.contains_key(&id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        let status = registry
            .execute(
                "swarm",
                json!({"action":"status","intent":"check worker","to_session":id}),
                call(root),
            )
            .await?;
        assert!(status.output.contains(expected), "{}", status.output);
        assert_eq!(crate::todo::load_todos(&id)?.len(), 1);
    }
    assert!(
        queue
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.content.contains("satisfied"))
    );
    assert!(queue.lock().unwrap().iter().any(|m| {
        m.content
            .starts_with("Agent Todo-hello completed their work.\n\nFinal response:\n")
            && m.content.contains("worker-test-finished")
    }));
    assert!(queue.lock().unwrap().iter().any(|m| {
        m.content == "Agent block-worker stopped.\n\nFinal response:\nNo report captured."
    }));
    remote_exec::unregister_session_worker(root).await;
    drop(_endpoint);
    drop(room);
    // Keeping the old registry must not pin an idle room.
    let next = Hub::default();
    let resumed =
        tokio::time::timeout(Duration::from_secs(2), next.acquire_room(&ctx, "real")).await??;
    let state = resumed.state.lock().unwrap();
    assert_eq!(state.saved.members.len(), 258);
    assert_eq!(
        state.saved.members["gateway-swarm:::past-0"]
            .latest_completion_report
            .as_deref(),
        Some("report 0")
    );
    drop(registry);
    Ok(())
}
