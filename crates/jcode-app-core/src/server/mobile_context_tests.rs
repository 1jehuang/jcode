use super::*;
use crate::auth::{codex, test_sandbox::AuthTestSandbox};
use crate::message::{Message, ToolDefinition};
use crate::provider::EventStream;
use anyhow::Result;
use jcode_provider_core::ExecutionEnvironment;
use jcode_provider_core::ResolvedCredential::{ApiKey, Oauth};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Route {
    hosted: bool,
    credential: Option<ResolvedCredential>,
    served: Option<&'static str>,
    pinned: Option<&'static str>,
    executor: Option<&'static str>,
    environments: Option<Vec<ExecutionEnvironment>>,
}

#[async_trait::async_trait]
impl Provider for Route {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        panic!("presence cannot start inference")
    }
    fn fork(&self) -> Arc<dyn Provider> {
        panic!("presence cannot use a connection fork")
    }
    fn name(&self) -> &str {
        if self.hosted { "serverless" } else { "openai" }
    }
    fn model(&self) -> String {
        "gpt-future".into()
    }
    fn execution_machine(&self) -> Option<String> {
        self.executor.map(str::to_owned)
    }
    fn execution_environments(&self, _session_id: &str) -> Option<Vec<ExecutionEnvironment>> {
        assert!(self.hosted, "local sessions have no gateway history");
        self.environments.clone()
    }
    fn serving_account_key(&self) -> Option<String> {
        self.served.map(str::to_owned)
    }
    fn active_route_api_method(&self) -> Option<String> {
        self.pinned.map(str::to_owned)
    }
    fn active_resolved_credential(&self) -> Option<ResolvedCredential> {
        self.credential
    }
    fn active_oauth_account_email(&self) -> Option<String> {
        assert!(!self.hosted && self.credential == Some(Oauth));
        Some("effective@example.test".into())
    }
}

fn context(route: Route) -> Value {
    let source = Source {
        id: "context-fixture".into(),
        provider: Some(Arc::new(route)),
        receipts: None,
        cwd: None,
        member_model: Some("stale".into()),
        member_provider: None,
    };
    serde_json::to_value(source.context("laptop")).unwrap()
}

#[test]
fn hosted_execution_environments_are_optional_bounded_and_display_only() {
    let device = json!({"kind":"device","name":"xps14","state":"busy"});
    let sandbox = json!({"kind":"sandbox","name":"Sandbox 1","state":"idle"});
    let mut route = Route {
        hosted: true,
        executor: Some("jcode-cloud"),
        ..Default::default()
    };
    let legacy = context(route.clone());
    assert_eq!(legacy["execution_machine"], "Jcode Cloud");
    assert!(legacy.get("execution_environments").is_none());
    route.environments = Some(Vec::new());
    assert_eq!(context(route.clone())["execution_environments"], json!([]));
    route.environments = Some(
        serde_json::from_value(json!([
            sandbox, {"kind":"device","name":"/private/path","state":"busy"},
            device, {"kind":"device","name":"xps14","state":"offline"},
            {"kind":"sandbox","name":"internal-id","state":"busy"}
        ]))
        .unwrap(),
    );
    let mut expected = legacy.clone();
    expected["execution_environments"] = json!([sandbox, device]);
    assert_eq!(context(route.clone()), expected);
    route.environments = Some(
        serde_json::from_value(json!([
            {"kind":"device","name":"sk-fixture","state":"offline"}
        ]))
        .unwrap(),
    );
    assert_eq!(context(route.clone()), legacy);
    route.environments = Some(
        (1..=40)
            .map(|i| {
                serde_json::from_value(json!({
                    "kind":"sandbox", "name":format!("Sandbox {i}"), "state":"idle"
                }))
                .unwrap()
            })
            .collect(),
    );
    assert_eq!(
        context(route.clone())["execution_environments"]
            .as_array()
            .unwrap()
            .len(),
        32
    );
    route.hosted = false;
    assert!(context(route).get("execution_environments").is_none());
}

#[tokio::test]
async fn hosted_execution_environments_reach_phone_before_output_and_survive_idle_close()
-> Result<()> {
    use crate::serverless_client::{
        SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV,
        SERVERLESS_VAULT_KEYS_ENV,
    };
    use futures::StreamExt;
    use jcode_env::EnvVarGuard;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    async fn request(listener: &TcpListener, prefix: &str) -> Result<TcpStream> {
        let mut input = BufReader::new(listener.accept().await?.0);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(input.read_line(&mut headers).await?, 0);
        }
        assert!(headers.starts_with(prefix));
        for line in headers.lines() {
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                input
                    .read_exact(&mut vec![0; value.trim().parse()?])
                    .await?;
            }
        }
        Ok(input.into_inner())
    }

    let sandbox = AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let _url = EnvVarGuard::set(SERVERLESS_URL_ENV, &url);
    let _tenant = EnvVarGuard::set(SERVERLESS_TENANT_ENV, "presence");
    let _provider = EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "anthropic");
    let _keys = EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, "");
    let _grant = EnvVarGuard::set(
        SERVERLESS_GRANT_ENV,
        "presence:anthropic:4102444800.fixture",
    );
    let provider = Arc::new(ServerlessGatewayProvider::from_env()?);
    provider.set_session_id("presence");
    provider.set_working_dir(sandbox.root());
    let source = Source {
        id: "presence".into(),
        provider: Some(provider.clone()),
        receipts: None,
        cwd: None,
        member_model: None,
        member_provider: None,
    };
    let phone = || serde_json::to_value(source.context("owner")).unwrap();
    assert!(phone().get("execution_environments").is_none());
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut stream = provider.complete(&[Message::user("fixture")], &[], "", None).await?;
        let mut worker = request(&listener, "POST /v1/sessions/presence/worker ").await?;
        worker.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await?;
        let mut health = request(&listener, "GET /health ").await?;
        let capabilities = r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#;
        health.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{capabilities}", capabilities.len()).as_bytes()).await?;
        let mut turn = request(&listener, "POST /v1/sessions/presence/turn ").await?;
        turn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await?;
        let rows = json!([
            {"kind":"sandbox","name":"Sandbox 1","state":"busy"},
            {"kind":"device","name":"xps14","state":"offline"}
        ]);
        let first = json!({"type":"progress","seq":3,"execution_machine":"jcode-cloud",
            "execution_environments":[rows[0],{"kind":"device","name":"/private","state":"busy"},
                {"kind":"device","name":"xps14","state":"offline","path":"/private","url":"private"}]});
        let stale = json!({"type":"progress","seq":2,"execution_environments":[]});
        let sparse = json!({"type":"progress","seq":4,"execution_machine":"xps14"});
        let malformed = json!({"type":"progress","seq":5,"execution_machine":"desk","execution_environments":"future"});
        for frame in [first, stale, sparse, malformed] {
            turn.write_all(format!("data: {frame}\n\n").as_bytes()).await?;
        }
        while phone()["execution_machine"] != "desk" {
            tokio::select! {
                event = stream.next() => panic!("display-only metadata produced model output: {event:?}"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
        assert_eq!(phone()["execution_environments"], rows);
        assert!(provider.execution_environments("different").is_none());
        assert!(provider.fork().execution_environments("presence").is_none());
        let receipt = json!({"type":"progress","seq":6,"served_account":"anthropic-api",
            "served_model":"claude-actual-2099","session_api_cost":{"nanos":"12345678","partial":true}});
        turn.write_all(format!("data: {receipt}\n\n").as_bytes()).await?;
        for _ in 0..2 { stream.next().await.unwrap()?; }
        let busy = phone();
        assert_eq!(busy["provider"], "anthropic");
        assert_eq!(busy["model"], "claude-actual-2099");
        assert_eq!(busy["auth_method"], "api_key");
        assert_eq!(busy["session_api_cost"], receipt["session_api_cost"]);
        assert!(!busy.to_string().contains("anthropic-api"));
        assert!(provider.session_api_cost("different").is_none());
        assert!(provider.fork().session_api_cost("presence").is_none());
        let end = json!({"type":"end","status":"200 OK","body":json!({"response":"done",
            "served_account":"anthropic-api","served_model":"claude-final-2099",
            "session_api_cost":{"nanos":"22345678"}}).to_string()});
        turn.write_all(format!("data: {end}\n\n").as_bytes()).await?;
        while let Some(event) = stream.next().await { event?; }
        drop(worker);
        while provider.execution_machine().is_some() { tokio::task::yield_now().await; }
        let mut idle = rows;
        idle[0]["state"] = json!("idle");
        assert_eq!(phone()["execution_machine"], "owner");
        assert_eq!(phone()["execution_environments"], idle);
        assert_eq!(phone()["model"], "claude-final-2099");
        assert_eq!(phone()["session_api_cost"], json!({"nanos":"22345678","partial":false}));
        provider.set_session_id("rebound");
        assert!(phone().get("execution_environments").is_none());
        assert!(phone().get("session_api_cost").is_none());
        Ok::<_, anyhow::Error>(())
    }).await??;
    Ok(())
}

#[test]
fn local_identity_is_only_the_effective_oauth_credential() {
    let route = Route {
        credential: Some(Oauth),
        ..Default::default()
    };
    assert_eq!(
        context(route.clone()),
        json!({"runtime":"local", "execution_machine":"laptop",
        "model":"gpt-future", "provider":"openai", "auth_method":"oauth", "account_masked_email":"e***e@example.test"})
    );
    for credential in [Some(ApiKey), None] {
        assert!(
            context(Route {
                credential,
                ..route.clone()
            })
            .get("account_masked_email")
            .is_none()
        );
    }
}

#[test]
fn hosted_receipt_beats_pin_and_never_uses_unrelated_active_login() -> Result<()> {
    let _sandbox = AuthTestSandbox::new()?;
    let account = |label: &str, email: &str| codex::OpenAiAccount {
        record_id: None,
        label: label.into(),
        email: Some(email.into()),
        access_token: "fixture".into(),
        refresh_token: "fixture".into(),
        id_token: None,
        account_id: None,
        expires_at: None,
    };
    codex::save_auth_file(&codex::JcodeOpenAiAuthFile {
        openai_accounts: vec![
            account("openai-1", "unrelated@example.test"),
            account("openai-2", "configured@example.test"),
            account("openai-3", "failover@example.test"),
        ],
        active_openai_account: Some("openai-1".into()),
    })?;
    let _keys = jcode_env::EnvVarGuard::set(
        crate::serverless_client::SERVERLESS_VAULT_KEYS_ENV,
        "openai:openai-2,openai:openai-3",
    );
    let mut route = Route {
        hosted: true,
        credential: Some(Oauth),
        pinned: Some("openai-oauth@openai-2"),
        ..Default::default()
    };
    assert_eq!(
        context(route.clone()),
        json!({"runtime":"serverless", "execution_machine":"laptop",
        "model":"gpt-future", "auth_method":"oauth", "account_masked_email":"c***d@example.test"})
    );
    route.executor = Some("jcode-cloud");
    route.served = Some("openai:openai-3");
    assert_eq!(
        context(route.clone()),
        json!({"runtime":"serverless", "execution_machine":"Jcode Cloud",
        "model":"gpt-future", "auth_method":"oauth", "account_masked_email":"f***r@example.test"})
    );
    for key in [
        "openai",
        "openai:openai-1",
        "claude:openai-2",
        "openai:missing",
    ] {
        route.served = Some(key);
        assert!(context(route.clone()).get("account_masked_email").is_none());
    }
    route.credential = Some(ApiKey);
    route.served = Some("openai-api");
    assert_eq!(
        context(route),
        json!({"runtime":"serverless", "execution_machine":"Jcode Cloud",
        "model":"gpt-future", "auth_method":"api_key"})
    );
    Ok(())
}

#[test]
fn repo_root_is_the_nearest_worktree() -> Result<()> {
    let root = tempfile::tempdir()?;
    let checkout = root.path().join("outer");
    let nested = checkout.join("nested");
    std::fs::create_dir_all(nested.join("src"))?;
    assert!(repo_root(Path::new("relative")).is_none());
    std::fs::create_dir(checkout.join(".git"))?;
    assert_eq!(repo_root(&nested.join("src")), Some(checkout.as_path()));
    std::fs::write(nested.join(".git"), "gitdir: /private/worktrees/nested")?;
    assert_eq!(repo_root(&nested.join("src")), Some(nested.as_path()));
    Ok(())
}

#[tokio::test]
async fn git_only_follows_this_computers_worktree_even_on_cache_hits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let checkout = root.path().join("project");
    let cwd = checkout.join("private/subdir");
    std::fs::create_dir_all(&cwd)?;
    assert!(
        jcode_env::command("git")
            .current_dir(&checkout)
            .env_clear()
            .env("PATH", jcode_env::var_os("PATH").unwrap())
            .args(["init", "-q", "-b", "topic/mobile"])
            .status()?
            .success()
    );
    std::fs::write(cwd.join("never-on-wire.txt"), "private text")?;
    let report = |route: Route| {
        let source = Source {
            id: "git-context-fixture".into(),
            provider: Some(Arc::new(route)),
            receipts: None,
            cwd: Some(cwd.clone()),
            member_model: None,
            member_provider: None,
        };
        serde_json::to_value(source.context("laptop")).unwrap()
    };
    // The first heartbeat never waits for a subprocess. Subsequent ones
    // can reuse the result, including the local reverse worker.
    assert!(report(Route::default()).get("git").is_none());
    let local = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let value = report(Route::default());
            if value.get("git").is_some() {
                break value;
            }
        }
    })
    .await?;
    assert_eq!(
        local,
        json!({"runtime":"local", "execution_machine":"laptop",
        "model":"gpt-future", "provider":"openai", "repo":"project", "git": {"branch":"topic/mobile",
        "changed":0, "untracked":1, "ahead":0, "behind":0}})
    );
    let mut hosted = Route {
        hosted: true,
        ..Default::default()
    };
    assert_eq!(report(hosted.clone())["git"], local["git"]);
    hosted.executor = Some("jcode-cloud");
    assert!(report(hosted).get("git").is_none());
    Ok(())
}
