//! Real HTTP gateway, Agent, remote transport and background manager. Hold
//! the worker's only reply until the phone has its acknowledgement and the
//! model has continued, then check ownership and the original exit status.
use super::*;
use jcode_serverless::gateway::{CAP_TURN_BACKGROUND_V1, WorkerCapabilities};
use tokio::io::DuplexStream;

struct Guest(Mutex<Option<DuplexStream>>);

#[async_trait]
impl Connector for Guest {
    async fn open(
        &self,
        _: &MobileWorkspace,
        _: Arc<PrivateKey>,
    ) -> Result<(Box<dyn Stream>, [u8; 32], std::net::Ipv4Addr)> {
        Ok((
            Box::new(self.0.lock().unwrap().take().context("second guest")?),
            [1; 32],
            std::net::Ipv4Addr::new(192, 0, 2, 1),
        ))
    }
}

async fn next_call(peer: &mut BufReader<DuplexStream>) -> Result<Value> {
    loop {
        let mut line = String::new();
        ensure!(peer.read_line(&mut line).await? != 0, "lost worker");
        let frame: Value = serde_json::from_str(&line)?;
        if frame["type"] == "call" {
            assert_eq!(frame["name"], "bash");
            return Ok(frame);
        }
        assert_eq!(frame["type"], "probe_env");
        let reply = json!({"type":"env_info","id":frame["id"],"info":{
            "os":"linux", "arch":"test", "working_dir":frame["working_dir"]}});
        peer.get_mut()
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
    }
}

async fn finish(peer: &mut BufReader<DuplexStream>, frame: &Value, code: i32) -> Result<()> {
    let reply = json!({"type":"result","id":frame["id"],"output":"original output",
        "title":"command", "metadata":{"exit_code":code}});
    peer.get_mut()
        .write_all(format!("{reply}\n").as_bytes())
        .await?;
    Ok(())
}

// Exercise retirement on the real managed transport, but with no HTTP
// response (and hence no unrelated request deadline) on the paused clock.
#[tokio::test(start_paused = true)]
async fn pending_managed_bash_defers_idle_retirement_until_its_reply() -> Result<()> {
    let session = "sandbox-idle::mobile::session_busy";
    let _turn = worker::enter(session, false, true, true);
    let grace = Duration::from_secs(3);
    let (stream, peer) = tokio::io::duplex(65536);
    let mut peer = BufReader::new(peer);
    let ctx = ToolContext {
        session_id: session.into(),
        message_id: "turn".into(),
        tool_call_id: "pending".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
    };
    let command = async {
        worker::attach(
            session.into(),
            "/home/jcode".into(),
            worker::Guest {
                id: [1; 32],
                github: None,
            },
            stream,
            grace,
            (),
        )
        .await?;
        remote_exec::execute("bash", json!({"command":"run once"}), &ctx).await
    };
    let guest = async {
        let frame = next_call(&mut peer).await?;
        assert_eq!(frame["input"]["command"], "run once");
        for _ in 0..3 {
            sleep(grace).await;
            assert!(worker::release(session).is_err());
            assert!(remote_exec::list_envs(session).iter().any(|env| env.online));
        }
        finish(&mut peer, &frame, 0).await
    };
    let (reply, ()) = tokio::try_join!(command, guest)?;
    assert_eq!(reply.output, "original output");
    // The reply starts a fresh grace period. Keep the peer open so only
    // idle retirement, not a disconnect, can remove the guest.
    sleep(grace / 2).await;
    assert!(remote_exec::list_envs(session).iter().any(|env| env.online));
    sleep(grace).await;
    assert!(remote_exec::list_envs(session).is_empty());
    Ok(())
}

#[tokio::test]
async fn direct_managed_bash_retains_hard_timeout() -> Result<()> {
    timeout(Duration::from_secs(30), exercise(true, false)).await?
}

#[tokio::test]
async fn native_bash_retains_the_terminal_worker_receipt() -> Result<()> {
    timeout(Duration::from_secs(30), exercise(false, false)).await?
}

#[tokio::test]
async fn a_turn_without_bg_cannot_promote_bash() -> Result<()> {
    timeout(Duration::from_secs(30), exercise(false, true)).await?
}

async fn exercise(direct: bool, restricted: bool) -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("background-test"));
    let tenant = TenantId::remote("command-owner")?;
    let grant = signer.issue(&tenant, "anthropic", 120);
    let (stream, peer) = tokio::io::duplex(65536);
    let mut peer = BufReader::new(peer);
    let driver = Arc::new(native::Driver::default());
    let provider = driver.clone();
    let guest = Arc::new(Guest(Mutex::new(None)));
    let gateway = super::super::super::start_gateway_with(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer.clone(),
        Arc::new(move |_, _| Ok(provider.clone())),
        Arc::new(|token| {
            Box::pin(async move {
                ensure!(token == "phone-account");
                TenantId::remote("command-owner")
            })
        }),
        Arc::new(Pool {
            connector: guest.clone(),
            ..Default::default()
        }),
    )
    .await?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let base = format!("http://{}", gateway.addr());
    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await?
        .json()
        .await?;
    assert!(
        health["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(CAP_TURN_BACKGROUND_V1))
    );
    let (id, scope, submit) = if direct {
        let created: Value = client
            .post(format!("{base}/v1/mobile/cloud"))
            .header(GRANT_HEADER, grant.expose())
            .json(&json!({"req":"create_session"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let id = created["event"]["session"]["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let scope = tenant.session_key(&format!("mobile::{id}"));
        *guest.0.lock().unwrap() = Some(stream);
        driver
            .steps
            .lock()
            .unwrap()
            .push_back(("env", json!({"action":"sandbox"})));
        let submit = client
            .post(format!("{base}/v1/mobile/turn"))
            .bearer_auth("phone-account")
            .json(&json!({"req":"send_message","session_id":id,"content":"Inspect workspace"}));
        (id, scope, submit)
    } else {
        let id = format!("session_{}", uuid::Uuid::new_v4());
        let scope = tenant.session_key(&id);
        let (read, write) = tokio::io::split(stream);
        let _closed = remote_exec::attach_gateway_worker_stream(
            &scope,
            Some("laptop".into()),
            None,
            read,
            write,
            Some("/work".into()),
            WorkerCapabilities {
                bash_terminal: true,
                ..Default::default()
            },
        )
        .await;
        let mut body = json!({"provider":"anthropic", "prompt":"Inspect workspace"});
        if restricted {
            body["context"] = json!({"tool_scope":{"except":["bg"]}});
        }
        let submit = client
            .post(format!("{base}/v1/sessions/{id}/turn"))
            .json(&body);
        (id, scope, submit)
    };
    driver.steps.lock().unwrap().extend([
        (
            "batch",
            json!({"tool_calls":[{"tool":"bash","intent":"nested","command":"nested"}]}),
        ),
        ("bash", json!({"command":"run once", "timeout":45123})),
    ]);
    let turn = uuid::Uuid::new_v4().to_string();
    let stream = submit
        .header(GRANT_HEADER, grant.expose())
        .header(TURN_ID_HEADER, &turn)
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    let action = |sid: &str, tid: &str, token: &str, mobile: bool| {
        let post = client
            .post(format!("{base}/v1/sessions/{sid}/turns/{tid}/background"))
            .header(GRANT_HEADER, token);
        if mobile {
            post.header("X-Jcode-Continuity-View", "mobile")
        } else {
            post
        }
    };
    let swipe = |call: &str| {
        action(&id, &turn, grant.expose(), !direct).json(&json!({"tool_call_id":call}))
    };
    let nested = next_call(&mut peer).await?;
    assert_eq!(nested["input"]["command"], "nested");
    assert_eq!(
        swipe(nested["tool_call_id"].as_str().unwrap())
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(
        swipe(if direct { "route_1" } else { "route_0" })
            .send()
            .await?
            .status(),
        409
    );
    finish(&mut peer, &nested, 0).await?;
    let command = next_call(&mut peer).await?;
    let call_id = command["tool_call_id"].as_str().unwrap();
    assert_eq!(call_id, if direct { "route_2" } else { "route_1" });
    assert_eq!(command["input"]["command"], "run once");
    if direct {
        assert_eq!(command["input"]["timeout"], 45123);
        assert!(command["bash_terminal_v1"].is_null());
    } else {
        assert_eq!(command["bash_terminal_v1"], 3_600_000);
    }
    let manager = crate::background::global();
    assert_eq!(swipe("stale").send().await?.status(), 409);
    if restricted {
        assert_eq!(swipe(call_id).send().await?.status(), 409);
        finish(&mut peer, &command, 0).await?;
        assert!(stream.text().await?.contains("original output"));
        assert!(manager.list_owned(&scope).await.is_empty());
    } else {
        let wrong = signer.issue(&TenantId::remote("other-owner")?, "anthropic", 120);
        let other = signer.issue(&tenant, "openai", 120);
        let input = json!({"tool_call_id":call_id});
        let path = format!("{base}/v1/sessions/{id}/turns/{turn}/background");
        assert_eq!(client.post(path).json(&input).send().await?.status(), 401);
        for bad in [
            json!({}),
            json!({"tool_call_id":" "}),
            json!({"tool_call_id":call_id,"command":"replace"}),
        ] {
            assert_eq!(
                action(&id, &turn, grant.expose(), !direct)
                    .json(&bad)
                    .send()
                    .await?
                    .status(),
                400
            );
        }
        for request in [
            action(&id, &turn, wrong.expose(), !direct),
            action(&id, &turn, other.expose(), !direct),
            action(
                &id,
                &uuid::Uuid::new_v4().to_string(),
                grant.expose(),
                !direct,
            ),
            action(&format!("{id}-wrong"), &turn, grant.expose(), !direct),
        ] {
            assert_eq!(request.json(&input).send().await?.status(), 409);
        }
        assert_eq!(
            action(&id, &turn, grant.expose(), direct)
                .json(&input)
                .send()
                .await?
                .status(),
            404
        );
        assert!(manager.list_owned(&scope).await.is_empty());
        let moved = swipe(call_id).send().await?;
        assert_eq!(moved.status(), 200);
        assert_eq!(
            moved.json::<Value>().await?,
            json!({"moved":true,"tool_call_id":call_id})
        );
        let tasks = manager.list_owned(&scope).await;
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task.tool_name, "bash");
        assert_eq!(task.status, crate::bus::BackgroundTaskStatus::Running);
        assert_eq!(swipe(call_id).send().await?.status(), 409);
        let body = stream.text().await?;
        assert!(
            body.contains("200 OK")
                && body.contains(&task.task_id)
                && body.contains("moved to background by the user"),
            "{body}"
        );
        assert!(
            timeout(Duration::from_millis(30), peer.fill_buf())
                .await
                .is_err(),
            "extra call or cancellation"
        );
        finish(&mut peer, &command, 7).await?;
        let saved = manager
            .wait(&task.task_id, Duration::from_secs(5), false)
            .await
            .unwrap()
            .task;
        assert_eq!(saved.exit_code, Some(7));
        assert!(!saved.outcome_unknown());
        let output = manager.output_path_for(&task.task_id);
        assert_eq!(std::fs::read_to_string(&output)?, "original output");
        std::fs::remove_file(output)?;
        std::fs::remove_file(manager.status_path_for(&task.task_id))?;
    }
    remote_exec::unregister_session_worker(&scope).await;
    Ok(())
}
