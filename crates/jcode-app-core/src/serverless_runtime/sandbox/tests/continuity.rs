//! Opt-in acceptance against a real, local Worker/D1, mobile client, AuthProxy,
//! gateway, agent loop, upgraded laptop and host-pinned execution guest. Only
//! the account, model responses, and device tool outputs are synthetic.
use super::*;
use crate::serverless_client::continuity::{Recovery, seed_pending_for_test};
use jcode_env::EnvVarGuard;
use jcode_serverless::auth_proxy::{AuthProxyServer, TenantSecretVault};
use jcode_serverless::gateway::{CAP_ENV_SANDBOX_V1, CAPABILITIES_HEADER};
use std::env::var;
use std::net::SocketAddr;
use std::process::Stdio;

const PROMPT: &str = "Inspect the workspace";
const PHONE: &str = "Check the sandbox from this phone.";
const PHONE_TURNS: usize = 46;

#[tokio::test]
#[ignore = "scripts/serverless/test_continuity.py supplies local fixtures and client"]
async fn original_chat_across_disconnect() -> Result<()> {
    ensure!(var("JCODE_TEST_SESSION")? == "1");
    let id = var("JCODE_CONTINUITY_SESSION_ID")?;
    let tenant = TenantId::remote("test")?;
    let scope = tenant.session_key(&id);
    let result = timeout(Duration::from_secs(160), exercise(&id, &tenant, &scope)).await;
    remote_exec::unregister_session_worker(&scope).await;
    result?
}

async fn exercise(id: &str, tenant: &TenantId, scope: &str) -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new(uuid::Uuid::new_v4().to_string()));
    let grant = signer.issue(tenant, "anthropic", 3600);
    let vault = TenantSecretVault::new();
    vault.insert(tenant, "anthropic", SecretString::new("fixture-only"));
    let bind: SocketAddr = "127.0.0.1:0".parse()?;
    let proxy = AuthProxyServer::start(bind, bind, signer.clone(), vault).await?;
    let token = var("JCODE_CONTINUITY_TOKEN")?;
    let account = token.clone();
    let connector = Arc::new(Fixture {
        docker: true,
        ..Default::default()
    });
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let driver = Arc::new(native::Driver {
        pause_after_first: Some(gate.clone()),
        ..Default::default()
    });
    driver.steps.lock().unwrap().extend([
        ("bash", json!({"command":"pwd"})),
        ("bash", json!({"command":"pwd"})),
        ("env", json!({"action":"sandbox"})),
        (
            "bash",
            json!({"command":"printf saved > .continuity-marker && echo $(id -u):$PWD"}),
        ),
    ]);
    let phone = Arc::new(native::Driver {
        serial: AtomicUsize::new(4),
        ..Default::default()
    });
    phone.steps.lock().unwrap().extend([
        ("env", json!({"action":"list"})),
        ("env", json!({"action":"switch","name":"other-computer"})),
        ("bash", json!({"command":"pwd"})),
        ("env", json!({"action":"sandbox"})),
        ("bash", json!({"command":"test \"$(cat .continuity-marker)\" = saved && echo $(id -u):$PWD:restored"})),
    ]);
    let (desktop, original) = (driver.clone(), id.to_owned());
    let gateway = super::super::super::start_gateway_with(
        bind,
        root.path().into(),
        format!("http://{}", proxy.addr()),
        signer.clone(),
        Arc::new(move |ctx, provider| {
            ensure!(provider == "anthropic");
            if ctx.mobile_workspace(&original).is_some() {
                Ok(phone.clone())
            } else {
                Ok(desktop.clone())
            }
        }),
        Arc::new(move |value| {
            let valid = value == account || value == "account-test";
            Box::pin(async move {
                ensure!(valid);
                TenantId::remote("test")
            })
        }),
        Arc::new(Pool {
            connector: connector.clone(),
            ..Default::default()
        }),
    )
    .await?;
    let addr = gateway.addr();
    let calls = Arc::new(AtomicUsize::new(0));
    let laptop =
        |lose| native::upgraded_laptop(addr, id, grant.expose(), scope, calls.clone(), lose);
    let device = laptop(false).await?;
    // Even a share for *all* direct Cloud chats must be invisible to a
    // continuation. Do not run a tool server for it. Check no work arrives.
    let (status, share) =
        devices::register(addr, &signer, "test", "*", "other-computer", "/other", 200).await?;
    ensure!(status == 101, "share registration {status}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(120))
        .build()?;
    let base = format!("http://{addr}/v1/sessions/{id}");
    let turn = |tid: &str, prompt: &str, context: Value| {
        client
            .post(format!("{base}/turn"))
            .header(GRANT_HEADER, grant.expose())
            .header(TURN_ID_HEADER, tid)
            .header(
                CAPABILITIES_HEADER,
                format!("turns.v1,turns.recovery.v1,{CAP_ENV_SANDBOX_V1}"),
            )
            .bearer_auth(&token)
            .json(&json!({"provider":"anthropic","prompt":prompt,"context":context}))
    };
    let read = async |path: &str| -> Result<Value> {
        Ok(client
            .get(format!("{base}{path}"))
            .header(GRANT_HEADER, grant.expose())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let first = uuid::Uuid::new_v4().to_string();
    let _desktop = [
        EnvVarGuard::set("JCODE_SERVERLESS_URL", format!("http://{addr}")),
        EnvVarGuard::set("JCODE_SERVERLESS_TENANT", tenant.as_key()),
        EnvVarGuard::set("JCODE_SERVERLESS_PROVIDER", "anthropic"),
        EnvVarGuard::set("JCODE_SERVERLESS_GRANT", grant.expose()),
    ];
    {
        let mut local = Session::create_with_id(id.to_owned(), None, None);
        local.provider_key = Some("serverless".into());
        let input = Message::user_with_images(PROMPT, vec![]);
        local.add_message(input.role, input.content);
        local.save()?;
        seed_pending_for_test(&local, &first)?;
    }
    let stream = turn(&first, PROMPT, Value::Null)
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    gate.wait().await;
    ensure!(calls.load(Ordering::SeqCst) == 1 && connector.opens.load(Ordering::SeqCst) == 0);
    let pending = reconcile(id).await?;
    ensure!(pending.active && !pending.changed && pending.warning.is_none());
    let mobile = run_client(addr.port(), &first, async {
        drop(stream);
        device.abort();
        while remote_exec::list_envs(scope).iter().any(|e| e.online) {
            tokio::task::yield_now().await;
        }
        gate.wait().await;
    })
    .await?;
    let snapshot = read("/continuity").await?;
    assert_eq!(snapshot["session_id"], id);
    assert_eq!(snapshot["revision"], mobile);
    assert_eq!(
        snapshot["committed"],
        json!([
            {"turn_id":first,"mobile":false,"prompt":PROMPT,"response":"done"},
            {"turn_id":mobile,"mobile":true,"prompt":PHONE,"response":"done"},
        ])
    );
    let saved = read("").await?;
    check_receipts(&saved)?;
    assert_eq!(connector.opens.load(Ordering::SeqCst), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Natural relay expiry takes longer than the 30s diagnostic interval.
    // Only data-free status echoes and their cancellations may arrive.
    let mut share = BufReader::new(share);
    let mut line = String::new();
    let mut pending = None;
    while let Ok(read) = timeout(Duration::from_millis(30), share.read_line(&mut line)).await {
        ensure!(read? > 0, "unselected share closed");
        let frame: Value = serde_json::from_str(&line)?;
        let id = frame["id"].as_u64().context("missing echo ID")?;
        if frame == json!({"type":"env_ping", "id":id}) {
            assert!(pending.replace(id).is_none());
        } else {
            assert_eq!(frame, json!({"type":"cancel", "id":id}));
            assert_eq!(pending.take(), Some(id));
        }
        line.clear();
    }
    assert!(line.is_empty(), "partial frame on unselected share");
    println!(
        "Verified original turn, definite not-run, explicit guest, denied device access and phone commit"
    );

    // The mobile client made the first commit. Keep the same desktop offline
    // while the gateway commits the rest, with deliberately identical text.
    let mut phone_ids = vec![mobile];
    while phone_ids.len() < PHONE_TURNS {
        let next = uuid::Uuid::new_v4().to_string();
        let response = client
            .post(format!("http://{addr}/v1/mobile/native-turn"))
            .header(GRANT_HEADER, grant.expose())
            .bearer_auth(&token)
            .header(TURN_ID_HEADER, &next)
            .header(CAPABILITIES_HEADER, "native.continuity.v1")
            .json(&json!({"session_id":id,"revision":phone_ids.last().unwrap(),"content":PHONE}))
            .send()
            .await?;
        assert_eq!(response.status(), 202);
        // Poll the passive view only. Never retry an accepted submission.
        timeout(Duration::from_secs(5), async {
            loop {
                let view = read("/continuity").await?;
                if view["state"] == "ready" && view["revision"] == next {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;
        phone_ids.push(next);
    }
    let legacy = read("/continuity").await?;
    assert_eq!(legacy["committed"].as_array().unwrap().len(), 32);
    assert_eq!(
        legacy["committed"][0]["turn_id"],
        phone_ids[PHONE_TURNS - 32]
    );

    // An old desktop cannot clobber the phone turns. Reconcile their visible
    // pairs from the exact chain and require a full gateway history restore.
    let third = uuid::Uuid::new_v4().to_string();
    let post = || turn(&third, "Continue on desktop", Value::Null);
    assert_eq!(post().send().await?.status(), 409);
    let recovered = reconcile(id).await?;
    ensure!(recovered.changed && !recovered.active && recovered.warning.is_none());
    ensure!(
        !reconcile(id).await?.changed,
        "reopening duplicated a reply"
    );
    let restored = Session::load(id)?;
    let visible = restored.messages_for_provider_uncached();
    assert_eq!(visible.len(), 2 * (1 + PHONE_TURNS));
    for (i, turn) in std::iter::once(&first).chain(&phone_ids).enumerate() {
        let prompt = if i == 0 { PROMPT } else { PHONE };
        assert_eq!(
            serde_json::to_value(&visible[2 * i])?["content"][0]["text"],
            prompt
        );
        assert_eq!(
            serde_json::to_value(&visible[2 * i + 1])?["content"][0]["text"],
            "done"
        );
        assert_eq!(
            restored.messages[2 * i + 1].id,
            format!("message_hosted_{turn}_reply")
        );
    }
    println!("Verified all {PHONE_TURNS} phone receipts exactly once after two desktop opens");
    turn(&third, "Continue on desktop", json!({"history":visible}))
        .header("X-Jcode-Continuity-Revision", phone_ids.last().unwrap())
        .send()
        .await?
        .error_for_status()?;
    let saved = read("").await?;
    assert_eq!(saved["last_turn_id"], third);
    assert_eq!(saved["turns"].as_array().unwrap().len(), PHONE_TURNS + 2);
    check_receipts(&saved)?;

    // A later desktop prompt still has only the visible text, not the
    // phone's tools. The relay baseline must recover the full native prefix.
    let fourth = uuid::Uuid::new_v4().to_string();
    let mut echoed = serde_json::to_value(&visible)?;
    echoed.as_array_mut().unwrap().extend([
        json!({"role":"user","content":[{"type":"text","text":"Continue on desktop"}]}),
        json!({"role":"assistant","content":[{"type":"text","text":"done"}]}),
    ]);
    turn(&fourth, "Continue again", json!({"history":echoed}))
        .header("X-Jcode-Continuity-Revision", &third)
        .send()
        .await?
        .error_for_status()?;
    let saved = read("").await?;
    assert_eq!(saved["last_turn_id"], fourth);
    check_receipts(&saved)?;

    // Explicitly return to the laptop. It consumes the write, then drops the
    // receipt. Neither the agent nor an obsolete ready revision can retry it.
    let _device = laptop(true).await?;
    driver.serial.store(9, Ordering::SeqCst);
    driver.steps.lock().unwrap().extend([
        ("env", json!({"action":"switch","name":"laptop"})),
        ("write", json!({"file_path":"marker","content":"once"})),
        ("env", json!({"action":"list"})),
    ]);
    let lost = uuid::Uuid::new_v4().to_string();
    let response = turn(&lost, "Write on the original device", Value::Null)
        .header(STREAM_TURN_HEADER, "1")
        .header("X-Jcode-Continuity-Revision", &fourth)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(response.contains("200 OK"), "{response}");
    let ready = read("/continuity").await?;
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["revision"], lost);
    let saved = read("").await?;
    let history = &saved["context"]["history"];
    assert!(native::receipt(history, "route_10").contains("outcome unknown"));
    assert!(native::receipt(history, "route_11").contains("offline"));
    let refused = client
        .post(format!("http://{addr}/v1/mobile/native-turn"))
        .header(GRANT_HEADER, grant.expose())
        .bearer_auth(&token)
        .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
        .header(CAPABILITIES_HEADER, "native.continuity.v1")
        .json(&json!({"session_id":id,"revision":fourth,"content":"must not run"}))
        .send()
        .await?;
    assert_eq!(refused.status(), 409);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(driver.serial.load(Ordering::SeqCst), 12);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 2);
    println!(
        "Verified stale desktop rejection, full history recovery and lost write receipt with no replay"
    );
    Ok(())
}

async fn reconcile(id: &str) -> Result<crate::serverless_client::continuity::Outcome> {
    let mut local = Session::load(id)?;
    let mut recovery = Recovery::open(&local, "serverless")?.context("missing desktop binding")?;
    let check = recovery.check().await?;
    recovery.apply(&mut local, check)
}

fn check_receipts(saved: &Value) -> Result<()> {
    let messages = saved["context"]["history"]
        .as_array()
        .context("missing history")?;
    let receipt = |i: usize| -> Result<&str> {
        let id = format!("route_{i}");
        let mut rows = messages
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .filter(|b| b["type"] == "tool_result" && b["tool_use_id"] == id);
        let row = rows.next().with_context(|| format!("missing {id}"))?;
        ensure!(rows.next().is_none(), "duplicate {id}");
        row["content"].as_str().context("missing tool result")
    };
    for (i, expected) in [
        (0, "device-output"),
        (1, "Environment lost"),
        (1, "not run"),
        (1, "env action=sandbox"),
        (1, "Device files are not copied"),
        (2, "Sandbox online (active)"),
        (3, "10001:/home/jcode"),
        (4, "no device access"),
        (5, "no device access"),
        (6, "not run"),
        (7, "Sandbox online (active)"),
        (8, "10001:/home/jcode:restored"),
    ] {
        let output = receipt(i)?;
        ensure!(
            output.contains(expected),
            "expected {expected} in route_{i}: {output}"
        );
    }
    ensure!(!receipt(4)?.contains("other-computer"));
    Ok(())
}

async fn run_client(
    port: u16,
    first: &str,
    disconnect: impl Future<Output = ()>,
) -> Result<String> {
    // Only pass the synthetic client settings, never the guest key or pin.
    let mut command = tokio::process::Command::new(var("JCODE_CONTINUITY_CLIENT")?);
    command.env_clear();
    for name in [
        "HOME",
        "TMPDIR",
        "PATH",
        "JCODE_TEST_SESSION",
        "JCODE_NO_TELEMETRY",
        "JCODE_CONTINUITY_SESSION_ID",
        "JCODE_CONTINUITY_TOKEN",
        "JCODE_CONTINUITY_RELAY_PORT",
    ] {
        command.env(name, var(name)?);
    }
    let mut child = command
        .args([
            "--ignored",
            "--nocapture",
            "--exact",
            &var("JCODE_CONTINUITY_CLIENT_TEST")?,
        ])
        .env("JCODE_HOME", PathBuf::from(var("HOME")?).join("phone"))
        .env("JCODE_CONTINUITY_GATEWAY_PORT", port.to_string())
        .env("JCODE_CONTINUITY_ACTIVE_ID", first)
        .env("JCODE_CONTINUITY_PROMPT", PHONE)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut disconnect = Some(disconnect);
    let mut committed = None;
    while let Some(line) = lines.next_line().await? {
        println!("mobile: {line}");
        if line.ends_with("JCODE_CONTINUITY_ACTIVE") {
            disconnect.take().context("duplicate active")?.await;
        } else if let Some((_, id)) = line.split_once("JCODE_CONTINUITY_COMMITTED ") {
            committed = Some(uuid::Uuid::parse_str(id)?.to_string());
        }
    }
    ensure!(
        child.wait().await?.success() && disconnect.is_none(),
        "mobile client did not observe the active turn"
    );
    committed.context("phone did not confirm the exact follow-up")
}
