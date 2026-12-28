//! Ordinary serverless chat, the real gateway and agent loop, a synthetic
//! verifier and provider, and independently observable device and guest peers.
use super::*;
use jcode_serverless::gateway::{CAP_ENV_SANDBOX_V1, CAPABILITIES_HEADER};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Driver {
    pub(super) steps: Mutex<VecDeque<(&'static str, Value)>>,
    pub(super) observed: Mutex<Vec<String>>,
    pub(super) capture_history: bool,
    pub(super) before_list: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    pub(super) offered: Mutex<Vec<bool>>,
    pub(super) native_guidance: Mutex<Vec<bool>>,
    pub(super) sandbox_only: Mutex<Vec<bool>>,
    pub(super) serial: AtomicUsize,
    pub(super) pause_after_first: Option<Arc<tokio::sync::Barrier>>,
}

#[async_trait]
impl Provider for Driver {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let env = tools
            .iter()
            .find(|t| t.name == "env")
            .context("missing env")?;
        let actions = &env.input_schema["properties"]["action"]["enum"];
        let sandbox_only = actions == &json!(["list", "status", "sandbox"]);
        self.sandbox_only.lock().unwrap().push(sandbox_only);
        if sandbox_only {
            ensure!(env.description.contains("no device access"));
            ensure!(!env.description.contains("jcode server share"));
            ensure!(env.input_schema["properties"].get("name").is_none());
            ensure!(
                env.input_schema["properties"]
                    .get("timeout_seconds")
                    .is_none()
            );
        }
        let managed =
            actions == &json!(["list", "status", "switch", "wait", "sandbox"]) || sandbox_only;
        ensure!(managed || actions == &json!(["list", "status", "switch", "wait"]));
        self.offered.lock().unwrap().push(managed);
        self.native_guidance
            .lock()
            .unwrap()
            .push(system.contains(worker::DEVICE_RECOVERY));
        // A system reminder can follow a receipt in the same provider call.
        // Privacy assertions must inspect the entire provider input.
        self.observed.lock().unwrap().push(if self.capture_history {
            serde_json::to_string(messages)?
        } else {
            serde_json::to_string(messages.last().unwrap())?
        });
        if self.serial.load(Ordering::SeqCst) == 1
            && let Some(gate) = &self.pause_after_first
        {
            gate.wait().await;
            gate.wait().await;
        }
        let call = self.steps.lock().unwrap().pop_front();
        let events = if let Some((name, mut input)) = call {
            if name == "env" && input["action"] == "list" {
                let gate = self.before_list.lock().unwrap().take();
                if let Some(gate) = gate {
                    gate.wait().await; // Previous tool result received.
                    gate.wait().await; // Device change visible to the gateway.
                }
            }
            let index = self.serial.fetch_add(1, Ordering::SeqCst);
            input["intent"] = "Check workspace selection".into();
            vec![
                StreamEvent::ToolUseStart {
                    id: format!("route_{index}"),
                    name: name.into(),
                },
                StreamEvent::ToolInputDelta(input.to_string()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        } else {
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
    fn name(&self) -> &str {
        "mock-native"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self::default())
    }
}

pub(super) async fn laptop(session: &str, calls: Arc<AtomicUsize>) -> tokio::task::AbortHandle {
    let (channel, peer) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(channel);
    let _closed = remote_exec::attach_named_session_worker_stream(
        session,
        Some("laptop".into()),
        Some("origin".into()),
        read,
        write,
        Some("/work/repo".into()),
    )
    .await;
    serve_laptop(peer, calls, false)
}

pub(super) async fn upgraded_laptop(
    addr: std::net::SocketAddr,
    id: &str,
    grant: &str,
    scope: &str,
    calls: Arc<AtomicUsize>,
    lose_receipt: bool,
) -> Result<tokio::task::AbortHandle> {
    use jcode_serverless::gateway::{
        CAP_EXEC_WORKER_V1, CAP_PROBE_ENV_V1, ENV_NAME_HEADER, WORKDIR_HEADER,
        WORKER_UPGRADE_PROTOCOL,
    };
    let mut peer = BufReader::new(tokio::net::TcpStream::connect(addr).await?);
    peer.get_mut().write_all(format!(
        "POST /v1/sessions/{id}/worker HTTP/1.1\r\nHost: {addr}\r\n\
         {GRANT_HEADER}: {grant}\r\n{CAPABILITIES_HEADER}: {CAP_EXEC_WORKER_V1},{CAP_PROBE_ENV_V1}\r\n\
         {WORKDIR_HEADER}: /work/repo\r\n{ENV_NAME_HEADER}: laptop\r\n\
         Upgrade: {WORKER_UPGRADE_PROTOCOL}\r\nConnection: Upgrade\r\n\r\n"
    ).as_bytes()).await?;
    let mut line = String::new();
    peer.read_line(&mut line).await?;
    ensure!(line.starts_with("HTTP/1.1 101 "), "worker upgrade failed");
    loop {
        line.clear();
        ensure!(peer.read_line(&mut line).await? > 0, "truncated upgrade");
        if line == "\r\n" {
            break;
        }
    }
    ensure!(
        matches!(
            remote_exec::wait_for_env(scope, Some("laptop"), Duration::from_secs(2)).await,
            remote_exec::EnvWaitOutcome::Online(_)
        ),
        "worker not attached"
    );
    Ok(serve_laptop(peer.into_inner(), calls, lose_receipt))
}

fn serve_laptop(
    peer: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    calls: Arc<AtomicUsize>,
    lose_receipt: bool,
) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(peer);
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let frame: Value = serde_json::from_str(&line).unwrap();
            let id = &frame["id"];
            let response = match frame["type"].as_str() {
                Some("probe_env") => {
                    json!({"type":"env_info","id":id,"info":{"os":"linux","arch":"test","working_dir":"/work/repo"}})
                }
                Some("call") => {
                    assert_eq!(frame["working_dir"], "/work/repo");
                    assert!(!line.contains("jcgit_") && !line.contains("GIT_CONFIG_VALUE_"));
                    if lose_receipt {
                        assert_eq!(frame["name"], "write");
                        calls.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    calls.fetch_add(1, Ordering::SeqCst);
                    json!({"type":"result","id":id,"output":"device-output"})
                }
                _ => panic!("unexpected device request"),
            };
            writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
    }).abort_handle()
}

// Contrast with foreground_worker_eof_after_dispatch_is_a_terminal_session_conflict:
// here every laptop dispatch has a receipt before the connection goes away.
#[tokio::test]
async fn losing_both_streams_between_tools_keeps_the_same_authorized_turn() -> Result<()> {
    disconnect(false).await
}

#[tokio::test]
async fn missing_nested_write_receipt_stops_even_a_sandbox_authorized_turn() -> Result<()> {
    disconnect(true).await
}

async fn disconnect(lose_receipt: bool) -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("disconnect-test"));
    let tenant = TenantId::remote("disconnect-test")?;
    let id = if lose_receipt {
        "session_otter_1770000000000_cafe000000000001"
    } else {
        "session_otter_1770000000000_cafe000000000000"
    };
    let scope = tenant.session_key(id);
    let grant = signer.issue(&tenant, "anthropic", 120);
    let connector = Arc::new(Fixture::default());
    let pool = Arc::new(Pool {
        connector: connector.clone(),
        ..Default::default()
    });
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let driver = Arc::new(Driver {
        pause_after_first: (!lose_receipt).then(|| gate.clone()),
        ..Default::default()
    });
    let first = if lose_receipt {
        (
            "batch",
            json!({"tool_calls":[{"tool":"functions.write","intent":"write once","file_path":"marker","content":"once"}]}),
        )
    } else {
        ("bash", json!({"command":"pwd"}))
    };
    driver.steps.lock().unwrap().extend([
        first,
        ("env", json!({"action":"list"})),
        ("bash", json!({"command":"pwd"})),
        ("env", json!({"action":"sandbox"})),
        ("bash", json!({"command":"pwd"})),
    ]);
    let provider = driver.clone();
    let gateway = super::super::super::start_gateway_with(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer.clone(),
        Arc::new(move |_, _| Ok(provider.clone())),
        Arc::new(|token| {
            Box::pin(async move {
                ensure!(token == "test-account" || token == "account-disconnect-test");
                TenantId::remote("disconnect-test")
            })
        }),
        pool,
    )
    .await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let device = timeout(
        Duration::from_secs(5),
        upgraded_laptop(
            gateway.addr(),
            id,
            grant.expose(),
            &scope,
            calls.clone(),
            lose_receipt,
        ),
    )
    .await??;
    let turn = uuid::Uuid::new_v4().to_string();
    let client = reqwest::Client::builder().no_proxy().build()?;
    let session = format!("http://{}/v1/sessions/{id}", gateway.addr());
    let exercise = async {
        let stream = client
            .post(format!("{session}/turn"))
            .header(GRANT_HEADER, grant.expose())
            .header(TURN_ID_HEADER, &turn)
            .header(STREAM_TURN_HEADER, "1")
            .header(
                CAPABILITIES_HEADER,
                format!("turns.v1,turns.recovery.v1,{CAP_ENV_SANDBOX_V1}"),
            )
            .bearer_auth("test-account")
            .json(&json!({"provider":"anthropic","prompt":"Check which workspace is active"}))
            .send()
            .await?
            .error_for_status()?;
        if lose_receipt {
            use jcode_provider_core::recovery::{TurnStop, turn_stop};
            let body = stream.text().await?;
            assert!(body.contains("409 Conflict"), "{body}");
            assert_eq!(turn_stop(&body), Some(TurnStop::Unknown), "{body}");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(driver.serial.load(Ordering::SeqCst), 1);
            assert_eq!(connector.opens.load(Ordering::SeqCst), 0);
            return Ok::<_, anyhow::Error>(());
        }
        gate.wait().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(connector.opens.load(Ordering::SeqCst), 0);
        drop(stream);
        device.abort();
        while remote_exec::list_envs(&scope).iter().any(|e| e.online) {
            tokio::task::yield_now().await;
        }
        gate.wait().await;
        loop {
            let reply = client
                .get(format!("{session}/turns/{turn}/result"))
                .header(GRANT_HEADER, grant.expose())
                .send()
                .await?;
            if reply.status() == 202 {
                sleep(Duration::from_millis(30)).await;
                continue;
            }
            assert_eq!(reply.status(), 200);
            let value: Value = reply.json().await?;
            assert_eq!(value["session_id"], id);
            assert_eq!(value["turn_id"], turn);
            assert_eq!(value["response"], "done");
            break;
        }
        // A reminder can follow a tool result in the same model input. Look up
        // each saved receipt by call ID, not by its position in that input.
        let saved: Value = client
            .get(&session)
            .header(GRANT_HEADER, grant.expose())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(saved["last_turn_id"], turn);
        assert_eq!(saved["turns"].as_array().unwrap().len(), 1);
        let receipt = |id: &str| saved_receipt(&saved, id);
        assert!(receipt("route_0").contains("device-output"));
        assert!(receipt("route_1").contains("laptop (active): offline"));
        assert!(receipt("route_1").contains("Environment lost"));
        assert!(receipt("route_1").contains("env action=sandbox"));
        assert!(receipt("route_2").contains("Environment lost"));
        assert!(receipt("route_2").contains("not run"));
        assert!(receipt("route_2").contains("env action=wait"));
        assert!(receipt("route_2").contains("env action=sandbox"));
        assert!(receipt("route_2").contains("Device files are not copied"));
        assert!(!receipt("route_2").contains("outcome unknown"));
        assert!(receipt("route_3").contains("Sandbox online (active)"));
        assert!(receipt("route_4").contains("10001:/home/jcode"));
        assert_eq!(connector.opens.load(Ordering::SeqCst), 1);

        // A phone continuing this exact turn gets neither the desktop's warm
        // workspace selection nor even an all-chats share. No implicit start.
        let (status, share) = devices::register(
            gateway.addr(),
            &signer,
            "disconnect-test",
            "*",
            "other-computer",
            "/other",
            120,
        )
        .await?;
        assert_eq!(status, 101);
        driver.sandbox_only.lock().unwrap().clear();
        driver.steps.lock().unwrap().extend([
            ("env", json!({"action":"list"})),
            (
                "env",
                json!({"action":"wait", "name":"other-computer", "timeout_seconds":1}),
            ),
            ("env", json!({"action":"switch", "name":"other-computer"})),
            ("bash", json!({"command":"pwd"})),
            ("env", json!({"action":"sandbox"})),
            ("bash", json!({"command":"pwd"})),
        ]);
        let phone = uuid::Uuid::new_v4().to_string();
        let accepted = client
            .post(format!("http://{}/v1/mobile/native-turn", gateway.addr()))
            .header(GRANT_HEADER, grant.expose())
            .header(TURN_ID_HEADER, &phone)
            .header(CAPABILITIES_HEADER, "native.continuity.v1")
            .bearer_auth("test-account")
            .json(&json!({"session_id":id,"revision":turn,"content":"Check availability"}))
            .send()
            .await?;
        assert_eq!(accepted.status(), 202);
        assert_eq!(accepted.json::<Value>().await?["turn_id"], phone);
        loop {
            let progress: Value = client
                .get(format!("{session}/continuity"))
                .header(GRANT_HEADER, grant.expose())
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            if progress["state"] == "ready" {
                assert_eq!(progress["revision"], phone);
                break;
            }
            assert_eq!(progress["state"], "active");
            assert_eq!(progress["active_turn_id"], phone);
            sleep(Duration::from_millis(30)).await;
        }
        let saved: Value = client
            .get(&session)
            .header(GRANT_HEADER, grant.expose())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(saved["last_turn_id"], phone);
        assert!(
            driver
                .sandbox_only
                .lock()
                .unwrap()
                .iter()
                .all(|offered| *offered)
        );
        for id in ["route_5", "route_6", "route_7"] {
            let result = saved_receipt(&saved, id);
            assert!(result.contains("no device access"), "{id}: {result}");
            assert!(!result.contains("jcode server share") && !result.contains("other-computer"));
        }
        assert!(saved_receipt(&saved, "route_8").contains("not run"));
        assert!(saved_receipt(&saved, "route_9").contains("Sandbox online (active)"));
        assert!(saved_receipt(&saved, "route_10").contains("10001:/home/jcode"));
        assert_eq!(
            share.try_read(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(connector.opens.load(Ordering::SeqCst), 2);
        Ok::<_, anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(15), exercise).await;
    remote_exec::unregister_session_worker(&scope).await;
    remote_exec::unregister_session_worker(&tenant.session_key(&format!("mobile::{id}"))).await;
    result?
}

fn saved_receipt<'a>(saved: &'a Value, id: &str) -> &'a str {
    receipt(&saved["context"]["history"], id)
}

pub(super) fn receipt<'a>(history: &'a Value, id: &str) -> &'a str {
    history
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .unwrap_or_else(|| panic!("missing result for {id}"))["content"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn only_the_agent_can_choose_a_guest_and_devices_remain_separate() -> Result<()> {
    exercise_mixed(false).await
}

pub(super) async fn exercise_mixed(docker: bool) -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("offline-routing"));
    let tenant = TenantId::remote("native-sandbox-test")?;
    let id = uuid::Uuid::new_v4().to_string();
    let scope = tenant.session_key(&id);
    let grant = signer.issue(&tenant, "anthropic", 120);
    let connector = Arc::new(Fixture {
        docker,
        ..Default::default()
    });
    let pool = Arc::new(Pool {
        connector: connector.clone(),
        ..Default::default()
    });
    let driver = Arc::new(Driver::default());
    let provider = driver.clone();
    let gateway = super::super::super::start_gateway_with(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |_, _| Ok(provider.clone())),
        Arc::new(|value| {
            Box::pin(async move {
                ensure!(value == "account-bearer");
                TenantId::remote("native-sandbox-test")
            })
        }),
        pool.clone(),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()?;
    let turn = async |authorized: bool,
                      actions: Vec<(&'static str, Value)>|
           -> Result<Vec<String>> {
        driver.steps.lock().unwrap().extend(actions);
        driver.observed.lock().unwrap().clear();
        driver.offered.lock().unwrap().clear();
        driver.native_guidance.lock().unwrap().clear();
        let mut post = client
            .post(format!("http://{}/v1/sessions/{id}/turn", gateway.addr()))
            .header(GRANT_HEADER, grant.expose())
            .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
            .header(STREAM_TURN_HEADER, "1");
        if authorized {
            post = post.bearer_auth("account-bearer").header(
                CAPABILITIES_HEADER,
                format!("turns.v1,{CAP_ENV_SANDBOX_V1}"),
            );
        }
        let text = post
            .json(&json!({"provider":"anthropic","prompt":"Inspect the workspace"}))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        ensure!(
            text.contains("200 OK") && text.contains("done") && !text.contains("account-bearer"),
            "{text}"
        );
        ensure!(driver.steps.lock().unwrap().is_empty());
        ensure!(
            driver
                .native_guidance
                .lock()
                .unwrap()
                .iter()
                .all(|v| *v == authorized),
            "native recovery prompt must be turn-scoped"
        );
        ensure!(
            driver
                .offered
                .lock()
                .unwrap()
                .iter()
                .all(|v| *v == authorized)
        );
        Ok(driver.observed.lock().unwrap().clone())
    };
    let list = || ("env", json!({"action":"list"}));
    let connect = || ("env", json!({"action":"sandbox"}));
    let operation = |op: &str| ("env", json!({"action":"sandbox","operation":op}));
    let switch = || ("env", json!({"action":"switch","name":"laptop"}));
    let shell = || {
        (
            "bash",
            json!({"command": r#"printf '%s:%s' "$(id -u)" "$PWD""#}),
        )
    };
    let opens = || connector.opens.load(Ordering::SeqCst);
    let devices = Arc::new(AtomicUsize::new(0));

    turn(true, vec![]).await?;
    let seen = turn(
        true,
        vec![
            list(),
            operation("status"),
            shell(),
            operation("delete"),
            ("env", json!({"action":"start"})),
        ],
    )
    .await?;
    assert!(
        seen[1].contains("No execution environment") && seen[3].contains("action=sandbox"),
        "{seen:?}"
    );
    assert!(pool.accounts.lock().unwrap().is_empty());
    assert_eq!(opens(), 0);
    laptop(&scope, devices.clone()).await;
    // The laptop must see neither the sibling of an invalid batch nor the
    // next command following a failed explicit isolation request.
    let mixed = (
        "batch",
        json!({"tool_calls":[
            {"tool":"bash","intent":"check cwd","command":"pwd"},
            {"tool":"functions.env","intent":"request isolation","action":"sandbox"}
        ]}),
    );
    let seen = turn(true, vec![mixed]).await?;
    assert!(seen[1].contains("Call env separately"), "{seen:?}");
    assert!(pool.accounts.lock().unwrap().is_empty());
    connector.reject.store(true, Ordering::SeqCst);
    let seen = turn(
        true,
        vec![connect(), shell(), operation("status"), switch()],
    )
    .await?;
    assert!(
        seen[1].contains("declined admission")
            && seen[2].contains("action=sandbox")
            && seen[3].contains("selected but offline"),
        "{seen:?}"
    );
    assert_eq!(opens(), 0);
    assert_eq!(devices.load(Ordering::SeqCst), 0);
    connector.reject.store(false, Ordering::SeqCst);
    let seen = turn(
        true,
        vec![list(), connect(), shell(), switch(), shell(), connect()],
    )
    .await?;
    assert!(
        seen[1].contains("laptop (active)") && seen[2].contains("Sandbox online"),
        "{seen:?}"
    );
    assert!(
        seen[3].contains("10001:/home/jcode") && seen[5].contains("device-output"),
        "{seen:?}"
    );
    assert_eq!(opens(), 1);
    assert_eq!(devices.load(Ordering::SeqCst), 1);
    // A reconnect, or a grant without this turn's account proof, must never
    // transfer workspace access to the device or inherit the warm channel.
    laptop(&scope, devices.clone()).await;
    let seen = turn(false, vec![shell()]).await?;
    assert!(seen[1].contains("fresh authenticated turn"), "{seen:?}");
    let seen = turn(
        true,
        vec![operation("status"), operation("release"), shell()],
    )
    .await?;
    assert!(
        seen[1].contains("Sandbox online")
            && seen[2].contains("Released")
            && seen[3].contains("action=sandbox"),
        "{seen:?}"
    );
    remote_exec::unregister_session_worker(&scope).await;
    laptop(&scope, devices.clone()).await;
    let seen = turn(true, vec![shell(), switch(), shell()]).await?;
    assert!(
        seen[1].contains("action=sandbox") && seen[3].contains("device-output"),
        "{seen:?}"
    );
    assert_eq!(opens(), 1);
    assert_eq!(devices.load(Ordering::SeqCst), 2);
    assert!(!worker::selected(&scope));
    remote_exec::unregister_session_worker(&scope).await;
    Ok(())
}
