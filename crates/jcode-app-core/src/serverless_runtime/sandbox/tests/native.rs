//! Ordinary serverless chat, the real gateway and agent loop, a synthetic
//! verifier and provider, and independently observable device and guest peers.
use super::*;
use jcode_serverless::gateway::{CAP_ENV_SANDBOX_V1, CAPABILITIES_HEADER};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Driver {
    pub(super) steps: Mutex<VecDeque<(&'static str, Value)>>,
    pub(super) observed: Mutex<Vec<String>>,
    pub(super) before_list: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    offered: Mutex<Vec<bool>>,
    serial: AtomicUsize,
}

#[async_trait]
impl Provider for Driver {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let env = tools
            .iter()
            .find(|t| t.name == "env")
            .context("missing env")?;
        let actions = &env.input_schema["properties"]["action"]["enum"];
        let managed = actions == &json!(["list", "switch", "wait", "sandbox"]);
        ensure!(managed || actions == &json!(["list", "switch", "wait"]));
        self.offered.lock().unwrap().push(managed);
        self.observed
            .lock()
            .unwrap()
            .push(serde_json::to_string(messages.last().unwrap())?);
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

async fn laptop(session: &str, calls: Arc<AtomicUsize>) {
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
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(frame["working_dir"], "/work/repo");
                    json!({"type":"result","id":id,"output":"device-output"})
                }
                _ => panic!("unexpected device request"),
            };
            writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
    });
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
