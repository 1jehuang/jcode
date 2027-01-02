//! Exercise the actual HTTP header, grant, admission and checkpoint paths with a
//! local account verifier and executor. No workspace admission or external auth.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "github/delivery/http_tests.rs"]
mod github_relay;

const TURN: &str = "/v1/sessions/room/turn";
const BODY: &str = r#"{"prompt":"hello","provider":"openai"}"#;
const CAPS: &str = "X-Jcode-Capabilities: turns.v1, env.sandbox.v1, turns.stream.v1\r\n";
const ID: &str = "X-Jcode-Turn-Id: 0d360dbe-10c3-4cdd-9904-38a3852a935c\r\n";
const AUTH: &str = "Authorization: Bearer account-canary\r\n";

struct Fixture {
    root: tempfile::TempDir,
    gateway: ServerlessGateway,
    signer: TenantGrantSigner,
    checks: Arc<AtomicUsize>,
    executed: tokio::sync::mpsc::UnboundedReceiver<(TenantContext, TurnRequest)>,
}

impl Fixture {
    async fn start(configure: impl FnOnce(&mut GatewayHandlers)) -> Self {
        let signer = TenantGrantSigner::new(SecretString::new("sandbox-test"));
        Self::with_proxy(signer, "unused".into(), configure).await
    }

    async fn with_proxy(
        signer: TenantGrantSigner,
        endpoint: String,
        configure: impl FnOnce(&mut GatewayHandlers),
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let checks = Arc::new(AtomicUsize::new(0));
        let verified = checks.clone();
        let storage = root.path().to_owned();
        let (tx, executed) = tokio::sync::mpsc::unbounded_channel();
        let mut handlers = GatewayHandlers {
            account_verifier: Some(Arc::new(move |token| {
                verified.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    match token.as_str() {
                        "account-canary" => TenantId::remote("alice"),
                        "other-canary" => TenantId::remote("bob"),
                        _ => anyhow::bail!("private verifier failure: {token}"),
                    }
                })
            })),
            turn_admission: Some(Arc::new(move |ctx, session| {
                // Inspect the unclaimed record, not the sealed one after dispatch.
                let bytes = ctx
                    .store()
                    .read_scoped(format!("sessions/{session}.checkpoint.json"))
                    .unwrap();
                assert!(!String::from_utf8_lossy(&bytes).contains("canary"));
                let checkpoint: TurnCheckpoint = serde_json::from_slice(&bytes).unwrap();
                let workspace = ctx.sandbox_workspace(&session);
                assert!(workspace.is_none_or(MobileWorkspace::is_live));
                let scoped = checkpoint
                    .context
                    .as_ref()
                    .is_some_and(|c| c.tool_scope.is_some());
                let provider = ctx.grant_provider.as_ref().unwrap();
                let no_replay = workspace.is_some() || scoped || &checkpoint.provider != provider;
                assert_eq!(checkpoint.pending_dispatch.is_none(), no_replay);
                assert_eq!(scan_inflight_checkpoints(&storage).is_empty(), no_replay);
                assert_eq!(
                    checkpoint.grant_provider.as_ref(),
                    (!no_replay).then_some(provider)
                );
                Box::pin(async { Ok(Arc::new(()) as Arc<dyn Send + Sync>) })
            })),
            turn_executor: Some(Arc::new(move |ctx, session, req| {
                assert!(
                    ctx.sandbox_workspace(&session)
                        .is_none_or(MobileWorkspace::is_live)
                );
                assert!(!format!("{ctx:?} {req:?}").contains("canary"));
                tx.send((ctx, req)).unwrap();
                Box::pin(async {
                    Ok(TurnResult {
                        response: "done".into(),
                        context: None,
                        usage: None,
                        served_account: None,
                    })
                })
            })),
            ..Default::default()
        };
        configure(&mut handlers);
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            root.path().to_owned(),
            endpoint,
            signer.clone(),
            handlers,
        )
        .await
        .unwrap();
        Self {
            root,
            gateway,
            signer,
            checks,
            executed,
        }
    }

    async fn post(&self, path: &str, provider: &str, headers: &str, body: &str) -> String {
        let grant = self
            .signer
            .issue(&TenantId::remote("alice").unwrap(), provider, 60);
        let response = http_call_with_headers(
            self.gateway.addr(),
            "POST",
            path,
            Some(grant.expose()),
            body,
            headers,
        )
        .await;
        assert!(!response.contains("canary") && !response.contains("private verifier"));
        response
    }
}

#[tokio::test]
async fn live_grants_keep_the_authenticated_slot_not_the_turn_provider() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut f = Fixture::start(|handlers| {
        let inner = handlers.turn_executor.take().unwrap();
        handlers.turn_executor = Some(Arc::new(move |ctx, session, request| {
            let crate::CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
                panic!("missing proxy grant")
            };
            tx.send(grant.current().unwrap()).unwrap();
            inner(ctx, session, request)
        }));
    })
    .await;
    for provider in ["openai", "openai#2", "anthropic"] {
        let before = now_unix_s();
        let response = f.post(TURN, provider, "", BODY).await;
        assert!(response.starts_with("HTTP/1.1 200"));
        let (ctx, request) = f.executed.try_recv().unwrap();
        assert_eq!(request.provider, "openai");
        let token = rx.try_recv().unwrap();
        let (tenant, scope, expiry) = f.signer.verify_with_expiry(token.expose()).unwrap();
        assert_eq!((tenant.as_str(), scope.as_str()), ("alice", provider));
        assert!((before + 300..=now_unix_s() + 300).contains(&expiry));
        let checkpoint = ctx
            .store()
            .read_scoped("sessions/room.checkpoint.json")
            .unwrap();
        let checkpoint = String::from_utf8(checkpoint).unwrap();
        assert!(!checkpoint.contains("grant_provider"));
        assert!(!format!("{ctx:?}{response}{checkpoint}").contains(token.expose()));
        let crate::CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
            unreachable!()
        };
        assert!(grant.current().is_err());
        assert!(ctx.stage_worker_grant().is_err());
    }
}

#[tokio::test]
async fn health_requires_verifier_and_executor_but_not_mobile_models() {
    for (verify, execute) in [(false, false), (true, false), (false, true), (true, true)] {
        let f = Fixture::start(|handlers| {
            if !verify {
                handlers.account_verifier = None;
            }
            if !execute {
                handlers.turn_executor = None;
            }
        })
        .await;
        let health = http_call(f.gateway.addr(), "GET", "/health", None, "").await;
        assert_eq!(health.contains(CAP_ENV_SANDBOX_V1), verify && execute);
        assert!(!health.contains(CAP_MOBILE_CLOUD_V1));
        assert!(!health.contains(jcode_form_wire::ATTACH_CAP));
        assert!(!health.contains(CAP_SANDBOX_GITHUB_RELAY_V1));
        if !verify || !execute {
            let reply = f
                .post(TURN, "openai", &format!("{CAPS}{AUTH}{ID}"), BODY)
                .await;
            assert!(reply.starts_with("HTTP/1.1 501"), "{reply}");
            assert_eq!(f.checks.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn scoped_posts_require_policy_and_never_queue_work_for_a_legacy_gateway() {
    let mut f = Fixture::start(|_| {}).await;
    let path = "/v1/sessions/room/scoped-turn";
    let body = r#"{"prompt":"hello","provider":"openai","context":{"tool_scope":{"only":[]}}}"#;
    let auth = format!("{CAPS}{AUTH}{ID}");
    for invalid in [
        BODY,
        r#"{"prompt":"hello","provider":"openai","context":{"tool_scope":null}}"#,
    ] {
        let response = f.post(path, "openai", &auth, invalid).await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
    assert_eq!(f.checks.load(Ordering::SeqCst), 0);
    assert!(f.executed.try_recv().is_err());
    for headers in ["", &auth] {
        let response = f.post(path, "openai", headers, body).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let (ctx, request) = f.executed.try_recv().unwrap();
        assert_eq!(ctx.sandbox_workspace("room").is_some(), !headers.is_empty());
        assert_eq!(
            request.context.unwrap().tool_scope,
            Some(ToolScope::Only(vec![]))
        );
    }
    assert_eq!(f.checks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn native_authority_expires_without_replay_or_changing_device_history() {
    let mut f = Fixture::start(|_| {}).await;
    let headers = format!(
        "{CAPS}{AUTH}{ID}X-Jcode-Workdir: /device\r\nX-Jcode-Handoff: v1\r\nX-Jcode-Stream-Turn: 1\r\n"
    );
    let body = r#"{"prompt":"hello","provider":"openai","context":{"history":[{"role":"user","content":"device history"}],"system":"device prompt"}}"#;
    let response = f.post(TURN, "openai", &headers, body).await;
    assert!(
        response.contains("text/event-stream") && response.contains("done"),
        "{response}"
    );
    let (ctx, request) = f.executed.try_recv().unwrap();
    let context = request.context.unwrap();
    assert_eq!(context.history[0]["content"], "device history");
    assert_eq!(context.system.as_deref(), Some("device prompt"));
    assert!(ctx.mobile_workspace("room").is_none());
    assert!(ctx.sandbox_workspace("other").is_none());
    let workspace = ctx.sandbox_workspace("room").unwrap();
    assert!(!workspace.owns(&TenantId::remote("bob").unwrap(), "room"));
    assert_eq!(workspace.tenant(), ctx.tenant_id());
    assert_eq!(workspace.session(), "alice::room");
    assert_eq!(workspace.session(), ctx.execution_scope("room"));
    assert_eq!(workspace.directory(), "/home/jcode");
    assert!(!workspace.is_live());
    let transcript = ctx.store().read_scoped("sessions/room.json").unwrap();
    assert!(!String::from_utf8_lossy(&transcript).contains("canary"));

    // No credentials or workspace carry over to the same session. Body fields
    // cannot substitute for an explicit header, even with a near-match token.
    for headers in ["", "X-Jcode-Capabilities: turns.v1,env.sandbox.v10\r\n"] {
        let response = f.post(TURN, "openai", headers, r#"{"prompt":"legacy","context":{"account_token":"account-canary","sandbox":true}}"#).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let (legacy, _) = f.executed.try_recv().unwrap();
        assert!(legacy.sandbox_workspace("room").is_none());
        assert_eq!(legacy.execution_scope("room"), workspace.session());
    }
    assert_eq!(f.checks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mobile_keeps_its_private_scope_and_directory() {
    let mut f = Fixture::start(|handlers| handlers.mobile_models = Some(|_| vec![])).await;
    let create = f
        .post(
            "/v1/mobile/cloud",
            "anthropic",
            "",
            r#"{"req":"create_session","working_dir":"/home/jcode/project"}"#,
        )
        .await;
    let created: serde_json::Value =
        serde_json::from_str(create.split_once("\r\n\r\n").unwrap().1).unwrap();
    let id = created["event"]["session"]["session_id"].as_str().unwrap();
    let body = serde_json::json!({"req":"send_message","session_id":id,"content":"hello"});
    let turn = f
        .post(
            "/v1/mobile/turn",
            "anthropic",
            &format!("{ID}{AUTH}"),
            &body.to_string(),
        )
        .await;
    assert!(turn.starts_with("HTTP/1.1 200"), "{turn}");
    let (ctx, _) = f.executed.try_recv().unwrap();
    let workspace = ctx.sandbox_workspace(id).unwrap();
    assert!(std::ptr::eq(workspace, ctx.mobile_workspace(id).unwrap()));
    assert_eq!(workspace.session(), format!("alice::mobile::{id}"));
    assert_eq!(workspace.session(), ctx.execution_scope(id));
    assert_eq!(workspace.directory(), "/home/jcode/project");
    assert!(!workspace.is_live());
    let duplicate = f
        .post(
            "/v1/mobile/turn",
            "anthropic",
            &format!("{ID}{AUTH}"),
            &body.to_string(),
        )
        .await;
    assert!(duplicate.starts_with("HTTP/1.1 409"), "{duplicate}");
    assert!(f.executed.try_recv().is_err());
}

#[tokio::test]
async fn mobile_slow_optional_discovery_returns_the_original_create_as_json() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let vault = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let f = Fixture::with_proxy(
        TenantGrantSigner::new(SecretString::new("slow-attach")),
        format!("http://{}", vault.local_addr().unwrap()),
        |handlers| handlers.mobile_models = Some(|_| vec![]),
    )
    .await;
    let proxy = async {
        let (mut routing, _) = vault.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut routing)
            .read_line(&mut line)
            .await
            .unwrap();
        assert!(line.starts_with("GET /v1/vault/routing "));
        routing
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .await
            .unwrap();
        let (mut stalled, _) = vault.accept().await.unwrap();
        line.clear();
        BufReader::new(&mut stalled)
            .read_line(&mut line)
            .await
            .unwrap();
        assert!(line.starts_with("GET /v1/vault/providers "));
        stalled // Hold open until the gateway has responded.
    };
    let caps = format!("X-Jcode-Capabilities: {}\r\n", jcode_form_wire::ATTACH_CAP);
    let create = f.post(
        "/v1/mobile/cloud",
        "anthropic",
        &caps,
        r#"{"req":"create_session"}"#,
    );
    let (response, _stalled) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(create, proxy)
    })
    .await
    .expect("waiting for optional discovery must not cost the 5 s vault timeout");
    assert!(response.starts_with("HTTP/1.1 200") && response.contains("application/json"));
    let attached: serde_json::Value =
        serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(attached["event"]["ev"], "attached");
    assert!(attached["event"]["session"]["session_id"].is_string());
}

#[tokio::test]
async fn mobile_attach_wire_matches_the_authorized_runtime_only_for_idle_same_provider() {
    use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};
    use jcode_form_wire::{ATTACH_CAP, ATTACH_MIME, decode_attach};
    use serde_json::{Value, json};

    let signer = TenantGrantSigner::new(SecretString::new("mobile-attach"));
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1:1".parse().unwrap(),
        signer.clone(),
        TenantSecretVault::new(),
    )
    .await
    .unwrap();
    let mut f = Fixture::with_proxy(signer, format!("http://{}", proxy.addr()), |handlers| {
        handlers.mobile_models = Some(|slots| {
            assert_eq!(slots, ["anthropic"]);
            vec![jcode_harness_api::ModelRouteInfo {
                api_method: "serverless:anthropic".into(),
                model: "test-model".into(),
                available: true,
                provider: "Test".into(),
                detail: String::new(),
                usage: None,
            }]
        });
        handlers.mobile_oauth = Some(|_, manifest, provider| {
            assert_eq!(provider, "anthropic");
            MobileAccountPreview::for_route(&manifest.routes[0], manifest).map(Some)
        });
    })
    .await;
    let health = http_call(f.gateway.addr(), "GET", "/health", None, "").await;
    assert!(health.contains(ATTACH_CAP));
    let upload = json!({"account_token":"account-canary", "provider":"anthropic",
        "credentials":{"anthropic":"private-test-login"},
        "routing":{"version":1,"failover_enabled":true,"routes":[
            {"slot":"anthropic","provider":"anthropic","account_key":"claude:private",
             "auto_switch":true,"masked_email":"a***e@example.test"}
        ]}
    });
    let exchange = http_call(
        f.gateway.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        &upload.to_string(),
    )
    .await;
    assert!(exchange.starts_with("HTTP/1.1 200"));
    let cloud = "/v1/mobile/cloud";
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let post = |owner, provider: &str, input: Value| {
        let grant = f
            .signer
            .issue(&TenantId::remote(owner).unwrap(), provider, 60);
        client
            .post(format!("http://{}{cloud}", f.gateway.addr()))
            .header(GRANT_HEADER, grant.expose())
            .header(CAPABILITIES_HEADER, format!("turns.v1, {ATTACH_CAP}"))
            .json(&input)
            .send()
    };
    let mut input = json!({"req":"create_session"});
    for _ in 0..2 {
        let response = post("alice", "anthropic", input).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], ATTACH_MIME);
        let bytes = response.bytes().await.unwrap();
        let (first, second) = decode_attach(&bytes, MAX_BODY_BYTES).unwrap();
        let attached: Value = serde_json::from_slice(first).unwrap();
        let runtime: Value = serde_json::from_slice(second).unwrap();
        let id = &attached["event"]["session"]["session_id"];
        assert_eq!(attached["event"]["ev"], "attached");
        assert_eq!(runtime["event"]["session_id"], *id);
        assert_eq!(runtime["event"]["routes"][0]["model"], "test-model");
        assert_eq!(runtime["event"]["auth_method"], "oauth");
        assert_eq!(
            runtime["selected_account_masked_email"],
            "a***e@example.test"
        );
        assert!(!runtime.to_string().contains("private"));
        let read = json!({"req":"get_runtime_info", "session_id":id});
        let normal = post("alice", "anthropic", read).await.unwrap();
        assert_eq!(normal.headers()["content-type"], "application/json");
        assert_eq!(normal.json::<Value>().await.unwrap(), runtime);
        input = json!({"req":"attach_session", "session_id":id});
    }
    for cap in ["", "X-Jcode-Capabilities: wire.attach.v10\r\n"] {
        let response = f.post(cloud, "anthropic", cap, &input.to_string()).await;
        assert!(response.contains("application/json") && response.contains("attached"));
    }
    let other = post("alice", "openai", input.clone()).await.unwrap();
    assert_eq!(other.headers()["content-type"], "application/json");
    assert_eq!(
        other.json::<Value>().await.unwrap()["provider"],
        "anthropic"
    );
    let missing = post("bob", "anthropic", input.clone()).await.unwrap();
    let error = missing.json::<Value>().await.unwrap();
    assert_eq!(error["event"]["ev"], "error");
    assert!(error.get("provider").is_none());
    assert_eq!(post("alice", "worker", input).await.unwrap().status(), 403);
    assert!(f.executed.try_recv().is_err());
}

#[test]
fn mobile_preview_rejects_raw_invalid_and_ambiguous_login_hints() {
    use jcode_provider_core::VaultRoutingManifest;
    use serde_json::json;
    let selected = |mask| {
        let m: VaultRoutingManifest = serde_json::from_value(json!({"routes":[
            {"provider":"openai", "account_key":"openai:one", "masked_email":mask},
            {"provider":"openai", "account_key":"openai:two", "masked_email":"a***z@example.test"}
        ]}))
        .unwrap();
        MobileAccountPreview::for_route(&m.routes[0], &m).unwrap()
    };
    for invalid in [
        json!(null),
        json!({}),
        json!("a***z@example.test"),
        json!("user@example.test"),
        json!("private-label"),
    ] {
        assert_eq!(selected(invalid), MobileAccountPreview::OAuth(None));
    }
    assert_eq!(
        selected(json!("p*@example.test")),
        MobileAccountPreview::OAuth(Some("p*@example.test".into()))
    );
}

#[tokio::test]
async fn fresh_mobile_chat_chooses_the_pool_default_before_the_first_message() {
    use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};
    use serde_json::{Value, json};

    let signer = TenantGrantSigner::new(SecretString::new("mobile-test"));
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1:1".parse().unwrap(),
        signer.clone(),
        TenantSecretVault::new(),
    )
    .await
    .unwrap();
    let mut f = Fixture::with_proxy(signer, format!("http://{}", proxy.addr()), |handlers| {
        handlers.mobile_models = Some(|_| vec![]);
        handlers.mobile_oauth = Some(|_, manifest, provider| {
            assert_eq!(provider, "openai", "must use the selection, not the grant");
            let selected = manifest.routes.iter().find(|r| r.slot == provider).unwrap();
            MobileAccountPreview::for_route(selected, manifest).map(Some)
        });
    })
    .await;
    // An old provider is still stored. Its presence doesn't make it the
    // preferred account, even though the phone uses it to discover the vault.
    let mut upload = json!({
        "account_token":"account-canary", "provider":"anthropic",
        "credentials":{"anthropic":"old-test-login", "openai":"preferred-test-login"},
        "routing":{"version":1,"failover_enabled":true,"routes":[
            {"slot":"anthropic","provider":"anthropic","account_key":"claude:old","priority":2,"auto_switch":true,"masked_email":"o***d@work.test"},
            {"slot":"openai","provider":"openai","account_key":"openai:preferred","priority":0,"auto_switch":true,"masked_email":"p***l@example.test"}
        ]}
    });
    let exchange = http_call(
        f.gateway.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        &upload.to_string(),
    )
    .await;
    assert!(exchange.starts_with("HTTP/1.1 200"));
    let cloud = "/v1/mobile/cloud";
    let create = f
        .post(cloud, "anthropic", "", r#"{"req":"create_session"}"#)
        .await;
    let decode =
        |wire: &str| serde_json::from_str::<Value>(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
    let created = decode(&create);
    assert_eq!(created["provider"], "openai");
    assert_eq!(created["execution_environments"], json!([]));
    assert!(!create.contains("preferred") && !create.contains("old-test-login"));
    let id = created["event"]["session"]["session_id"].as_str().unwrap();
    for (req, model_key) in [
        ("get_runtime_info", Some("model")),
        ("list_models", Some("current")),
        ("attach_session", None),
    ] {
        let body = json!({"req":req, "session_id":id}).to_string();
        let reply = decode(&f.post(cloud, "anthropic", "", &body).await);
        assert_eq!(reply["provider"], "openai");
        if req == "get_runtime_info" {
            assert_eq!(reply["event"]["auth_method"], "oauth");
            assert_eq!(reply["selected_account_masked_email"], "p***l@example.test");
            assert!(reply.get("auth_method").is_none());
            assert!(reply.get("served_model").is_none());
            assert!(reply.get("session_api_cost").is_none());
            let wire = reply.to_string();
            assert!(
                !wire.contains("preferred")
                    && !wire.contains("account_key")
                    && !wire.contains("work.test")
            );
        } else {
            assert!(reply.get("selected_account_masked_email").is_none());
        }
        if let Some(key) = model_key {
            assert_eq!(
                reply["event"][key],
                jcode_provider_core::DEFAULT_OPENAI_MODEL
            );
        }
    }
    // Changing the vault before sending must change the preview on the next
    // full read, without becoming a pin or a billable inference.
    upload["routing"]["routes"][1]["account_key"] = "openai-api".into();
    upload["routing"]["routes"][1]["auto_switch"] = false.into();
    upload["credentials"]["openai"] = "private-key-canary".into();
    let exchange = http_call(
        f.gateway.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        &upload.to_string(),
    )
    .await;
    assert!(exchange.starts_with("HTTP/1.1 200"));
    let full = json!({"req":"get_runtime_info", "session_id":id});
    let reply = decode(&f.post(cloud, "anthropic", "", &full.to_string()).await);
    assert_eq!(reply["event"]["auth_method"], "api_key");
    assert!(reply.get("selected_account_masked_email").is_none());
    assert!(reply.get("auth_method").is_none() && reply.get("session_api_cost").is_none());
    let info = json!({"req":"runtime_command", "session_id":id, "command":"info", "args":[]});
    let passive = decode(&f.post(cloud, "anthropic", "", &info.to_string()).await);
    assert_eq!(passive["event"]["model"], reply["event"]["model"]);
    assert!(passive["event"].get("auth_method").is_none());
    assert!(passive.get("selected_account_masked_email").is_none());
    assert!(f.executed.try_recv().is_err());
    let body = json!({"req":"send_message","session_id":id,"content":"hello"}).to_string();
    let headers = format!("{ID}{AUTH}X-Jcode-Stream-Turn: 1\r\n");
    let turn = "/v1/mobile/turn";
    // Creation conveys no authority to run a turn under the bootstrap grant.
    let stale = f.post(turn, "anthropic", &headers, &body).await;
    assert!(stale.starts_with("HTTP/1.1 400"));
    assert!(f.executed.try_recv().is_err());
    let reply = f.post(turn, "openai", &headers, &body).await;
    assert!(
        reply.contains("text/event-stream") && reply.contains("done"),
        "{reply}"
    );
    let (_, req) = f.executed.try_recv().unwrap();
    assert_eq!(req.provider, "openai");
    let context = req.context.unwrap();
    assert!(context.route.is_none());
    assert_eq!(context.allow_model_fallback, Some(true));
    assert!(f.executed.try_recv().is_err());
}

#[tokio::test]
async fn mobile_cost_is_scoped_and_passive_info_does_not_authorize_or_renew() {
    use serde_json::{Value, json};
    use tokio::sync::Notify;
    let ready = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let f = Fixture::start(|handlers| {
        handlers.mobile_models = Some(|_| panic!("a passive read must not refresh the catalog"));
        let (ready, finish) = (ready.clone(), finish.clone());
        handlers.turn_executor = Some(Arc::new(move |_, _, _| {
            let (ready, finish) = (ready.clone(), finish.clone());
            Box::pin(async move {
                let serving = |key: &str| {
                    drop(live_serving_reporter(
                        Some(&jcode_provider_core::VaultAccountRoute {
                            account_key: key.into(),
                            ..Default::default()
                        }),
                        Some("claude-sonnet-4-5"),
                    ));
                };
                serving("anthropic-api");
                live_api_cost_reporter().unwrap()(jcode_provider_core::SessionApiCost {
                    nanos: 12_345_678,
                    partial: false,
                });
                ready.notify_one();
                finish.notified().await;
                serving("claude:private-login");
                Ok(TurnResult {
                    response: "ok".into(),
                    context: None,
                    served_account: None,
                    usage: None,
                })
            })
        }));
    })
    .await;
    let cloud = async |input: Value| -> Value {
        let raw = f
            .post("/v1/mobile/cloud", "anthropic", "", &input.to_string())
            .await;
        assert!(!raw.contains("private-login") && !raw.contains("served_account"));
        serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let create = || cloud(json!({"req":"create_session"}));
    let id = create().await["event"]["session"]["session_id"].take();
    let other = create().await["event"]["session"]["session_id"].take();
    let info = |id: &Value| {
        cloud(json!({"req":"runtime_command","command":"info","args":[],"session_id":id}))
    };
    let expected = json!({"nanos":"12345678","partial":false});
    let turn = async {
        let input = json!({"req":"send_message","session_id":id,"content":"test"});
        let raw = f
            .post(
                "/v1/mobile/turn",
                "anthropic",
                &format!("{ID}{AUTH}"),
                &input.to_string(),
            )
            .await;
        let result: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(result["session_api_cost"], expected);
    };
    let probe = async {
        tokio::time::timeout(Duration::from_secs(5), ready.notified())
            .await
            .unwrap();
        let runtime = info(&id).await;
        assert_eq!(runtime["event"]["ev"], "runtime_info");
        assert_eq!(runtime["event"]["routes"], json!([]));
        assert_eq!(runtime["session_api_cost"], expected);
        assert_eq!(runtime["auth_method"], "api_key");
        assert!(runtime.get("active_turn_id").is_none());
        let attach = json!({"req":"attach_session", "session_id":id});
        let caps = format!("X-Jcode-Capabilities: {}\r\n", jcode_form_wire::ATTACH_CAP);
        let response = f
            .post("/v1/mobile/cloud", "anthropic", &caps, &attach.to_string())
            .await;
        assert!(response.contains("application/json") && response.contains("active_turn_id"));
        assert!(info(&other).await.get("session_api_cost").is_none());
        finish.notify_one();
    };
    tokio::join!(turn, probe);
    for out in [
        info(&id).await,
        cloud(json!({"req":"attach_session","session_id":id})).await,
        cloud(json!({"req":"get_history","session_id":id})).await,
    ] {
        assert_eq!(out["session_api_cost"], expected);
        assert_eq!(out["execution_environments"], json!([]));
        assert_eq!(out["auth_method"], "oauth");
        assert_eq!(out["served_model"], "claude-sonnet-4-5");
    }
    let fork = cloud(json!({"req":"fork_session","session_id":id})).await;
    assert!(
        info(&fork["event"]["session"]["session_id"])
            .await
            .get("session_api_cost")
            .is_none()
    );
    assert_eq!(
        cloud(json!({"req":"clear","session_id":id})).await["event"]["ev"],
        "ok"
    );
    let cleared = info(&id).await;
    assert!(cleared.get("session_api_cost").is_none() && cleared.get("auth_method").is_none());
    assert_eq!(f.checks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reject_ambiguous_or_invalid_authority_before_account_verification() {
    let mut f = Fixture::start(|_| {}).await;
    let full = format!("{CAPS}{ID}{AUTH}");
    for (headers, status) in [
        (format!("{ID}{AUTH}"), 400),
        (
            format!("{ID}{AUTH}X-Jcode-Capabilities: turns.v1,not_env.sandbox.v1\r\n"),
            400,
        ),
        (
            format!("{ID}{AUTH}X-Jcode-Capabilities: env.sandbox.v1\r\n"),
            426,
        ),
        (format!("{CAPS}{ID}"), 401),
        (format!("{CAPS}{AUTH}"), 400),
        (format!("{CAPS}{AUTH}X-Jcode-Turn-Id: not-a-uuid\r\n"), 400),
        (format!("{full}authorization: Bearer other-canary\r\n"), 400),
        (
            format!("{CAPS}{ID}Authorization: Basic account-canary\r\n"),
            400,
        ),
        (format!("{CAPS}{ID}Authorization: Bearer x y\r\n"), 400),
        (
            format!("{CAPS}{ID}Authorization: Bearer {}\r\n", "x".repeat(4097)),
            400,
        ),
    ] {
        let reply = f.post(TURN, "openai", &headers, BODY).await;
        assert!(reply.starts_with(&format!("HTTP/1.1 {status}")), "{reply}");
    }
    for (path, provider, body, status) in [
        ("/v1/sessions/room/resume", "openai", BODY, 400),
        ("/v1/sessions/room/worker", "openai", BODY, 400),
        ("/v1/sessions/../turn", "openai", BODY, 400),
        (TURN, "worker", BODY, 403),
        (TURN, "anthropic", BODY, 403),
        (TURN, "openai", "{}", 400),
        (
            TURN,
            "openai",
            r#"{"provider":"worker","prompt":"hi"}"#,
            403,
        ),
        (
            TURN,
            "openai",
            r#"{"provider":"openai","prompt":"hi","context":{"worker_owns_loop":true}}"#,
            403,
        ),
    ] {
        let reply = f.post(path, provider, &full, body).await;
        assert!(reply.starts_with(&format!("HTTP/1.1 {status}")), "{reply}");
    }
    assert_eq!(f.checks.load(Ordering::SeqCst), 0);
    assert!(f.executed.try_recv().is_err());

    for token in ["other-canary", "invalid-canary"] {
        let headers = format!("{CAPS}{ID}Authorization: Bearer {token}\r\n");
        let reply = f.post(TURN, "openai", &headers, BODY).await;
        assert!(
            reply.starts_with("HTTP/1.1 403") && reply.ends_with("cloud account mismatch"),
            "{reply}"
        );
    }
    assert_eq!(f.checks.load(Ordering::SeqCst), 2);
    assert!(f.executed.try_recv().is_err());
    assert!(
        !f.root
            .path()
            .join("tenants/alice/sessions/room.checkpoint.json")
            .exists()
    );
}

#[tokio::test]
async fn rate_limit_precedes_account_verification() {
    let f = Fixture::start(|h| h.max_turns_per_minute = Some(0)).await;
    let reply = f
        .post(TURN, "openai", &format!("{CAPS}{ID}{AUTH}"), BODY)
        .await;
    assert!(reply.starts_with("HTTP/1.1 429"), "{reply}");
    assert_eq!(f.checks.load(Ordering::SeqCst), 0);
}
