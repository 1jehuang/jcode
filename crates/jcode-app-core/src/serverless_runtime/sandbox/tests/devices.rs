//! Exercise the mobile HTTP adapter, real agent loop, restricted local worker
//! and sandbox together. The fixture is bound to loopback and temporary roots.
use super::*;
use jcode_serverless::gateway::{
    CAP_ENV_STATUS_V1, CAPABILITIES_HEADER, ENV_NAME_HEADER, MOBILE_DEVICE_PATH,
    MOBILE_DEVICE_PROTOCOL, MOBILE_SHARE_HEADER, WORKDIR_HEADER,
};
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio_util::task::AbortOnDropHandle;

pub(super) async fn register(
    addr: SocketAddr,
    signer: &TenantGrantSigner,
    owner: &str,
    scope: &str,
    name: &str,
    cwd: &str,
    ttl: u64,
) -> Result<(u16, TcpStream)> {
    let grant = signer.issue(&TenantId::remote(owner)?, "worker", ttl);
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(format!(
        "POST {MOBILE_DEVICE_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n\
         Upgrade: {MOBILE_DEVICE_PROTOCOL}\r\n{GRANT_HEADER}: {}\r\nAuthorization: Bearer account-{owner}\r\n\
         {CAPABILITIES_HEADER}: {CAP_ENV_STATUS_V1}\r\n{ENV_NAME_HEADER}: {name}\r\n\
         {WORKDIR_HEADER}: {cwd}\r\n{MOBILE_SHARE_HEADER}: {scope}\r\n\r\n",
        grant.expose()
    ).as_bytes()).await?;
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        ensure!(reader.read_line(&mut headers).await? > 0);
    }
    let status = headers
        .split_whitespace()
        .nth(1)
        .context("missing status")?
        .parse()?;
    Ok((status, reader.into_inner()))
}

#[tokio::test]
async fn one_mobile_chat_can_opt_in_without_borrowing_other_accounts_or_chats() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("test-device-authorization"));
    let driver = Arc::new(native::Driver::default());
    let provider = driver.clone();
    let guest = Arc::new(Fixture::default());
    let pool = Arc::new(Pool {
        connector: guest.clone(),
        ..Default::default()
    });
    let gateway = super::super::super::start_gateway_with(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer.clone(),
        Arc::new(move |_, _| Ok(provider.clone())),
        Arc::new(|value| {
            Box::pin(async move {
                TenantId::remote(value.strip_prefix("account-").context("not an account")?)
            })
        }),
        pool.clone(),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()?;
    let addr = gateway.addr();
    let post = |owner: &str, path: &str| {
        let grant = signer.issue(&TenantId::remote(owner).unwrap(), "anthropic", 120);
        client
            .post(format!("http://{addr}/v1/mobile/{path}"))
            .header(GRANT_HEADER, grant.expose())
    };
    let create = async |owner: &str| -> Result<String> {
        let response: Value = post(owner, "cloud")
            .json(&json!({"req":"create_session"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response["event"]["session"]["session_id"]
            .as_str()
            .context("create failed")?
            .to_owned())
    };
    let history = async |owner: &str, id: &str, request: &str| -> Result<Value> {
        let response: Value = post(owner, "cloud")
            .json(&json!({"req":request,"session_id":id}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response["execution_environments"].clone())
    };
    let turn = async |owner: &str,
                      id: &str,
                      actions: Vec<(&'static str, Value)>|
           -> Result<(String, Vec<Value>)> {
        driver.steps.lock().unwrap().extend(actions);
        driver.observed.lock().unwrap().clear();
        let token = uuid::Uuid::new_v4().to_string();
        let body = post(owner,"turn").bearer_auth(format!("account-{owner}"))
            .header(TURN_ID_HEADER, &token).header(STREAM_TURN_HEADER,"1")
            .json(&json!({"req":"send_message","session_id":id,"content":"Inspect the selected workspace"}))
            .send().await?.error_for_status()?.text().await?;
        ensure!(
            body.contains("200 OK")
                && body.contains("done")
                && !body.contains(&format!("account-{owner}")),
            "{body}"
        );
        ensure!(driver.steps.lock().unwrap().is_empty());
        let seen = driver.observed.lock().unwrap().join("\n");
        let mut snapshots = vec![];
        let mut end = None;
        for data in body.lines().filter_map(|l| l.strip_prefix("data: ")) {
            let frame: Value = serde_json::from_str(data)?;
            if frame["type"] == "end" {
                let result: Value =
                    serde_json::from_str(frame["body"].as_str().context("end body")?)?;
                end = Some(result["execution_environments"].clone());
            } else if let Some(rows) = frame.get("execution_environments") {
                ensure!(rows.is_array() && frame["seq"].is_u64());
                snapshots.push(rows.clone());
            }
        }
        let end = end.context("missing end event")?;
        assert_eq!(snapshots.last(), Some(&end));
        let result = |account: &str| {
            let grant = signer.issue(&TenantId::remote(account).unwrap(), "anthropic", 120);
            client
                .get(format!(
                    "http://{addr}/v1/sessions/{id}/turns/{token}/result"
                ))
                .header(GRANT_HEADER, grant.expose())
        };
        let header = "X-Jcode-Execution-Environments";
        let replay: Value = result(owner)
            .header(header, "1")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(replay["execution_environments"], end);
        let legacy: Value = result(owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(legacy.get("execution_environments").is_none());
        let other = if owner == "alice" { "bob" } else { "alice" };
        assert_eq!(
            result(other).header(header, "1").send().await?.status(),
            404
        );
        Ok((seen, snapshots))
    };
    let alice = create("alice").await?;
    let other = create("alice").await?;
    let bob = create("bob").await?;
    let share =
        async |owner: &str, scope: &str, name: &str| -> Result<AbortOnDropHandle<Result<()>>> {
            let directory = root.path().join(format!("{owner}-files"));
            std::fs::create_dir_all(&directory)?;
            std::fs::write(directory.join("owner.txt"), format!("from-{owner}-device"))?;
            let cwd = directory.canonicalize()?.to_str().unwrap().to_owned();
            let (status, stream) = register(addr, &signer, owner, scope, name, &cwd, 120).await?;
            ensure!(status == 101, "{status}");
            let owner = owner.to_owned();
            let scope = scope.to_owned();
            Ok(AbortOnDropHandle::new(tokio::spawn(async move {
                remote_exec::serve_test_share(stream, &owner, &scope, &cwd).await
            })))
        };
    let list = || ("env", json!({"action":"list"}));
    let status = |name: &str| ("env", json!({"action":"status","name":name}));
    let select = |name: &str| ("env", json!({"action":"switch","name":name}));
    let read = || ("read", json!({"file_path":"owner.txt"}));
    let device = share("alice", &alice, "desk").await?;
    let _bob = share("bob", "*", "desk").await?;
    let _private = share("alice", &alice, "only-alice").await?;
    assert_eq!(
        register(addr, &signer, "alice", "*", "Desk", "/untrusted", 120)
            .await?
            .0,
        409
    );
    let (seen, rows) = turn(
        "alice",
        &alice,
        vec![("env", json!({"action":"status"})), read()],
    )
    .await?;
    assert!(
        seen.contains("- desk: online")
            && seen.contains("- only-alice: online")
            && seen.contains("CPU:")
            && seen.contains("No execution environment")
            && !seen.contains("from-alice-device"),
        "{seen}"
    );
    assert_eq!(rows, [json!([])], "checking status is not a visit");
    assert!(pool.accounts.lock().unwrap().is_empty());
    assert_eq!(guest.opens.load(Ordering::SeqCst), 0);
    // A live laptop does not enable cold tools, even inside a batch.
    let (seen, rows) = turn(
        "alice",
        &alice,
        vec![
            list(),
            (
                "batch",
                json!({"tool_calls":[
        {"tool":"env","intent":"switch","action":"switch","name":"desk"},
        {"tool":"read","intent":"check","file_path":"owner.txt"}]}),
            ),
            read(),
        ],
    )
    .await?;
    assert!(
        seen.contains("only-alice: online") && seen.contains("No execution environment"),
        "{seen}"
    );
    assert!(!seen.contains("from-alice-device") && !seen.contains("alice-files"));
    assert_eq!(rows, [json!([])], "listing never marks a device as used");
    let (denied, rows) = turn(
        "alice",
        &other,
        vec![list(), status("desk"), select("desk"), read()],
    )
    .await?;
    assert!(
        denied.contains("not available") && !denied.contains("CPU:"),
        "{denied}"
    );
    assert!(
        !denied.contains("only-alice") && !denied.contains("from-alice-device"),
        "{denied}"
    );
    assert!(denied.contains("No execution environment") && denied.contains(&other));
    assert_eq!(rows, [json!([])], "a failed switch is not a visit");
    let (seen, rows) = turn("bob", &bob, vec![list(), select("desk"), read()]).await?;
    assert!(
        seen.contains("from-bob-device")
            && !seen.contains("only-alice")
            && !seen.contains("from-alice-device"),
        "{seen}"
    );
    let desk = json!({"kind":"device","name":"desk","state":"idle"});
    assert_eq!(rows.last(), Some(&json!([desk])));
    assert_eq!(guest.opens.load(Ordering::SeqCst), 0);
    // Warm sandbox and a shared laptop in the same chat, including reuse.
    let sandbox = || ("env", json!({"action":"sandbox"}));
    let coordinator = turn(
        "alice",
        &alice,
        vec![
            sandbox(),
            ("bash", json!({"command":"pwd"})),
            (
                "env",
                json!({"action":"wait","name":"desk","timeout_seconds":1}),
            ),
            select("desk"),
            status("only-alice"),
            read(),
            list(),
            sandbox(),
            select("desk"),
            read(),
        ],
    );
    // Bind to the guest while the coordinator's first command is in flight.
    // Later switching the coordinator to a laptop must not redirect this child.
    let parent = TenantId::remote("alice")?.session_key(&format!("mobile::{alice}"));
    let child = format!("gateway-swarm:::{}", uuid::Uuid::new_v4());
    let bind = async {
        loop {
            if let Ok(binding) = remote_exec::bind_swarm_child(&parent, &child) {
                return binding;
            }
            sleep(Duration::from_millis(5)).await;
        }
    };
    let (result, binding) = tokio::join!(coordinator, timeout(Duration::from_secs(5), bind));
    let (seen, rows) = result?;
    let binding = binding?;
    assert!(
        seen.contains("10001:/home/jcode")
            && seen.contains("CPU:")
            && seen.contains("desk (active)")
            && seen.contains("from-alice-device")
            && !seen.contains("from-bob-device"),
        "{seen}"
    );
    assert_eq!(guest.opens.load(Ordering::SeqCst), 1);
    let both = json!([{"kind":"sandbox","name":"Sandbox 1","state":"idle"}, desk]);
    assert_eq!(rows.last(), Some(&both));
    assert!(
        rows.iter()
            .any(|r| r[0]["state"] == "busy" && r[0]["name"] == "Sandbox 1")
    );
    for req in ["attach_session", "get_history"] {
        assert_eq!(history("alice", &alice, req).await?, both);
        assert_eq!(history("alice", &other, req).await?, json!([]));
        assert_eq!(history("bob", &bob, req).await?, json!([desk]));
    }
    // No coordinator turn or earlier request is holding the activity ledger.
    // A child starts a fresh call and a reattachment must still see it busy.
    let child_ctx = ToolContext {
        session_id: child,
        message_id: "child".into(),
        tool_call_id: "after-parent".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
    };
    let call = remote_exec::execute("bash", json!({"command":"pwd"}), &child_ctx);
    tokio::pin!(call);
    assert!(futures::poll!(&mut call).is_pending());
    let mut busy = both.clone();
    busy[0]["state"] = "busy".into();
    assert_eq!(history("alice", &alice, "get_history").await?, busy);
    let (_, overlap) = turn("alice", &alice, vec![list()]).await?;
    assert_eq!(overlap.last(), Some(&busy));
    assert_eq!(call.await?.output, "10001:/home/jcode");
    drop(binding);
    assert_eq!(history("alice", &alice, "get_history").await?, both);
    // Never auto-select the device OR fall back to the still-warm guest.
    let (cold, rows) = turn("alice", &alice, vec![read()]).await?;
    assert!(
        cold.contains("No execution environment") && !cold.contains("from-alice-device"),
        "{cold}"
    );
    assert_eq!(rows, [both.clone()]);
    // Even a malformed switch cannot leave tools pointing at the laptop.
    for invalid in [
        select(""),
        (
            "env",
            json!({"action":"switch","name":"only-alice","timeout_seconds":1}),
        ),
        (
            "env",
            json!({"action":"switch","name":"only-alice","operation":"connect"}),
        ),
        ("env", json!({"action":"sandbox","name":"desk"})),
    ] {
        let (missing, rows) = turn("alice", &alice, vec![select("desk"), invalid, read()]).await?;
        assert!(
            missing.contains("No execution environment") && !missing.contains("from-alice-device"),
            "{missing}"
        );
        assert_eq!(rows.last(), Some(&both), "bad arguments are not a visit");
    }
    let (_, rows) = turn("alice", &alice, vec![sandbox()]).await?;
    assert_eq!(rows.last(), Some(&both));
    let (cold, _) = turn("alice", &alice, vec![("bash", json!({"command":"pwd"}))]).await?;
    assert!(cold.contains("No execution environment") && !cold.contains("10001:/home/jcode"));
    assert_eq!(guest.opens.load(Ordering::SeqCst), 1);
    drop(device);
    let (seen, _) = turn("alice", &alice, vec![select("desk"), read()]).await?;
    assert!(!seen.contains("from-alice-device") && !seen.contains("from-bob-device"));
    let mut offline = both.clone();
    offline[1]["state"] = "offline".into();
    assert_eq!(history("alice", &alice, "attach_session").await?, offline);
    let _again = share("alice", &alice, "desk").await?;
    assert_eq!(history("alice", &alice, "get_history").await?, both);
    // The sole share disconnects after replying to the first tool. Its warning must not
    // masquerade as an online device or hide the scoped recovery command.
    let (status, mut socket) =
        register(addr, &signer, "alice", &other, "solo", "/fixture", 120).await?;
    assert_eq!(status, 101);
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    *driver.before_list.lock().unwrap() = Some(gate.clone());
    let solo_offline = json!([{"kind":"device","name":"solo","state":"offline"}]);
    let peer = async {
        let mut line = String::new();
        BufReader::new(&mut socket).read_line(&mut line).await?;
        let call: Value = serde_json::from_str(&line)?;
        assert_eq!(call["name"], "read");
        let reply = json!({"type":"result", "id":call["id"], "output":"solo-reply"});
        socket.write_all(format!("{reply}\n").as_bytes()).await?;
        // Reading the reply and observing EOF are separate events. Delay FIN
        // until the reply is consumed, then wait for the gateway, not a timer.
        gate.wait().await;
        socket.shutdown().await?;
        drop(socket);
        while history("alice", &other, "get_history").await? != solo_offline {
            sleep(Duration::from_millis(5)).await;
        }
        gate.wait().await;
        Ok::<_, anyhow::Error>(())
    };
    let check = turn(
        "alice",
        &other,
        vec![select("solo"), read(), list(), read()],
    );
    let ((seen, rows), ()) = timeout(Duration::from_secs(5), async {
        tokio::try_join!(check, peer)
    })
    .await??;
    assert!(seen.contains("solo-reply"), "{seen}");
    assert!(seen.contains("selected connection lost"), "{seen}");
    assert!(
        seen.contains(&format!("jcode server share --session {other}")),
        "{seen}"
    );
    assert!(
        !seen.contains("Shared computers (switch explicitly"),
        "{seen}"
    );
    assert_eq!(rows.last(), Some(&solo_offline));
    assert_eq!(history("alice", &alice, "clear").await?, json!([]));
    assert_eq!(history("alice", &alice, "get_history").await?, json!([]));
    Ok(())
}
