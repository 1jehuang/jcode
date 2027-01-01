use super::*;

mod background;
mod continuity;
mod devices;
mod github;
mod native;
mod owner;
mod voice;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use jcode_serverless::SecretString;
use jcode_serverless::auth_proxy::GRANT_HEADER;
use jcode_serverless::gateway::{STREAM_TURN_HEADER, TURN_ID_HEADER};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn managed_scope_cannot_be_a_device() {
    assert!(worker::managed("account::mobile::session_1"));
    assert!(!worker::managed("account::mobile"));
    assert!(!worker::managed("mobile::session_1"));
    assert!(!jcode_serverless::gateway::valid_session_id(
        "mobile::session_1"
    ));
}

#[tokio::test]
async fn account_identity_outlives_cancelled_start_but_never_crosses_tenants() -> Result<()> {
    let pool = Arc::new(Pool::default());
    let alice = TenantId::remote("alice")?;
    let key = pool.lease(&alice)?.0.key.clone();
    assert_eq!(key.public_key(), pool.lease(&alice)?.0.key.public_key());
    assert_ne!(
        key.public_key(),
        pool.lease(&TenantId::remote("bob")?)?.0.key.public_key()
    );
    Ok(())
}

#[derive(Default)]
struct Fixture {
    opens: AtomicUsize,
    reject: std::sync::atomic::AtomicBool,
    calls: AtomicUsize,
    messages: Mutex<Vec<String>>,
    guest_commands: Arc<Mutex<Vec<String>>>,
    docker: bool,
}

#[async_trait]
impl Connector for Fixture {
    async fn open(
        &self,
        workspace: &MobileWorkspace,
        _key: Arc<PrivateKey>,
    ) -> Result<(Box<dyn Stream>, [u8; 32], std::net::Ipv4Addr)> {
        ensure!(
            !self.reject.load(Ordering::SeqCst),
            "fixture declined admission"
        );
        self.opens.fetch_add(1, Ordering::SeqCst);
        ensure!(workspace.directory() == "/home/jcode");
        if self.docker {
            return Ok((
                ssh::fixture().await?,
                [1; 32],
                std::net::Ipv4Addr::new(192, 0, 2, 1),
            ));
        }
        let (stream, peer) = tokio::io::duplex(65536);
        let commands = self.guest_commands.clone();
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(peer);
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                assert!(!line.contains("account-bearer"));
                let frame: Value = serde_json::from_str(&line).unwrap();
                let id = &frame["id"];
                let result = match frame["type"].as_str() {
                    Some("probe_env") => {
                        json!({"type":"env_info","id":id,"info":{"os":"linux","arch":"test","working_dir":frame["working_dir"]}})
                    }
                    Some("call") => {
                        assert_eq!(frame["name"], "bash");
                        assert_eq!(frame["working_dir"], "/home/jcode");
                        let command = frame["input"]["command"].as_str().unwrap();
                        commands.lock().unwrap().push(command.to_owned());
                        sleep(Duration::from_millis(750)).await;
                        // Model a shell listing its configuration. The relay
                        // ticket must not survive into model-visible output.
                        let output = match command.split_once("jcgit_") {
                            Some((_, s)) => format!(
                                "env: jcgit_{} jcgit_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                &s[..32]
                            ),
                            None => "10001:/home/jcode".to_owned(),
                        };
                        json!({"type":"result","id":id,"output":output})
                    }
                    _ => panic!("bad worker request"),
                };
                writer
                    .write_all(format!("{result}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        Ok((
            Box::new(stream),
            [1; 32],
            std::net::Ipv4Addr::new(192, 0, 2, 1),
        ))
    }
}

#[async_trait]
impl Provider for Fixture {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        ensure!(
            system.starts_with(&system_prompt(false)),
            "unexpected Cloud prompt"
        );
        let step = self.calls.fetch_add(1, Ordering::SeqCst);
        if step <= 4 {
            // No environment, even after the denied tool, batch and list.
            // Only step 4's explicit sandbox call may start a connection.
            assert_eq!(self.opens.load(Ordering::SeqCst), 0);
        }
        self.messages
            .lock()
            .unwrap()
            .push(serde_json::to_string(messages)?);
        ensure!(
            tools.iter().any(|t| t.name == "env"
                && t.description.contains("action=sandbox")
                && t.input_schema["properties"]["action"]["enum"]
                    == json!(["list", "status", "switch", "wait", "sandbox"])),
            "missing mobile env tool"
        );
        ensure!(!tools.iter().any(|t| matches!(
            t.name.as_str(),
            "selfdev" | "browser" | "memory" | "load_tools"
        )));
        ensure!(
            tools.iter().any(|t| !t.defer_loading
                && jcode_message_types::provider_native::is_builtin_local_websearch(t)),
            "Cloud must offer the canonical search tool for provider-native replacement"
        );
        ensure!(
            tools
                .iter()
                .any(|t| t.name == "webfetch" && !t.defer_loading),
            "Cloud cannot defer webfetch behind an unavailable loader"
        );
        let action = match step {
            0 => None,
            1 => Some(("bash", json!({"command":"echo must-not-run"}))),
            2 => Some((
                "batch",
                json!({"tool_calls":[
                    {"tool":"functions.bash","intent":"check background","command":"echo must-not-run","run_in_background":true},
                    {"tool":"read","intent":"check file","file_path":"no-file"},
                    {"tool":"webfetch","intent":"check URL validation","url":"http://127.0.0.1/"},
                    {"tool":"websearch","intent":"check query validation","query":" "}
                ]}),
            )),
            3 => Some(("env", json!({"action":"list"}))),
            4 | 5 => Some(("env", json!({"action":"sandbox"}))),
            6 => Some((
                "bash",
                json!({"command": "sleep 1 && printf '%s:%s' \"$(id -u)\" \"$PWD\""}),
            )),
            _ => None,
        };
        let events = if let Some((name, mut input)) = action {
            input["intent"] = format!("Check step {step}").into();
            vec![
                StreamEvent::ToolUseStart {
                    id: format!("call_{step}"),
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
                StreamEvent::TextDelta(
                    if step == 0 {
                        "cold answer"
                    } else {
                        "workspace answer"
                    }
                    .into(),
                ),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
    fn name(&self) -> &str {
        "mock-cloud"
    }
    fn supports_deferred_tools(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self::default())
    }
}

async fn exercise(docker: bool) -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("test-mobile-cloud"));
    let tenant = TenantId::remote("phone-fixture")?;
    let grant = signer.issue(&tenant, "anthropic", 60);
    let fixture = Arc::new(Fixture {
        docker,
        ..Default::default()
    });
    let pool = Arc::new(Pool {
        connector: fixture.clone(),
        idle: if docker {
            Duration::from_millis(250)
        } else {
            IDLE
        },
        ..Default::default()
    });
    let provider = fixture.clone();
    let gw = super::super::start_gateway_with(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |_, _| Ok(provider.clone())),
        Arc::new(|account| {
            Box::pin(async move {
                TenantId::remote(if account == "account-bearer" {
                    "phone-fixture"
                } else {
                    "different"
                })
            })
        }),
        pool.clone(),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()?;
    let base = format!("http://{}", gw.addr());
    let health = client
        .get(format!("{base}/health"))
        .send()
        .await?
        .text()
        .await?;
    assert!(health.contains("mobile.cloud.v1") && health.contains("mobile.device.v1"));
    let post = |path: &str, body: Value| {
        client
            .post(format!("{base}/v1/mobile/{path}"))
            .header(GRANT_HEADER, grant.expose())
            .json(&body)
    };
    let missing: Value = post(
        "cloud",
        json!({"req":"attach_session", "session_id":"session_exec-missing"}),
    )
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(missing["event"]["code"], "unknown_session");
    let created: Value = post("cloud", json!({"req":"create_session"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["event"]["session"]["session_id"]
        .as_str()
        .with_context(|| format!("{created}"))?;
    let scoped = tenant.session_key(&format!("mobile::{id}"));
    let turn = |content: &str| {
        post(
            "turn",
            json!({"req":"send_message","session_id":id,"content":content}),
        )
        .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
        .header(STREAM_TURN_HEADER, "1")
    };
    assert_eq!(turn("wrong").send().await?.status(), 401);
    assert_eq!(
        turn("wrong").bearer_auth("other").send().await?.status(),
        403
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let first = turn("chat only")
        .bearer_auth("account-bearer")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    ensure!(
        first.contains("cold answer") && first.contains("200 OK"),
        "{first}"
    );
    assert!(pool.accounts.lock().unwrap().is_empty());
    assert!(remote_exec::list_envs(&scoped).is_empty());
    let second = turn("workspace")
        .bearer_auth("account-bearer")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    ensure!(
        second.contains("workspace answer") && second.contains("200 OK"),
        "{second}"
    );
    assert_eq!(fixture.opens.load(Ordering::SeqCst), 1);
    assert!(remote_exec::list_envs(&tenant.session_key(id)).is_empty());
    let seen = fixture.messages.lock().unwrap().clone();
    assert_eq!(seen.len(), 8);
    assert!(seen[1].contains("cold answer"));
    assert!(seen[2].contains("The tool was not run.") && seen[2].contains("action=sandbox"));
    assert!(
        seen[3].matches("action=sandbox").count() >= 3,
        "{}",
        seen[3]
    );
    assert!(!seen[3].contains("started in background"));
    // Both nested calls reached their own input validation before any workspace
    // was selected. Neither the web nor a real sandbox is needed by this test.
    assert!(seen[3].contains("public HTTP"), "{}", seen[3]);
    assert!(seen[3].contains("empty search query"), "{}", seen[3]);
    assert!(seen[4].contains("No execution environment"));
    assert!(seen[5].contains("Sandbox online"));
    assert!(seen[7].contains("10001:/home/jcode"), "{}", seen[7]);
    assert!(!seen.iter().any(|m| m.contains("account-bearer")));
    if !docker {
        assert_eq!(fixture.guest_commands.lock().unwrap().len(), 1);
        assert!(remote_exec::list_envs(&scoped).iter().any(|env| env.online));
        // Only skip the idle wait after the HTTP body has drained. Advancing
        // time in the guest would consume the streaming client's deadline too.
        tokio::time::pause();
        tokio::time::advance(pool.idle).await;
        tokio::time::resume();
    }
    timeout(Duration::from_secs(3), async {
        while !remote_exec::list_envs(&scoped).is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    assert!(
        worker::check(&scoped, "bash")
            .unwrap_err()
            .to_string()
            .contains("action=sandbox")
    );
    let history = post("cloud", json!({"req":"get_history","session_id":id}))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let restored: Value = serde_json::from_str(&history)?;
    assert_eq!(
        restored["execution_environments"],
        json!([{"kind":"sandbox", "name":"Sandbox 1", "state":"offline"}])
    );
    assert!(
        history.contains("cold answer")
            && history.contains("workspace answer")
            && !history.contains("account-bearer")
    );
    Ok(())
}

#[tokio::test]
async fn cold_chat_blocked_nested_tools_explicit_sandbox_reuse_and_cleanup() -> Result<()> {
    exercise(false).await
}

#[tokio::test]
async fn cloud_web_tools_respect_turn_scope_even_in_batch() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let id = "web-scope::mobile::session_restricted";
    let _turn = worker::enter(id, false, true, false);
    let provider: Arc<dyn Provider> = Arc::new(Fixture::default());
    let request: TurnRequest = serde_json::from_value(json!({
        "prompt":"test", "context":{"tool_scope":{"only":["batch"]}}
    }))?;
    let registry = tool_scope::for_turn(provider.clone(), &request).await?;
    let mut session = Session::create_with_id(id.into(), None, None);
    session.use_external_store();
    let agent = Agent::new_with_session(provider, registry, session, None);
    assert_eq!(agent.tool_names().await, ["batch"]);
    for name in ["websearch", "webfetch"] {
        assert!(!remote_exec::routes(name, id));
        let denied = format!("'{name}' is not allowed for this turn");
        let direct = agent.execute_tool(name, json!({})).await.unwrap_err();
        assert!(direct.to_string().contains(&denied), "{direct:#}");
        let nested = agent
            .execute_tool(
                "batch",
                json!({
                    "tool_calls":[{"tool":name, "intent":"check scope"}]
                }),
            )
            .await?;
        assert!(nested.output.contains(&denied), "{}", nested.output);
    }
    assert!(remote_exec::list_envs(id).is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the isolated execution guest Docker fixture"]
async fn pinned_execution_guest_end_to_end() -> Result<()> {
    exercise(true).await?;
    native::exercise_mixed(true).await
}

#[tokio::test]
#[ignore = "requires the isolated execution guest with a Form-capable worker"]
async fn pinned_execution_guest_wire_pair() -> Result<()> {
    crate::tool::remote_exec::benchmark::measure_guest(ssh::fixture().await?, ssh::fixture().await?)
        .await
}
