//! Drive an opt-in phone turn through the real gateway, agent, device switch,
//! and two commands on the same warm sandbox, then disconnect GitHub.
use super::*;
use jcode_serverless::gateway::{CAP_SANDBOX_GITHUB_V1, CAPABILITIES_HEADER};

#[tokio::test]
async fn github_only_reaches_private_commands_for_the_authorized_turn() -> Result<()> {
    exercise(false).await
}

#[tokio::test]
async fn github_on_live_computer_message_only_reaches_its_sandbox() -> Result<()> {
    exercise(true).await
}

async fn exercise(computer: bool) -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("test-github"));
    let tenant = TenantId::remote("git-owner")?;
    let grant = signer.issue(&tenant, "anthropic", 120);
    let driver = Arc::new(native::Driver {
        capture_history: true,
        ..Default::default()
    });
    let provider = driver.clone();
    let guest = Arc::new(Fixture::default());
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
        Arc::new(Pool {
            connector: guest.clone(),
            ..Default::default()
        }),
    )
    .await?;
    let addr = gateway.addr();
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()?;
    let health = client
        .get(format!("{base}/health"))
        .send()
        .await?
        .text()
        .await?;
    assert!(health.contains(CAP_SANDBOX_GITHUB_V1));
    if computer {
        let id = "session_otter_1770000000000_cafe000000000123";
        let command = uuid::Uuid::new_v4().to_string();
        let token = "gho_example_access_fixture_only";
        let account = "account-git-owner";
        let calls = Arc::new(AtomicUsize::new(0));
        let laptop = native::upgraded_laptop(
            addr,
            id,
            grant.expose(),
            &tenant.session_key(id),
            calls.clone(),
            false,
        )
        .await?;
        let relay = client
            .post(format!("{base}/v1/mobile/github/relay"))
            .bearer_auth(account)
            .header(CAPABILITIES_HEADER, "sandbox.github.relay.v1")
            .json(&json!({
                "github":{"token":token,"login":"relay-user","id":456},
                "request":{"session_id":id,"command_id":command}
            }))
            .send()
            .await?;
        assert_eq!(relay.status(), 202);
        let shell = || ("bash", json!({"command":"git remote -v"}));
        driver.steps.lock().unwrap().extend([
            shell(),
            ("env", json!({"action":"sandbox"})),
            shell(),
        ]);
        for linked in [true, false] {
            let mut request = client
                .post(format!("{base}/v1/sessions/{id}/turn"))
                .header(GRANT_HEADER, grant.expose())
                .bearer_auth(account)
                .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
                .header(CAPABILITIES_HEADER, "turns.v1,env.sandbox.v1");
            if linked {
                request = request.header("x-jcode-mobile-command", &command);
            } else {
                driver.steps.lock().unwrap().push_back(shell());
            }
            let reply = request
                .json(&json!({"provider":"anthropic","prompt":"Check GitHub"}))
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            assert!(!reply.contains("jcgit_") && !reply.contains(token));
        }
        laptop.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(guest.opens.load(Ordering::SeqCst), 1);
        let commands = guest.guest_commands.lock().unwrap();
        assert_eq!(commands.len(), 2);
        assert!(commands[0].contains("jcgit_") && commands[0].contains("456+relay-user@"));
        assert!(!commands[0].contains(token) && !commands[0].contains(account));
        assert_eq!(commands[1], "git remote -v");
        let observed = driver.observed.lock().unwrap().join("\n");
        assert!(observed.contains("GitHub is linked") && observed.contains("device-output"));
        for private in [token, account, &command, "jcgit_", "GIT_CONFIG_VALUE_"] {
            assert!(!observed.contains(private));
        }
        return Ok(());
    }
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
        .context("missing session")?;
    let request = json!({"req":"send_message","session_id":id,"content":"Check GitHub"});
    let canary = "github_pat_synthetic_canary_only_for_this_mobile_test";
    let envelope =
        json!({"github":{"token":canary,"login":"dev-owner","id":123},"request":request});
    let post = |account: &str, caps: &str, body: &Value| {
        client
            .post(format!("{base}/v1/mobile/turn"))
            .header(GRANT_HEADER, grant.expose())
            .bearer_auth(account)
            .header(CAPABILITIES_HEADER, caps)
            .header(STREAM_TURN_HEADER, "1")
            .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
            .json(body)
    };
    let owner = "account-git-owner";
    let caps = "turns.v1, sandbox.github.v1";
    for (account, caps, body, code) in [
        ("account-other", caps, &envelope, 403),
        (owner, "turns.v1,sandbox.github.v10", &envelope, 400),
        (owner, caps, &request, 400),
    ] {
        let reply = post(account, caps, body).send().await?;
        assert_eq!(reply.status(), code);
        assert!(!reply.text().await?.contains(canary));
    }
    assert_eq!(guest.opens.load(Ordering::SeqCst), 0);
    let (status, mut laptop) =
        devices::register(addr, &signer, "git-owner", id, "desk", "/work", 120).await?;
    assert_eq!(status, 101);
    let sandbox = || ("env", json!({"action":"sandbox"}));
    let shell = || ("bash", json!({"command":"git remote -v"}));
    driver.steps.lock().unwrap().extend([
        sandbox(),
        shell(),
        ("env", json!({"action":"switch","name":"desk"})),
        shell(),
        sandbox(),
        shell(),
    ]);
    let device = async {
        let mut line = String::new();
        BufReader::new(&mut laptop).read_line(&mut line).await?;
        let frame: Value = serde_json::from_str(&line)?;
        assert_eq!(frame["input"]["command"], "git remote -v");
        assert!(
            !line.contains(canary)
                && !line.contains("jcgit_")
                && !line.contains("account-git-owner")
        );
        let reply = json!({"type":"result","id":frame["id"],"output":"device-ok"});
        laptop.write_all(format!("{reply}\n").as_bytes()).await?;
        Ok::<_, anyhow::Error>(())
    };
    let (reply, ()) = timeout(Duration::from_secs(20), async {
        tokio::try_join!(
            async {
                Ok(post(owner, caps, &envelope)
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?)
            },
            device
        )
    })
    .await??;
    let commands = guest.guest_commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 2);
    assert_ne!(commands[0], commands[1]);
    let observed = driver.observed.lock().unwrap().join("\n");
    assert!(observed.contains("GitHub is linked"));
    assert!(observed.contains("device-ok"));
    assert!(observed.contains("env: [redacted] [redacted]"));
    assert!(!observed.contains("jcgit_"));
    let history = client
        .post(format!("{base}/v1/mobile/cloud"))
        .header(GRANT_HEADER, grant.expose())
        .json(&json!({"req":"get_history","session_id":id}))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(history.contains("Check GitHub"));
    for command in &commands {
        assert!(!command.contains(canary) && !command.contains(owner));
        assert!(
            command.contains("123+dev-owner@users.noreply.github.com")
                && command.ends_with("\ngit remote -v")
        );
        let ticket = &command.split_once("jcgit_").unwrap().1[..32];
        for text in [&reply, &observed, &history] {
            assert!(
                !text.contains(canary)
                    && !text.contains(ticket)
                    && !text.contains("GIT_CONFIG_VALUE_")
            );
        }
        let result = client
            .get(format!(
                "{base}/v1/sandbox/github/owner/project.git/info/refs?service=git-upload-pack"
            ))
            .bearer_auth(format!("jcgit_{ticket}"))
            .send()
            .await?;
        assert_eq!(result.status(), 403);
    }
    // The next unlinked turn can use the same socket, never the prior ticket.
    driver.steps.lock().unwrap().extend([sandbox(), shell()]);
    let unlinked = post(owner, "turns.v1", &request)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(unlinked.contains("200 OK"));
    assert_eq!(guest.opens.load(Ordering::SeqCst), 1);
    assert_eq!(
        guest.guest_commands.lock().unwrap().last().unwrap(),
        "git remote -v"
    );
    Ok(())
}
