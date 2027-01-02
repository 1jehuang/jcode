use super::*;
use crate::tool::Registry;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn description_is_compact_and_preserves_execution_contract() {
    let registry = Registry::empty();
    let tool = CodemodeTool::new(registry.downgrade());
    let description = tool.to_definition().description;
    for clause in [
        "async function body",
        "await/return",
        "large or repeated searches",
        "filter tools.agentgrep results",
        "tools.<name>(args)",
        "callTool(name, args)",
        "failures throw",
        "Promise.all",
        "listTools(filter?)",
        "describeTool(name)",
        "store(key, value)",
        "load(key)",
        "storedKeys()",
        "console.log",
        "No direct filesystem, network, timers, or modules",
        "64 MB heap, 300 s, 2000 tool calls",
    ] {
        assert!(description.contains(clause), "Missing contract: {clause}");
    }
    assert!(description.len() <= 750);
}

#[derive(Default)]
struct JsonTool(AtomicUsize);

#[async_trait::async_trait]
impl Tool for JsonTool {
    fn name(&self) -> &str {
        "lookup"
    }

    fn description(&self) -> &str {
        "Return structured data for an id\nMore detail."
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {"id": {"type": "number"}}})
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        self.0.fetch_add(1, Ordering::SeqCst);
        if input["request_handoff"] == true {
            crate::tool::handoff::request_handoff();
        }
        if input["panic"] == true {
            panic!("test panic after dispatch");
        }
        if input["lost"] == true {
            return Err(crate::tool::remote_exec::UnknownToolOutcome::new("test").into());
        }
        let id = input["id"].as_i64().unwrap_or_default();
        Ok(ToolOutput::new(
            json!({ "id": id, "square": id * id, "outer_owner": crate::tool::handoff::has_outer_owner() }).to_string(),
        ))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caught_javascript_error_cannot_hide_lost_dispatch() {
    let registry = registry().await;
    let counter = Arc::new(JsonTool::default());
    registry.register("lookup".into(), counter.clone()).await;
    let error = registry
        .execute(
            "codemode",
            json!({"code": r#"
                try { await tools.lookup({lost:true}); } catch (_) {}
                try { await tools.lookup({id:2}); } catch (_) {}
                return 'done';
            "#}),
            ctx("codemode-lost-receipt"),
        )
        .await
        .err()
        .unwrap();
    assert!(
        error.is::<crate::tool::remote_exec::UnknownToolOutcome>(),
        "{error:#}"
    );
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn nested_receipt_loss_is_known_before_draining_a_pending_sibling() {
    use crate::tool::{FOREGROUND_RECEIPTS, batch::BatchTool, remote_exec::UnknownToolOutcome};
    use tokio::sync::Notify;
    struct Probe {
        started: Notify,
        finish: Notify,
    }
    #[async_trait::async_trait]
    impl Tool for Probe {
        fn name(&self) -> &str {
            "probe"
        }
        fn description(&self) -> &str {
            "Hold one call while another loses its receipt"
        }
        fn parameters_schema(&self) -> Value {
            json!({"type":"object"})
        }
        async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput> {
            if input["hold"] == true {
                self.started.notify_one();
                self.finish.notified().await;
                Ok(ToolOutput::new("received"))
            } else {
                self.started.notified().await;
                Err(UnknownToolOutcome::new("lost").into())
            }
        }
    }
    let registry = registry().await;
    registry
        .register(
            "batch".into(),
            Arc::new(BatchTool::new(registry.downgrade())),
        )
        .await;
    for (name, input) in [
        (
            "batch",
            json!({"tool_calls":[{"tool":"probe","hold":true},{"tool":"probe"}]}),
        ),
        (
            "codemode",
            json!({"code":"return await Promise.all([tools.probe({hold:true}), tools.probe({})]);"}),
        ),
    ] {
        let probe = Arc::new(Probe {
            started: Notify::new(),
            finish: Notify::new(),
        });
        registry.register("probe".into(), probe.clone()).await;
        let lost = Arc::new(Notify::new());
        let observed = lost.clone();
        let mut call = std::pin::pin!(FOREGROUND_RECEIPTS.scope(
            Some(Arc::new(move |error| {
                assert!(error.is::<UnknownToolOutcome>());
                observed.notify_one();
            })),
            registry.execute(name, input, ctx("nested-receipts"))
        ));
        tokio::select! {
            _ = lost.notified() => (),
            _ = &mut call => panic!("{name} abandoned the sibling"),
            _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("{name} hid the lost receipt"),
        }
        probe.finish.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(3), call)
            .await
            .unwrap();
        assert!(result.unwrap_err().is::<UnknownToolOutcome>());
    }
}

#[tokio::test]
async fn compound_caught_host_panic_closes_admission_before_the_next_call() {
    let registry = registry().await;
    let counter = Arc::new(JsonTool::default());
    registry.register("lookup".into(), counter.clone()).await;
    let error = registry
        .execute(
            "codemode",
            json!({"code": r#"
                try { await tools.lookup({panic:true}); } catch (_) {}
                try { await tools.lookup({id:2}); } catch (_) {}
                return 'done';
            "#}),
            ctx("codemode-caught-panic"),
        )
        .await
        .unwrap_err();
    assert!(error.is::<crate::tool::remote_exec::UnknownToolOutcome>());
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn compound_env_waits_share_one_deadline_without_changing_standalone_defaults() -> Result<()>
{
    let registry = registry().await;
    let session = "codemode-env-budget";
    registry
        .register("env".into(), Arc::new(crate::tool::env::EnvTool::new()))
        .await;
    let start = tokio::time::Instant::now();
    let report = registry
        .execute(
            "codemode",
            json!({"code": r#"
                const wait = {action:'wait', name:'missing', intent:'wait for test device'};
                return [await tools.env({...wait, timeout_seconds:230}),
                        await tools.env(wait),
                        await tools.env({...wait, timeout_seconds:3600})];
            "#}),
            ctx(session),
        )
        .await?;
    assert!(report.output.contains("Timed out after 230s"), "{report:?}");
    assert!(
        (280..290).contains(&start.elapsed().as_secs()),
        "{report:?}"
    );
    assert!(report.output.contains("Timed out after 0s"), "{report:?}");
    let standalone = registry
        .execute(
            "env",
            json!({"action":"wait", "name":"missing", "intent":"wait for test device"}),
            ctx(session),
        )
        .await?;
    assert!(standalone.output.contains("Timed out after 600s"));
    Ok(())
}

mod bash_budget {
    use super::*;
    use crate::tool::{bash, remote_exec};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
    use tokio::time::{advance, timeout};

    type Peer = BufReader<DuplexStream>;

    async fn attach(session: &str, probes: bool) -> Peer {
        let (client, device) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(client);
        let _closed = remote_exec::attach_gateway_worker_stream(
            session,
            Some("device".into()),
            None,
            read,
            write,
            None,
            jcode_serverless::gateway::WorkerCapabilities {
                probe: probes,
                bash_terminal: true,
                ..Default::default()
            },
        )
        .await;
        BufReader::new(device)
    }

    async fn next(peer: &mut Peer) -> Result<Value> {
        let mut line = String::new();
        timeout(Duration::from_secs(5), peer.read_line(&mut line)).await??;
        Ok(serde_json::from_str(&line)?)
    }

    async fn reply(peer: &mut Peer, call: &Value, output: &str) -> Result<()> {
        let result =
            json!({"type":"result", "id":call["id"], "output":output, "metadata":{"exit_code":0}});
        peer.get_mut()
            .write_all(format!("{result}\n").as_bytes())
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn script_admits_default_bash_but_rejects_oversized_calls_before_dispatch() -> Result<()>
    {
        let session = "codemode::bash-budget";
        let registry = registry().await;
        registry
            .register("bash".into(), Arc::new(bash::BashTool::new()))
            .await;
        let mut peer = attach(session, false).await;
        // 230s fits in 285s with one write allowance, but not with both.
        let code = r#"
            const results = [await tools.bash({command:'default'})];
            for (const timeout of [230000, 600000]) {
                try { await tools.bash({command:'never', timeout}); }
                catch (error) { results.push(error.message); }
            }
            results.push(await tools.bash({command:'short', timeout:1000}));
            return results;
        "#;
        let (report, ()) = timeout(Duration::from_secs(5), async {
            tokio::try_join!(
                registry.execute("codemode", json!({"code":code}), ctx(session)),
                async {
                    for command in ["default", "short"] {
                        let call = next(&mut peer).await?;
                        assert_eq!(call["type"], "call");
                        assert_eq!(
                            call["input"],
                            json!({"command":command, "timeout":600_000, "run_in_background":false})
                        );
                        assert_eq!(call["bash_terminal_v1"], 3_600_000);
                        reply(&mut peer, &call, "received").await?;
                    }
                    Ok::<_, anyhow::Error>(())
                }
            )
        })
        .await??;
        remote_exec::unregister_session_worker(session).await;
        assert_eq!(report.output.matches(BASH_NOT_RUN).count(), 2, "{report:?}");
        assert_eq!(report.output.matches("received").count(), 2);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn slow_probe_consumes_admission_time_without_dispatching_bash() -> Result<()> {
        let session = "codemode::bash-probe";
        let mut peer = attach(session, true).await;
        advance(Duration::from_secs(6)).await; // force an idle-worker probe
        let start = Instant::now();
        let context = ctx(session);
        let input = json!({"command":"never", "timeout":null});
        // Only two seconds remain for admission, less than the probe limit.
        let (result, frames) = tokio::join!(
            WAIT_DEADLINE.scope(
                start + Duration::from_secs(182),
                remote_exec::execute("bash", input, &context)
            ),
            async {
                let probe = next(&mut peer).await?;
                assert_eq!(probe["type"], "probe_env");
                let cancel = next(&mut peer).await?;
                assert_eq!(cancel["type"], "cancel");
                assert_eq!(cancel["id"], probe["id"]);
                Ok::<_, anyhow::Error>(())
            }
        );
        frames?;
        assert!(start.elapsed() < Duration::from_secs(3));
        let error = result.unwrap_err();
        assert_eq!(error.to_string(), BASH_NOT_RUN);
        assert!(!error.is::<remote_exec::UnknownToolOutcome>());
        remote_exec::unregister_session_worker(session).await;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn elapsed_script_time_limits_admission_not_an_accepted_receipt() -> Result<()> {
        let session = "codemode::bash-elapsed";
        let mut peer = attach(session, false).await;
        let context = ctx(session);
        let deadline = Instant::now() + Duration::from_secs(285);
        advance(Duration::from_secs(223)).await;
        // 62s remain: insufficient for the default, enough for a 1s command.
        let error = WAIT_DEADLINE
            .scope(
                deadline,
                remote_exec::execute("bash", json!({"command":"never"}), &context),
            )
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), BASH_NOT_RUN);
        let input = json!({"command":"short", "timeout":1000});
        let mut work = std::pin::pin!(
            WAIT_DEADLINE.scope(deadline, remote_exec::execute("bash", input, &context))
        );
        let call = tokio::select! {
            result = &mut work => panic!("missing dispatch: {result:?}"),
            frame = next(&mut peer) => frame?,
        };
        assert_eq!(call["input"]["command"], "short");
        assert_eq!(call["input"]["timeout"], 600_000);
        assert_eq!(call["bash_terminal_v1"], 3_600_000);
        advance(Duration::from_secs(3)).await;
        tokio::time::resume();
        let metadata = timeout(Duration::from_secs(3), work)
            .await??
            .metadata
            .unwrap();
        assert_eq!(metadata["foreground_timeout_ms"], 1000);
        let id = metadata["task_id"].as_str().unwrap();
        reply(&mut peer, &call, "original receipt").await?;
        let manager = crate::background::global();
        let task = manager
            .wait(id, Duration::from_secs(3), false)
            .await
            .unwrap()
            .task;
        assert_eq!(task.exit_code, Some(0));
        assert_eq!(
            manager.output(id).await.as_deref(),
            Some("original receipt")
        );
        std::fs::remove_file(manager.status_path_for(id))?;
        std::fs::remove_file(manager.output_path_for(id))?;
        remote_exec::unregister_session_worker(session).await;
        Ok(())
    }

    #[tokio::test]
    async fn script_handoff_survives_a_catch_without_starting_dependent_work() -> Result<()> {
        let session = "codemode::bash-handoff";
        let registry = registry().await;
        registry
            .register("bash".into(), Arc::new(bash::BashTool::new()))
            .await;
        let mut peer = attach(session, false).await;
        let code = r#"
            try { await tools.bash({command:'once', timeout:30}); }
            catch (_) { try { await tools.bash({command:'never', timeout:30}); } catch (_) {} }
            return 'false success';
        "#;
        let (report, request) = timeout(Duration::from_secs(5), async {
            tokio::try_join!(
                registry.execute("codemode", json!({"code":code}), ctx(session)),
                async {
                    let request = next(&mut peer).await?;
                    assert_eq!(request["input"]["command"], "once");
                    assert_eq!(request["input"]["timeout"], 600_000);
                    assert_eq!(request["bash_terminal_v1"], 3_600_000);
                    Ok::<_, anyhow::Error>(request)
                }
            )
        })
        .await??;
        assert!(!report.output.contains("false success"));
        assert!(report.output.contains("do not rerun"), "{report:?}");
        let id = report
            .output
            .split_once("Task ID: ")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        let manager = crate::background::global();
        assert!(manager.owned_by(session, id).await);
        assert_eq!(manager.list_owned(session).await.len(), 1);
        let result = json!({"type":"result", "id":request["id"], "output":"original",
            "metadata":{"exit_code":7}});
        peer.get_mut()
            .write_all(format!("{result}\n").as_bytes())
            .await?;
        let task = manager
            .wait(id, Duration::from_secs(3), false)
            .await
            .unwrap()
            .task;
        assert_eq!(task.exit_code, Some(7));
        assert_eq!(manager.output(id).await.as_deref(), Some("original"));
        assert!(!task.outcome_unknown());
        remote_exec::unregister_session_worker(session).await;
        std::fs::remove_file(manager.status_path_for(id))?;
        std::fs::remove_file(manager.output_path_for(id))?;
        Ok(())
    }

    #[tokio::test]
    async fn script_preserves_task_ids_but_stops_if_a_parallel_receipt_is_lost() -> Result<()> {
        check_mixed_receipt("codemode::bash-partial", false).await
    }

    #[tokio::test]
    async fn batch_keeps_script_handoffs_in_the_failed_receipt_only() -> Result<()> {
        check_mixed_receipt("codemode::batched-bash-partial", true).await
    }

    async fn check_mixed_receipt(session: &str, batched: bool) -> Result<()> {
        let registry = registry().await;
        registry
            .register("bash".into(), Arc::new(bash::BashTool::new()))
            .await;
        let mut peer = attach(session, false).await;
        let code = r#"return await Promise.all([
            tools.bash({command:'one', timeout:150}),
            tools.bash({command:'two', timeout:150}),
            tools.bash({command:'lost', timeout:5000})
        ])"#;
        let (tool, input) = if batched {
            registry
                .register(
                    "batch".into(),
                    Arc::new(crate::tool::batch::BatchTool::new(registry.downgrade())),
                )
                .await;
            (
                "batch",
                json!({"tool_calls":[{"tool":"functions.codemode", "code":code}]}),
            )
        } else {
            ("codemode", json!({"code":code}))
        };
        let manager = crate::background::global();
        let mut script = std::pin::pin!(registry.execute(tool, input, ctx(session)));
        let (ids, lost) = tokio::select! {
            result = &mut script => panic!("script didn't drain: {result:?}"),
            calls = timeout(Duration::from_secs(3), async {
                let calls = [next(&mut peer).await?, next(&mut peer).await?, next(&mut peer).await?];
                let lost = calls.iter().find(|c| c["input"]["command"] == "lost").unwrap();
                loop {
                    let tasks = manager.list_owned(session).await;
                    if tasks.len() == 2 { break Ok::<_, anyhow::Error>((tasks, lost["id"].clone())); }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }) => calls??,
        };
        // Missing metadata on a negotiated response is not an exit receipt.
        let result = json!({"type":"result", "id":lost, "output":"not an exit"});
        peer.get_mut()
            .write_all(format!("{result}\n").as_bytes())
            .await?;
        let mut error = timeout(Duration::from_secs(3), script).await?.unwrap_err();
        assert!(error.is::<remote_exec::UnknownToolOutcome>());
        let diagnostic = format!("{error:#} {error:?}");
        let (receipt, blocks) = crate::agent::tool_error_result(tool, &mut error);
        assert!(matches!(
            &blocks[0],
            crate::message::ContentBlock::ToolResult { content, is_error: Some(true), .. }
                if content == &receipt
        ));
        assert!(!receipt.contains("not an exit"));
        assert_eq!(receipt.matches("Task ID:").count(), 2);
        assert!(receipt.contains("do not rerun"));
        for task in ids {
            let id = task.task_id;
            assert_eq!(receipt.matches(&id).count(), 1);
            assert!(!diagnostic.contains(&id));
            assert!(manager.cancel(&id).await?);
            std::fs::remove_file(manager.status_path_for(&id))?;
            std::fs::remove_file(manager.output_path_for(&id))?;
        }
        remote_exec::unregister_session_worker(session).await;
        Ok(())
    }

    #[tokio::test]
    async fn explicit_script_background_bash_keeps_the_worker_terminal_budget() -> Result<()> {
        let session = "codemode::bash-background-budget";
        let mut peer = attach(session, false).await;
        let manager = crate::background::global();
        let input = json!({"command":"long", "timeout":1_800_000, "run_in_background":true});
        let admitted = timeout(
            Duration::from_secs(5),
            WAIT_DEADLINE.scope(
                Instant::now() + Duration::from_secs(10),
                remote_exec::execute("bash", input, &ctx(session)),
            ),
        )
        .await??;
        let metadata = admitted.metadata.unwrap();
        let id = metadata["task_id"].as_str().unwrap();
        assert!(manager.owned_by(session, id).await);
        let call = next(&mut peer).await?;
        let reply = json!({"type":"result", "id":call["id"], "output":"done",
            "metadata":{"exit_code":0}});
        peer.get_mut()
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        let saved = manager
            .wait(id, Duration::from_secs(5), false)
            .await
            .unwrap()
            .task;
        remote_exec::unregister_session_worker(session).await;
        let _ = std::fs::remove_file(manager.status_path_for(id));
        let _ = std::fs::remove_file(manager.output_path_for(id));
        assert_eq!(call["bash_terminal_v1"], 1_800_000);
        assert_eq!(call["input"]["run_in_background"], false);
        assert_eq!(saved.exit_code, Some(0));
        assert!(!saved.outcome_unknown());
        Ok(())
    }

    #[tokio::test]
    async fn local_bash_has_no_wire_cost_and_other_dispatches_keep_their_policy() -> Result<()> {
        assert_eq!(bash::foreground_timeout_ms(Some(u64::MAX)), 600_000);
        let local = bash::BashTool::new();
        let deadline = Instant::now() + Duration::from_secs(125);
        let run =
            |input| WAIT_DEADLINE.scope(deadline, local.execute(input, ctx("codemode-local-bash")));
        let output = run(json!({"command":"echo local"})).await?;
        assert!(output.output.contains("local"));
        let error = run(json!({"command":"echo never", "timeout":u64::MAX}))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), BASH_NOT_RUN);

        // Without a device these paths still reach ordinary worker admission.
        let context = ctx("codemode::bash-offline");
        let dispatch = |name, input| remote_exec::execute(name, input, &context);
        let ordinary = dispatch("bash", json!({"command":"test", "timeout":u64::MAX}))
            .await
            .unwrap_err();
        assert!(ordinary.to_string().contains("was not run"));
        for (name, input) in [
            (
                "bash",
                json!({"command":"test", "timeout":600000, "run_in_background":true}),
            ),
            ("read", json!({"file_path":"test"})),
        ] {
            let error = WAIT_DEADLINE
                .scope(Instant::now(), dispatch(name, input))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), ordinary.to_string());
        }
        Ok(())
    }
}

struct ParallelTool {
    started: tokio::sync::Barrier,
    finished: AtomicUsize,
}

#[async_trait::async_trait]
impl Tool for ParallelTool {
    fn name(&self) -> &str {
        "parallel"
    }

    fn description(&self) -> &str {
        "Reject one call while sibling receipts are pending"
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput> {
        self.started.wait().await;
        if input["id"] == 0 {
            anyhow::bail!("invalid workspace override");
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        self.finished.fetch_add(1, Ordering::SeqCst);
        if input["lost"] == true {
            return Err(crate::tool::remote_exec::UnknownToolOutcome::new("test").into());
        }
        Ok(ToolOutput::new("done"))
    }
}

#[tokio::test]
async fn parallel_rejection_drains_siblings_and_preserves_real_receipt_loss() {
    let registry = registry().await;
    for lost in [false, true] {
        let tool = Arc::new(ParallelTool {
            started: tokio::sync::Barrier::new(5),
            finished: AtomicUsize::new(0),
        });
        registry.register("parallel".into(), tool.clone()).await;
        let code = format!(
            "return Promise.all([0,1,2,3,4].map(id => tools.parallel({{id, lost: {lost} && id === 1}})));"
        );
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            registry.execute("codemode", json!({"code":code}), ctx("codemode-parallel")),
        )
        .await
        .expect("parallel calls should settle");
        if lost {
            let error = result.unwrap_err();
            assert!(error.is::<crate::tool::remote_exec::UnknownToolOutcome>());
        } else {
            let report = result.expect("ordinary rejection is not a lost receipt");
            assert!(
                report.output.contains("invalid workspace override"),
                "{report:?}"
            );
        }
        assert_eq!(tool.finished.load(Ordering::SeqCst), 4);
    }
}

struct TextTool;

#[async_trait::async_trait]
impl Tool for TextTool {
    fn name(&self) -> &str {
        "shout"
    }

    fn description(&self) -> &str {
        "Uppercase text"
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        Ok(ToolOutput::new(
            input["text"].as_str().unwrap_or_default().to_uppercase(),
        ))
    }
}

fn ctx(session: &str) -> ToolContext {
    ToolContext {
        session_id: session.to_string(),
        message_id: "message".to_string(),
        tool_call_id: "codemode-call".to_string(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: super::super::ToolExecutionMode::Direct,
    }
}

async fn registry() -> Registry {
    let registry = Registry::empty();
    let mut tools = registry.tools.write().await;
    tools.insert("lookup".to_string(), Arc::new(JsonTool::default()));
    tools.insert("shout".to_string(), Arc::new(TextTool));
    tools.insert(
        "codemode".to_string(),
        Arc::new(CodemodeTool::new(registry.downgrade())),
    );
    drop(tools);
    registry
}

#[tokio::test(flavor = "multi_thread")]
async fn codemode_exposes_only_unified_mcp_and_can_search() {
    let registry = registry().await;
    let manager = Arc::new(tokio::sync::RwLock::new(
        crate::mcp::McpManager::with_config(Default::default()),
    ));
    registry
        .register(
            "mcp".into(),
            Arc::new(
                super::super::mcp::McpManagementTool::new(manager.clone())
                    .with_registry(registry.clone()),
            ),
        )
        .await;
    registry
        .register(
            "mcp_search".into(),
            Arc::new(
                super::super::mcp::McpSearchTool::new(manager.clone())
                    .with_registry(registry.clone()),
            ),
        )
        .await;
    registry
        .register(
            "mcp_call".into(),
            Arc::new(super::super::mcp::McpCallTool::new(manager).with_registry(registry.clone())),
        )
        .await;
    let out = registry
        .execute(
            "codemode",
            json!({"code": r#"
        const names = listTools().map(t => t.name).filter(n => n.startsWith('mcp'));
        const found = await tools.mcp({action: 'search'});
        return {names, found};
    "#}),
            ctx("codemode-unified-mcp"),
        )
        .await
        .unwrap();
    assert!(out.output.contains("\"mcp\""), "{}", out.output);
    assert!(!out.output.contains("mcp_search"), "{}", out.output);
    assert!(!out.output.contains("mcp_call"), "{}", out.output);
    assert!(out.output.contains("\"found\": []"), "{}", out.output);
}

#[tokio::test(flavor = "multi_thread")]
async fn script_composes_registry_tools() {
    let registry = registry().await;
    let out = registry
        .execute(
            "codemode",
            json!({
                "code": r#"
                    const rows = await Promise.all([1, 2, 3].map((id) => tools.lookup({ id })));
                    const loud = await tools.shout({ text: "done" });
                    console.log("rows", rows.length);
                    return { total: rows.reduce((s, r) => s + r.square, 0), loud };
                "#
            }),
            ctx("codemode-compose-test"),
        )
        .await
        .expect("codemode runs");
    assert!(out.output.contains("\"total\": 14"), "{}", out.output);
    assert!(out.output.contains("\"loud\": \"DONE\""), "{}", out.output);
    assert!(out.output.contains("console:\nrows 3"), "{}", out.output);
    assert!(out.output.contains("[4 tool calls"), "{}", out.output);
}

#[tokio::test(flavor = "multi_thread")]
async fn script_cannot_call_itself_or_batch() {
    let registry = registry().await;
    let out = registry
        .execute(
            "codemode",
            json!({ "code": "return listTools().map((t) => t.name);" }),
            ctx("codemode-exclusion-test"),
        )
        .await
        .expect("codemode runs");
    assert!(out.output.contains("lookup"), "{}", out.output);
    assert!(!out.output.contains("\"codemode\""), "{}", out.output);

    let err = registry
        .execute(
            "codemode",
            json!({ "code": "return await tools.codemode({ code: 'return 1' });" }),
            ctx("codemode-exclusion-test"),
        )
        .await;
    let text = match err {
        Ok(out) => out.output,
        Err(err) => err.to_string(),
    };
    assert!(text.contains("unknown tool 'codemode'"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn session_policy_applies_inside_scripts() {
    let session = "codemode-policy-test";
    crate::tool::set_session_tool_policy(session, None, HashSet::from(["shout".to_string()]));
    let registry = registry().await;
    let out = registry
        .execute(
            "codemode",
            json!({ "code": "return [listTools().map((t) => t.name), 'shout' in tools];" }),
            ctx(session),
        )
        .await;
    crate::tool::clear_session_tool_policy(session);
    let out = out.expect("codemode runs");
    assert!(!out.output.contains("\"shout\""), "{}", out.output);
    assert!(out.output.contains("false"), "{}", out.output);
}

#[tokio::test(flavor = "multi_thread")]
async fn uncaught_errors_without_side_effects_are_tool_errors() {
    let registry = registry().await;
    let err = registry
        .execute(
            "codemode",
            json!({ "code": "throw new Error('broken script')" }),
            ctx("codemode-error-test"),
        )
        .await
        .expect_err("pure failure is a tool error");
    assert!(err.to_string().contains("broken script"), "{err}");
}

#[test]
fn report_renders_strings_raw_and_lists_store_keys() {
    let mut store = Map::new();
    store.insert("k".into(), json!(1));
    let out = jcode_codemode::RunOutput {
        result: Some(json!("plain text")),
        tool_calls: 1,
        store,
        ..Default::default()
    };
    let report = render_report(&out);
    assert!(report.starts_with("result:\nplain text\n"), "{report}");
    assert!(report.contains("[1 tool call, "), "{report}");
    assert!(report.contains("stored: k]"), "{report}");
}

#[tokio::test(flavor = "multi_thread")]
async fn codemode_host_calls_preserve_outer_handoff_ownership_across_tasks() {
    let registry = registry().await;
    for owned in [false, true] {
        let input = json!({"code": "return (await tools.lookup({id: 1})).outer_owner;"});
        let context = ctx(&format!("codemode-handoff-{owned}"));
        let call = registry.execute("codemode", input, context);
        let output = if owned {
            crate::tool::handoff::scope(call).await
        } else {
            call.await
        }
        .unwrap();
        assert!(
            output.output.starts_with(&format!("result:\n{owned}")),
            "{}",
            output.output
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn codemode_host_calls_request_the_existing_outer_handoff() {
    let registry = registry().await;
    let signal = jcode_agent_runtime::InterruptSignal::new();
    let (_owner, call) = crate::tool::handoff::scope_with_task(
        async move {
            registry
                .execute(
                    "codemode",
                    json!({"code":"return await tools.lookup({id: 1, request_handoff: true});"}),
                    ctx("codemode-deadline"),
                )
                .await
        },
        signal.clone(),
    );
    let work = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(call));
    tokio::time::timeout(Duration::from_secs(3), signal.notified())
        .await
        .expect("nested host call lost its outer handoff request");
    assert!(work.await.unwrap().unwrap().output.contains("square"));
}
