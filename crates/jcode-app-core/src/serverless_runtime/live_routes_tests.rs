use super::*;
use jcode_serverless::TenantStore;
use sha2::{Digest, Sha256};

// Probe the gateway's v1 account locks from a separate file description.
// Empty markers survive the turn, so their presence alone proves nothing.
fn assert_reservations(store: &TenantStore, expected: &[&str]) -> Result<()> {
    let provider = "anthropic";
    for key in ["claude:a", "claude:b", "claude:c"] {
        let mut hash = Sha256::new();
        hash.update((provider.len() as u64).to_be_bytes());
        hash.update(provider);
        hash.update(key);
        let marker = format!("routing/live-accounts-v1/{:x}", hash.finalize());
        let file = store.scoped_lock_file(marker)?;
        let held = match file.try_lock() {
            Ok(()) => false,
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        };
        assert_eq!(held, expected.contains(&key), "reservation for {key}");
    }
    Ok(())
}

async fn hosted_mock(
    root: &std::path::Path,
    automatic: bool,
) -> Result<(
    TenantContext,
    ByokTenantProvider,
    tokio::task::JoinHandle<()>,
)> {
    let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response())?;
    let routes = snapshot["routing"]["routes"].as_array_mut().unwrap();
    routes[0]["known_exhausted"] = automatic.into();
    routes[1]["auto_switch"] = automatic.into();
    // An eligible but unused account must not be reserved with the pool.
    routes.push(serde_json::json!({
        "slot": "anthropic#3", "account_key": "claude:c", "provider": "anthropic",
        "priority": 9, "auto_switch": true
    }));
    let (mut provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            r#"{"content":[],"stop_reason":"end_turn"}"#.into(),
        ),
    ])
    .await;
    let ctx = TenantContext::hosted(
        TenantId::remote("native-lease-test")?,
        root,
        provider.proxy_endpoint.clone(),
        &TenantGrantSigner::new(SecretString::new("test-signer")),
        "anthropic",
        60,
    )?;
    provider.vault_routes = ctx.vault_routes().clone();
    provider.set_automatic_account_failover(automatic);
    Ok((ctx, provider, server))
}

#[tokio::test]
async fn manual_pin_reserves_only_the_pin_until_the_last_fork_drops() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (ctx, provider, server) = hosted_mock(root.path(), false).await?;
    let store = ctx.store().clone();
    drop(ctx);
    provider.set_model("claude-oauth@b:claude-sonnet-4-6")?;
    drop(provider.complete(&[], &[], "", None).await?);
    server.await?;
    assert_eq!(provider.serving_account_key().as_deref(), Some("claude:b"));
    assert_reservations(&store, &["claude:b"])?;

    let fork = provider.fork();
    drop(provider);
    assert_reservations(&store, &["claude:b"])?;
    drop(fork);
    assert_reservations(&store, &[])
}

#[tokio::test]
async fn automatic_fork_reserves_exhausted_source_and_serving_alternate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (ctx, provider, server) = hosted_mock(root.path(), true).await?;
    let store = ctx.store().clone();
    provider.set_model("claude-oauth@a:claude-sonnet-4-6")?;
    let fork = provider.fork();
    drop(fork.complete(&[], &[], "", None).await?);
    server.await?;
    assert_eq!(fork.serving_account_key().as_deref(), Some("claude:b"));
    drop(fork);
    drop(provider);
    // The turn's original clone still needs the source's failover consent.
    assert_reservations(&store, &["claude:a", "claude:b"])?;
    drop(ctx);
    assert_reservations(&store, &[])
}

#[tokio::test]
async fn implicit_pool_reserves_the_primary_even_if_it_was_not_called() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (ctx, provider, server) = hosted_mock(root.path(), true).await?;
    let default_model = provider.model();
    let (accepted, usage, account) = turn_usage::capture(
        "anthropic",
        &default_model,
        provider.complete(&[], &[], "", None),
    )
    .await;
    drop(accepted?);
    server.await?;
    assert_eq!(usage.model, default_model);
    assert_eq!(account.as_deref(), Some("claude:b"));
    assert_eq!(provider.serving_account_key().as_deref(), Some("claude:b"));
    assert_reservations(ctx.store(), &["claude:a", "claude:b"])
}

#[tokio::test]
async fn stale_credential_lookup_cannot_pin_an_absent_account() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut provider, server) = byok_mock(vec![(
        "x-jcode-provider: anthropic#2\r\n",
        200,
        credential(ALTERNATE_SECRET),
    )])
    .await;
    let ctx = TenantContext::hosted(
        TenantId::remote("stale-lease-test")?,
        root.path(),
        provider.proxy_endpoint.clone(),
        &TenantGrantSigner::new(SecretString::new("test-signer")),
        "anthropic",
        60,
    )?;
    provider.vault_routes = ctx.vault_routes().clone();
    let manifest: RoutingSnapshot = serde_json::from_str(&routing_response())?;
    let routes = manifest.routing.unwrap().routes;
    let err = provider
        .fetch_route(&routes[1], Some(&routes[0]), Some(0))
        .await
        .err()
        .unwrap();
    assert_eq!(
        err.downcast_ref::<VaultRouteError>(),
        Some(&VaultRouteError::RevisionChanged)
    );
    server.await?;
    assert_reservations(ctx.store(), &[])
}

fn isolated_gateway_test(name: &str) -> Result<bool> {
    // The gateway dependency also starts a public release lookup. Confine
    // reqwest's process-wide proxy settings and the gateway flag to this child.
    const CHILD: &str = "JCODE_TEST_GATEWAY_FALLBACK_CHILD";
    if jcode_env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir()?;
        let sink = std::net::TcpListener::bind("127.0.0.1:0")?;
        let mut child = jcode_env::command(std::env::current_exe()?);
        child.env_clear();
        for key in [
            "PATH",
            "LD_LIBRARY_PATH",
            "DYLD_LIBRARY_PATH",
            "SYSTEMROOT",
            "RUST_MIN_STACK",
        ] {
            if let Some(value) = jcode_env::var_os(key) {
                child.env(key, value);
            }
        }
        let output = child
            .args([name, "--nocapture"])
            .env(CHILD, "1")
            .env("HOME", home.path())
            .env("JCODE_HOME", home.path().join("jcode"))
            .env("JCODE_TEST_SESSION", "1")
            .env("TMPDIR", home.path())
            .env("ALL_PROXY", format!("http://{}", sink.local_addr()?))
            .env("NO_PROXY", "127.0.0.1")
            .current_dir(home.path())
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "gateway test failed: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(false);
    }
    Ok(true)
}

#[tokio::test]
async fn byok_stop_retires_forks_but_not_a_staged_metered_worker() -> Result<()> {
    use jcode_serverless::auth_proxy::{AuthProxyServer, GRANT_HEADER, TenantSecretVault};
    use jcode_serverless::gateway::TURN_ID_HEADER;
    use std::time::Duration;

    if !isolated_gateway_test("byok_stop_retires_forks_but_not_a_staged_metered_worker")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let bind = "127.0.0.1:0".parse()?;
    let signer = TenantGrantSigner::new(SecretString::new("test-issuer"));
    let client_grant = signer.issue(&TenantId::remote(TEST_GRANT)?, "anthropic#2", 60);
    let proxy = AuthProxyServer::start(
        bind,
        "127.0.0.1:1".parse()?,
        signer.clone(),
        TenantSecretVault::new(),
    )
    .await?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = ServerlessGateway::start_with_handlers(
        bind,
        storage.path().into(),
        format!("http://{}", proxy.addr()),
        signer,
        GatewayHandlers {
            turn_executor: Some(Arc::new(move |ctx, _, _| {
                let tx = tx.clone();
                Box::pin(async move {
                    let staged = ctx.stage_worker_grant()?;
                    assert!(tx.send((ctx, staged)).is_ok());
                    std::future::pending().await
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()?;
    let post = |path: &str| {
        client
            .post(format!("http://{}/v1/sessions/root/{path}", gateway.addr()))
            .header(GRANT_HEADER, client_grant.expose())
    };
    let turn = tokio::spawn(
        post("turn")
            .header(TURN_ID_HEADER, "first")
            .json(&serde_json::json!({"prompt":"test", "provider":"anthropic"}))
            .send(),
    );
    let (ctx, staged) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await?
        .unwrap();
    // A real proxy denies the primary: request.provider cannot broaden a slot.
    let real = byok_provider_factory()(&ctx, "anthropic")?;
    let denied = real.complete(&[], &[], "", None).await.err().unwrap();
    assert!(denied.to_string().contains("credential unavailable (403"));

    // Each denial has a distinct next request, so even one retry fails this
    // ordered fixture. The only inference belongs to the detached worker.
    let (mut provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 403, PRIMARY_SECRET.into()),
        ("get /v1/vault/credential |slot|anthropic#2", 403, PRIMARY_SECRET.into()),
        ("post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|anthropic#2", 403, PRIMARY_SECRET.into()),
        ("get /v1/vault/routing ", 200, routing_response()),
        ("get /v1/vault/credential |slot|anthropic#2", 200, credential(ALTERNATE_SECRET)),
        (ALTERNATE_SECRET, 200, r#"{"content":[{"type":"text","text":"done"}]}"#.into()),
    ]).await;
    let jcode_serverless::CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
        unreachable!()
    };
    provider.grant = grant.clone();
    provider.set_model("claude-oauth@b:claude-sonnet-4-6")?;
    let ordinary = provider.fork();
    for error in [
        ordinary.complete(&[], &[], "", None).await.err().unwrap(),
        provider
            .fetch_secret_slot("anthropic#2", Some(1))
            .await
            .err()
            .unwrap(),
        provider
            .fetch_secret_slot_with("anthropic#2", Some(1), Some(true), Some(PRIMARY_SECRET))
            .await
            .err()
            .unwrap(),
    ] {
        let text = format!("{error:#}");
        assert!(
            text.contains("403") && !text.contains(PRIMARY_SECRET) && !text.contains(TEST_GRANT)
        );
    }
    post("turns/first/cancel")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(turn.await??.status(), reqwest::StatusCode::CONFLICT);
    assert!(rx.try_recv().is_err() && ctx.stage_worker_grant().is_err());
    for stale in [real, ordinary, provider.fork()] {
        let error = stale.complete(&[], &[], "", None).await.err().unwrap();
        assert_eq!(error.to_string(), "auth proxy access ended");
    }
    for rejected in [None, Some(PRIMARY_SECRET)] {
        let error = provider
            .fetch_secret_slot_with("anthropic#2", Some(1), Some(true), rejected)
            .await
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "auth proxy access ended");
    }
    let child = staged
        .meter(async {
            let child = provider.fork();
            drop(child.complete(&[], &[], "", None).await?);
            Ok(child)
        })
        .await?;
    server.await?;
    let error = child.complete(&[], &[], "", None).await.err().unwrap();
    assert_eq!(error.to_string(), "auth proxy access ended");
    Ok(())
}

#[tokio::test]
async fn byok_mobile_blank_chat_skips_an_unrenewable_login_only_with_pool_consent() -> Result<()> {
    use jcode_serverless::{
        auth_proxy::GRANT_HEADER,
        gateway::{STREAM_TURN_HEADER, TURN_ID_HEADER},
    };
    use serde_json::{Value, json};

    if !isolated_gateway_test(
        "byok_mobile_blank_chat_skips_an_unrenewable_login_only_with_pool_consent",
    )? {
        return Ok(());
    }
    for enrolled in [false, true] {
        let root = tempfile::tempdir()?;
        let mut snapshot: Value = serde_json::from_str(&routing_response())?;
        let alternate = &mut snapshot["routing"]["routes"][1];
        alternate["account_key"] = "anthropic-api".into();
        alternate["priority"] = 4.into();
        alternate["auto_switch"] = enrolled.into();
        let policy = ("get /v1/vault/routing ", 200, snapshot.to_string());
        let mut steps = vec![
            policy.clone(), // New chat, no model or environment selected.
            policy.clone(), // The executor reads its own policy.
            (
                "x-jcode-provider: anthropic\r\n",
                503,
                "credential refresh unavailable".into(),
            ),
            policy.clone(), // The failed login still belongs to this revision.
        ];
        if enrolled {
            steps.extend([
                (
                    "x-jcode-provider: anthropic#2\r\n",
                    200,
                    credential(ALTERNATE_SECRET),
                ),
                (
                    ALTERNATE_SECRET,
                    200,
                    json!({"content":[{"type":"text", "text":"comfortable"}]}).to_string(),
                ),
            ]);
        }
        steps.push(policy); // Fence the sequence against an extra lookup or model request.
        let (provider, server) = byok_mock(steps).await;
        let signer = TenantGrantSigner::new(SecretString::new("mobile-pool-test"));
        // Use the fixture's expected grant marker also on the gateway's discovery read.
        let grant = signer.issue(&TenantId::remote(TEST_GRANT)?, "anthropic", 60);
        let serving = provider.fork();
        let gateway = start_gateway_with(
            "127.0.0.1:0".parse()?,
            root.path().into(),
            provider.proxy_endpoint.clone(),
            signer,
            Arc::new(move |_, name| {
                assert_eq!(name, "anthropic");
                Ok(serving.fork())
            }),
            Arc::new(|_| Box::pin(async { TenantId::remote(TEST_GRANT) })),
            Arc::new(sandbox::Pool::default()),
        )
        .await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(12))
            .build()?;
        let post = |path: &str| {
            client
                .post(format!("http://{}/v1/mobile/{path}", gateway.addr()))
                .header(GRANT_HEADER, grant.expose())
        };
        let chat: Value = post("cloud")
            .json(&json!({"req":"create_session"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(chat["provider"], "anthropic");
        let id = chat["event"]["session"]["session_id"].as_str().unwrap();
        let stream = post("turn")
            .bearer_auth("phone")
            .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
            .header(STREAM_TURN_HEADER, "1")
            .json(&json!({"req":"send_message", "session_id":id, "content":"Room temperature?"}))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let end: Value = serde_json::from_str(
            stream
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap(),
        )?;
        let body = end["body"].as_str().unwrap();
        assert!(
            !stream.contains(ALTERNATE_SECRET) && !stream.contains("vault_sync_requested\":true")
        );
        if enrolled {
            assert_eq!(end["status"], "200 OK", "{body}");
            let reply: Value = serde_json::from_str(body)?;
            assert_eq!(reply["response"], "comfortable");
            assert_eq!(reply["served_account"], "anthropic-api");
            assert_eq!(
                reply["served_model"],
                jcode_provider_core::DEFAULT_CLAUDE_MODEL
            );
            assert_eq!(reply["execution_environments"], json!([]));
        } else {
            assert_eq!(end["status"], "409 Conflict");
            assert!(body.contains(&VaultRouteError::RenewalUnavailable.to_string()));
        }
        provider.fetch_routing().await?;
        server.await?;
    }
    Ok(())
}

#[tokio::test]
async fn byok_gateway_missing_exact_manifest_stops_before_credentials() -> Result<()> {
    use jcode_serverless::auth_proxy::GRANT_HEADER;
    use serde_json::json;

    if !isolated_gateway_test("byok_gateway_missing_exact_manifest_stops_before_credentials")? {
        return Ok(());
    }
    let missing = Some(VaultRouteError::ExactManifestMissing);
    let cases = [
        (
            "bare",
            200,
            r#"{"routing_revision":0,"routing":null}"#,
            missing,
        ),
        ("pin", 200, r#"{"routing_revision":1}"#, missing),
        ("legacy", 404, PRIMARY_SECRET, missing),
        ("automatic", 200, r#"{"routing_revision":1}"#, None),
        // A present, empty manifest still supports the legacy account repair.
        (
            "account",
            200,
            r#"{"routing_revision":1,"routing":{}}"#,
            Some(VaultRouteError::Missing),
        ),
        (
            "unsupported",
            200,
            r#"{"routing_revision":1,"routing":{"version":0}}"#,
            None,
        ),
        ("malformed", 200, PRIMARY_SECRET, None),
        ("unavailable", 503, PRIMARY_SECRET, None),
    ];
    // Fence each case, including the last, against extra metadata reads,
    // credential lookups or inference requests.
    let mut steps: Vec<_> = cases
        .iter()
        .map(|&(_, status, body, _)| ("get /v1/vault/routing ", status, body.to_owned()))
        .collect();
    steps.push(("get /v1/vault/routing ", 200, routing_response()));
    let (provider, server) = byok_mock(steps).await;
    let serving = provider.fork();
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("manifest-test"));
    let grant = signer.issue(&TenantId::remote("manifest-test")?, "anthropic", 60);
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        root.path().to_owned(),
        provider.proxy_endpoint.clone(),
        signer,
        Arc::new(move |_, _| Ok(serving.fork())),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    // Even the bare request restores the concrete provider default in Agent.
    for (id, _, _, conflict) in cases {
        let mut turn = json!({"prompt":"hello","provider":"anthropic"});
        if id != "bare" {
            turn["context"] = json!({
                "route":{"model":"claude-sonnet-4-6","api_method":"claude-oauth@a"},
                "allow_account_failover": id == "automatic",
            });
        }
        let response = client
            .post(format!("http://{}/v1/sessions/{id}/turn", gateway.addr()))
            .header(GRANT_HEADER, grant.expose())
            .json(&turn)
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        assert!(!body.contains(PRIMARY_SECRET) && !body.contains("claude-oauth@a"));
        if let Some(reason) = conflict {
            assert_eq!(status, reqwest::StatusCode::CONFLICT, "{id}: {body}");
            assert_eq!(
                body,
                format!("turn execution or persistence failed: {reason}"),
                "{id}"
            );
        } else {
            assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY, "{id}: {body}");
        }
    }
    provider.fetch_routing().await?;
    server.await?;
    Ok(())
}

#[tokio::test]
async fn byok_gateway_renews_claude_in_place_before_first_inference() -> Result<()> {
    use jcode_serverless::{
        auth_proxy::GRANT_HEADER,
        gateway::{CAPABILITIES_HEADER, LiveVaultSync, STREAM_TURN_HEADER, TURN_ID_HEADER},
    };
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_renews_claude_in_place_before_first_inference")? {
        return Ok(());
    }
    for (repaired, rejected_before_upload) in [(true, false), (false, false), (false, true)] {
        let storage = tempfile::tempdir()?;
        let mut fresh: Value = serde_json::from_str(&routing_response())?;
        fresh["routing_revision"] = 2.into();
        // The old slot now belongs to another account. Even an automatic
        // selection must resume the interrupted lookup by stable identity.
        fresh["routing"]["routes"][0]["account_key"] = "claude:b".into();
        fresh["routing"]["routes"][1]["account_key"] = "claude:a".into();
        let mut steps = vec![("get /v1/vault/routing ", 200, routing_response())];
        if rejected_before_upload {
            // Another session reordered the vault during the first model call.
            // A failed GET on the moved login must not ask for a new upload.
            steps.extend([
                ("get /v1/vault/credential |slot|anthropic", 200, credential(PRIMARY_SECRET)),
                (PRIMARY_SECRET, 401, "token expired".into()),
                (
                    "post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|anthropic",
                    200,
                    json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
                ),
            ]);
        } else {
            steps.extend([
                (
                    "x-jcode-provider: anthropic\r\n",
                    503,
                    "credential refresh unavailable".into(),
                ),
                // Confirm this slot still belongs to the requested login, then
                // simulate one poll before the client's sync is visible.
                ("get /v1/vault/routing ", 200, routing_response()),
                ("get /v1/vault/routing ", 200, routing_response()),
            ]);
        }
        steps.push(("get /v1/vault/routing ", 200, fresh.to_string()));
        if repaired {
            steps.extend([
                (
                    "x-jcode-provider: anthropic#2\r\n",
                    200,
                    json!({"secret": PRIMARY_SECRET, "routing_revision": 2}).to_string(),
                ),
                (
                    "sk-primary-regression-secret|model|claude-opus-5-5",
                    200,
                    json!({"content":[{"type":"text","text":"continued"}]}).to_string(),
                ),
            ]);
        } else {
            steps.push((
                "x-jcode-provider: anthropic#2\r\n",
                503,
                "credential refresh unavailable".into(),
            ));
            steps.push(("get /v1/vault/routing ", 200, fresh.to_string()));
        }
        let (provider, server) = byok_mock(steps).await;
        let endpoint = provider.proxy_endpoint.clone();
        let provider = std::sync::Mutex::new(Some(provider));
        let signer = TenantGrantSigner::new(SecretString::new("renewal-test-key"));
        let grant = signer.issue(&TenantId::remote("renewal-test")?, "anthropic", 60);
        let gateway = start_agent_gateway(
            "127.0.0.1:0".parse()?,
            storage.path().to_owned(),
            endpoint,
            signer,
            Arc::new(move |ctx, _| {
                let mut provider = provider.lock().unwrap().take().expect("only one turn");
                provider.vault_sync = LiveVaultSync::capture();
                provider.vault_routes = ctx.vault_routes().clone();
                Ok(Arc::new(provider))
            }),
        )
        .await?;
        let reply = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(6))
            .build()?
            .post(format!(
                "http://{}/v1/sessions/renewal/turn",
                gateway.addr()
            ))
            .header(GRANT_HEADER, grant.expose())
            .header(STREAM_TURN_HEADER, "1")
            .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
            .header(CAPABILITIES_HEADER, "turns.v1,turns.recovery.v1")
            .header("x-jcode-handoff", "v1")
            .json(
                &json!({"provider":"anthropic", "prompt":"continue", "context": {
                    "route": {"model":"claude-opus-5-5", "api_method":"claude-oauth@a"},
                    "allow_account_failover":repaired
                }}),
            )
            .send()
            .await?
            .text()
            .await?;
        let events: Vec<Value> = reply
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let syncs: Vec<_> = events
            .iter()
            .filter(|e| e["vault_sync_requested"] == true)
            .collect();
        if rejected_before_upload {
            assert!(syncs.is_empty(), "{reply}");
        } else {
            assert_eq!(syncs.len(), 1, "{reply}");
            assert_eq!(syncs[0]["committed"], true);
        }
        let end = events.last().unwrap();
        let body = end["body"].as_str().unwrap();
        if repaired {
            assert_eq!(end["status"], "200 OK", "{reply}");
            let result: Value = serde_json::from_str(body)?;
            assert_eq!(result["served_account"], "claude:a");
            assert_eq!(result["response"], "continued");
        } else {
            assert_eq!(end["status"], "409 Conflict", "{reply}");
            assert!(body.contains("/login"), "{body}");
            assert!(!body.contains(&VaultRouteError::Missing.to_string()));
            if !rejected_before_upload {
                assert!(body.contains("hosted turn not replayable"), "{body}");
            }
        }
        assert!(!reply.contains(PRIMARY_SECRET));
        assert!(!reply.contains(ALTERNATE_SECRET));
        server.await?;
    }
    Ok(())
}

#[test]
fn byok_unbound_model_uses_shared_defaults_without_overriding_pins() -> Result<()> {
    if !isolated_gateway_test("byok_unbound_model_uses_shared_defaults_without_overriding_pins")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let factory = byok_provider_factory();
    for (name, key, default, configured, pin) in [
        (
            "anthropic",
            "JCODE_SERVERLESS_ANTHROPIC_MODEL",
            jcode_provider_core::DEFAULT_CLAUDE_MODEL,
            "claude-sonnet-4-6",
            "claude-opus-5-5",
        ),
        (
            "openai",
            "JCODE_SERVERLESS_OPENAI_MODEL",
            jcode_provider_core::DEFAULT_OPENAI_MODEL,
            "gpt-6-luna",
            "gpt-6.1-sol",
        ),
    ] {
        let ctx = TenantContext::hosted(
            TenantId::remote("default-test")?,
            storage.path(),
            "http://127.0.0.1:1".to_owned(),
            &TenantGrantSigner::new(SecretString::new("test-signer")),
            name,
            60,
        )?;
        let provider = factory(&ctx, name)?;
        assert_eq!(provider.model(), default);
        let _override = jcode_env::EnvVarGuard::set(key, configured);
        assert_eq!(provider.model(), configured);
        provider.set_model(pin)?;
        assert_eq!(provider.model(), pin);
    }
    Ok(())
}

#[tokio::test]
async fn byok_gateway_onboarding_model_intent() -> Result<()> {
    use jcode_serverless::auth_proxy::GRANT_HEADER;
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_onboarding_model_intent")? {
        return Ok(());
    }
    let current = (
        jcode_provider_core::DEFAULT_OPENAI_MODEL,
        OPENAI_DEFAULT_REQUEST,
    );
    let legacy = (
        "gpt-6.1-sol",
        "sk-primary-regression-secret|model|gpt-6.1-sol",
    );
    for ((model, request), model_policy, account_pool, expected) in [
        (current, Some(true), true, 200),
        (current, Some(true), false, 200),
        (current, Some(false), true, 400),
        (current, None, true, 400),
        (legacy, Some(false), true, 400),
        (legacy, None, false, 400),
        (legacy, None, true, 409),
    ] {
        let storage = tempfile::tempdir()?;
        let rejection = json!({
            "detail": format!("The '{model}' model is not supported when using Codex with a ChatGPT account."),
            "error": {"type":"invalid_request_error", "code":"model_not_found", "subreason":"model_not_in_accessible_catalog"}
        });
        let mut steps = vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (request, 400, rejection.to_string()),
        ];
        if expected == 200 {
            steps.push((
                "sk-primary-regression-secret|model|gpt-6-luna",
                200,
                responses_sse("hello"),
            ));
        }
        let (provider, server) = openai_mock(steps).await;
        let signer = TenantGrantSigner::new(SecretString::new("onboarding-test-key"));
        let grant = signer.issue(&TenantId::remote("onboarding-test")?, "openai", 60);
        let gateway = start_agent_gateway(
            "127.0.0.1:0".parse()?,
            storage.path().to_owned(),
            provider.proxy_endpoint.clone(),
            signer,
            Arc::new(move |_, _| Ok(provider.fork())),
        )
        .await?;
        let mut context = json!({
            "route": {"model":model, "api_method":"openai-oauth@a"},
            "allow_account_failover": account_pool,
        });
        if let Some(enabled) = model_policy {
            context["allow_model_fallback"] = enabled.into();
        }
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(12))
            .build()?
            .post(format!(
                "http://{}/v1/sessions/new-{expected}-{account_pool}/turn",
                gateway.addr()
            ))
            .header(GRANT_HEADER, grant.expose())
            .json(&json!({"provider":"openai", "prompt":"hi", "context":context}))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.text().await?;
        server.await?;
        assert_eq!(
            status, expected,
            "{model}, {model_policy:?}, pool={account_pool}: {body}"
        );
        match status {
            200 => {
                let result: Value = serde_json::from_str(&body)?;
                assert_eq!(result["response"], "hello");
                assert_eq!(result["served_account"], "openai:a");
                assert_eq!(result["served_model"], "gpt-6-luna");
            }
            409 => {
                let offer = jcode_provider_core::parse_failover_prompt_message(&body).unwrap();
                assert_eq!(offer.from_label, model);
                assert_eq!(
                    offer.target_route.as_deref(),
                    Some("openai-oauth@a:gpt-6-luna")
                );
            }
            _ => {
                assert!(body.contains("/model"), "{body}");
                assert!(!body.contains("invalid_request_error"));
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn byok_gateway_exhausted_oauth_default_requires_pool_consent() -> Result<()> {
    use jcode_serverless::auth_proxy::GRANT_HEADER;
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_exhausted_oauth_default_requires_pool_consent")? {
        return Ok(());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(12))
        .build()?;
    for (case, expected) in [
        ("automatic", 200),
        ("pinned", 429),
        ("disabled", 429),
        ("excluded-source", 429),
        ("excluded-target", 409),
        ("all-spent", 409),
    ] {
        let storage = tempfile::tempdir()?;
        let mut snapshot: Value = serde_json::from_str(&openai_routing_response())?;
        let routing = &mut snapshot["routing"];
        routing["failover_enabled"] = (case != "disabled").into();
        routing["routes"][0]["known_exhausted"] = true.into();
        routing["routes"][0]["auto_switch"] = (case != "excluded-source").into();
        routing["routes"][1]["known_exhausted"] = (case == "all-spent").into();
        routing["routes"][1]["auto_switch"] = (case != "excluded-target").into();
        let probe = ("get /v1/vault/routing ", 200, snapshot.to_string());
        let mut steps = vec![probe.clone()];
        if expected == 200 {
            steps.extend([
                (
                    "x-jcode-provider: openai#2\r\n",
                    200,
                    credential(ALTERNATE_SECRET),
                ),
                (
                    "sk-alternate-regression-secret|model|gpt-6.3-astra",
                    200,
                    responses_sse("ok"),
                ),
            ]);
        }
        // Keep the listener open to catch even an unsuccessful credential read.
        steps.push(probe);
        let (provider, server) = openai_mock(steps).await;
        let signer = TenantGrantSigner::new(SecretString::new("quota-test-key"));
        let grant = signer.issue(&TenantId::remote("quota-test")?, "openai", 60);
        let serving = provider.fork();
        let gateway = start_agent_gateway(
            "127.0.0.1:0".parse()?,
            storage.path().to_owned(),
            provider.proxy_endpoint.clone(),
            signer,
            Arc::new(move |_, _| Ok(serving.fork())),
        )
        .await?;
        let response = client
            .post(format!("http://{}/v1/sessions/{case}/turn", gateway.addr()))
            .header(GRANT_HEADER, grant.expose())
            .json(&json!({"provider":"openai", "prompt":"hi", "context": {
                "route": {"model":"gpt-6.3-astra", "api_method":"openai-oauth@a"},
                "allow_model_fallback": false, "allow_account_failover": case != "pinned",
                "retry_recoverable_rate_limits": true
            }}))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.text().await?;
        provider.fetch_routing().await?;
        server.await?;
        assert_eq!(status, expected, "{case}: {body}");
        match status {
            200 => {
                let result: Value = serde_json::from_str(&body)?;
                assert_eq!(result["served_account"], "openai:b");
                assert_eq!(result["served_model"], "gpt-6.3-astra");
                assert_eq!(result["response"], "ok");
                assert!(result.get("session_api_cost").is_none());
            }
            429 => assert!(
                body.contains("selected serverless account has exhausted its usage quota"),
                "{case}: {body}"
            ),
            409 => assert!(
                body.contains("None of the accounts enabled for automatic switching are available"),
                "{case}: {body}"
            ),
            _ => unreachable!(),
        }
    }
    Ok(())
}

#[tokio::test]
async fn byok_gateway_v1_10_implicit_default_fallback() -> Result<()> {
    use jcode_serverless::{
        auth_proxy::GRANT_HEADER,
        gateway::{CAPABILITIES_HEADER, SERVING_MODEL_HEADER, STREAM_TURN_HEADER, TURN_ID_HEADER},
    };
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_v1_10_implicit_default_fallback")? {
        return Ok(());
    }
    let denial = json!({"error": {
        "type": "invalid_request_error", "code": "model_not_found",
        "subreason": "model_not_in_accessible_catalog"
    }});
    let quota = json!({"error": {
        "type": "usage_limit_reached", "message": "The usage limit has been reached",
        "resets_in_seconds": 3600
    }});
    for (status, reply) in [(200, responses_sse("hello")), (429, quota.to_string())] {
        let storage = tempfile::tempdir()?;
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (OPENAI_DEFAULT_REQUEST, 400, denial.to_string()),
            (
                "sk-primary-regression-secret|model|gpt-6-luna",
                status,
                reply,
            ),
            // Keep the mock listening until our post-turn probe. Any extra
            // model retry or credential lookup must fail the ordered script.
            ("get /v1/vault/routing ", 200, openai_routing_response()),
        ])
        .await;
        let signer = TenantGrantSigner::new(SecretString::new("implicit-test-key"));
        let grant = signer.issue(&TenantId::remote("implicit-test")?, "openai", 60);
        let serving = provider.fork();
        let gateway = start_agent_gateway(
            "127.0.0.1:0".parse()?,
            storage.path().to_owned(),
            provider.proxy_endpoint.clone(),
            signer,
            Arc::new(move |_, _| Ok(serving.fork())),
        )
        .await?;
        // v1.10.0 sent neither route nor allow_model_fallback for an implicit
        // selection, but did enable retries for recoverable OpenAI rate limits.
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(12))
            .build()?
            .post(format!(
                "http://{}/v1/sessions/implicit-{status}/turn",
                gateway.addr()
            ))
            .header(GRANT_HEADER, grant.expose())
            .header("x-jcode-client-version", "1.10.0+release.abcdef0.au")
            .header(CAPABILITIES_HEADER, "turns.v1,turns.recovery.v1")
            .header(TURN_ID_HEADER, "first")
            .header(STREAM_TURN_HEADER, "1")
            .header(SERVING_MODEL_HEADER, "1")
            .json(&json!({"provider":"openai", "prompt":"hi", "context": {
                "allow_account_failover": false, "retry_recoverable_rate_limits": true,
                "history": [], "system": null,
                "current_message": {"role":"user", "content":[{"type":"text", "text":"hi"}]}
            }}))
            .send()
            .await?
            .error_for_status()?;
        let stream = response.text().await?;
        provider.fetch_routing().await?;
        server.await?;
        let end: Value = serde_json::from_str(
            stream
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("data: "))
                .expect("missing turn result"),
        )?;
        assert_eq!(end["type"], "end");
        let body = end["body"].as_str().unwrap();
        if status == 200 {
            assert_eq!(end["status"], "200 OK", "{body}");
            let result: Value = serde_json::from_str(body)?;
            assert_eq!(result["response"], "hello");
            assert_eq!(result["served_account"], "openai:a");
            assert_eq!(result["served_model"], "gpt-6-luna");
        } else {
            assert_eq!(end["status"], "429 Too Many Requests", "{body}");
            assert!(
                body.contains("usage limit") && body.contains("Resets in 1h"),
                "{body}"
            );
            assert!(!body.contains("model_not_in_accessible_catalog"), "{body}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn byok_gateway_retries_overload_after_clock_without_replaying_tool() -> Result<()> {
    use jcode_serverless::{
        auth_proxy::GRANT_HEADER,
        gateway::{
            CAPABILITIES_HEADER, LiveTurnEvent as E, LiveTurnProgress, SERVING_MODEL_HEADER,
            STREAM_TURN_HEADER, TURN_ID_HEADER,
        },
    };
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_retries_overload_after_clock_without_replaying_tool")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let clock = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_item.done", "item":{"type":"function_call",
            "id":"fc_clock", "call_id":"call_clock", "name":"clock", "arguments":r#"{"action":"curr_time"}"#}}),
        json!({"type":"response.completed", "response":{"id":"response-clock"}}),
    );
    let overloaded = native_retry::openai_overload_after([
        json!({"type":"response.output_item.added", "item":{"type":"reasoning",
            "id":"rs_rejected", "summary":[]}}),
        json!({"type":"response.output_item.done", "item":{"type":"reasoning",
            "id":"rs_rejected", "summary":[], "encrypted_content":"rejected-state"}}),
    ]);
    let routing = ("get /v1/vault/routing ", 200, openai_routing_response());
    let login = (
        "x-jcode-provider: openai\r\n",
        200,
        credential(PRIMARY_SECRET),
    );
    let request =
        "authorization: bearer sk-primary-regression-secret|model|gpt-6.3-astra|effort|disabled";
    let (provider, server) = openai_mock(vec![
        routing.clone(),
        login.clone(),
        (request, 200, clock),
        routing.clone(),
        login,
        (request, 200, overloaded),
        // Only the second inference retries, without another vault lookup.
        (request, 200, responses_sse("recovered")),
        routing, // Post-turn probe catches any extra request.
    ])
    .await;
    let signer = TenantGrantSigner::new(SecretString::new("overload-test-key"));
    let grant = signer.issue(&TenantId::remote("overload-test")?, "openai", 60);
    let serving = provider.fork();
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        provider.proxy_endpoint.clone(),
        signer,
        Arc::new(move |_, _| Ok(serving.fork())),
    )
    .await?;
    let session = format!("http://{}/v1/sessions/overload", gateway.addr());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(12))
        .build()?;
    let stream = client
        .post(format!("{session}/turn"))
        .header(GRANT_HEADER, grant.expose())
        .header(CAPABILITIES_HEADER, "turns.v1,turns.recovery.v1")
        .header(TURN_ID_HEADER, "clock-turn")
        .header(STREAM_TURN_HEADER, "1")
        .header(SERVING_MODEL_HEADER, "1")
        .json(
            &json!({"provider":"openai", "prompt":"What time is it?", "context": {
                "route":{"model":"gpt-6.3-astra", "api_method":"openai-oauth@a"},
                "reasoning_effort":"persistent"
            }}),
        )
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let mut frames: Vec<Value> = stream
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let end = frames.pop().expect("missing turn result");
    assert_eq!(end["type"], "end");
    assert_eq!(end["status"], "200 OK", "{stream}");
    assert!(
        !stream.contains("rs_rejected")
            && !stream.contains("rejected-state")
            && !stream.contains("overloaded"),
        "{stream}"
    );
    let result: Value = serde_json::from_str(end["body"].as_str().unwrap())?;
    assert_eq!(result["session_id"], "overload");
    assert_eq!(result["served_account"], "openai:a");
    assert_eq!(result["served_model"], "gpt-6.3-astra");
    assert_eq!(result["response"], "recovered");

    // Check the milestones, not frame boundaries or argument chunking.
    let mut steps = Vec::new();
    let mut answer = String::new();
    for frame in frames {
        assert_eq!(frame["type"], "progress");
        let progress: LiveTurnProgress = serde_json::from_value(frame)?;
        if let Some(account) = progress.served_account {
            assert_eq!(account, "openai:a");
        }
        for event in progress.events {
            match event {
                E::ToolStart { id, name } if id == "call_clock" && name == "clock" => {
                    steps.push("start")
                }
                E::ToolExec { id } if id == "call_clock" => steps.push("exec"),
                E::ToolDone {
                    id,
                    output,
                    is_error: false,
                } if id == "call_clock" => {
                    chrono::DateTime::parse_from_rfc3339(&output)?;
                    steps.push("done");
                }
                E::Retrying { attempt: 2, .. } => steps.push("retry"),
                E::Text { text } if steps.last() == Some(&"retry") => answer.push_str(&text),
                E::ToolInput { .. } | E::Todos { .. } => {}
                other => panic!("unexpected gateway event: {other:?}"),
            }
        }
    }
    assert_eq!(steps, ["start", "exec", "done", "retry"], "{stream}");
    assert_eq!(answer, "recovered");
    let saved: Value = client
        .get(format!("{session}/turns/clock-turn/result"))
        .header(GRANT_HEADER, grant.expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(saved["turn_id"], "clock-turn");
    assert_eq!(saved["served_account"], result["served_account"]);
    assert_eq!(saved["response"], result["response"]);
    provider.fetch_routing().await?;
    server.await?;
    Ok(())
}

const PRIOR_CLOCK_ID: &str = "call_prior_clock";
const PRIOR_CLOCK_TIME: &str = "2026-12-07T14:20:00+00:00";

pub(super) fn assert_persistent_clock_history(body: &serde_json::Value) {
    use serde_json::json;

    // Inspect every call and receipt, not only the expected ID. A duplicate
    // or an unaliased function_call named clock must fail the comparison.
    let input = body["input"].as_array().unwrap();
    let replay: Vec<_> = input
        .iter()
        .filter(|item| {
            matches!(
                item["type"].as_str(),
                Some("function_call" | "function_call_output" | "configuration_update")
            )
        })
        .collect();
    assert_eq!(
        json!(replay),
        json!([
            {"type":"function_call", "call_id":PRIOR_CLOCK_ID, "name":"jcode_local_clock",
             "arguments":r#"{"action":"curr_time"}"#},
            {"type":"function_call_output", "call_id":PRIOR_CLOCK_ID, "output":PRIOR_CLOCK_TIME},
            {"type":"configuration_update", "reasoning":{"experimental":{"persistent":{"deadline":"24h"}}},
             "tools":{"add":[{"definition":{"type":"clock"}}]}}
        ])
    );
    assert!(body.get("reasoning").is_none());
    assert!(body["tools"].as_array().unwrap().iter().all(|tool| {
        tool["type"] != "clock" && tool["name"] != "clock" && tool["name"] != "jcode_local_clock"
    }));
}

#[tokio::test]
async fn byok_gateway_api_fallback_preserves_local_clock_history() -> Result<()> {
    use jcode_serverless::auth_proxy::GRANT_HEADER;
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_api_fallback_preserves_local_clock_history")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let mut manifest: Value = serde_json::from_str(&openai_routing_response())?;
    manifest["routing"]["routes"][0]["known_exhausted"] = true.into();
    manifest["routing"]["routes"][1]["account_key"] = "openai-api".into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, manifest.to_string()),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            "authorization: bearer sk-alternate-regression-secret|model|gpt-6.3-astra|effort|persistent-clock-history",
            200,
            responses_sse("ok"),
        ),
    ])
    .await;
    let signer = TenantGrantSigner::new(SecretString::new("clock-test-key"));
    let grant = signer.issue(&TenantId::remote("clock-test")?, "openai", 60);
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        provider.proxy_endpoint.clone(),
        signer,
        Arc::new(move |_, _| Ok(provider.fork())),
    )
    .await?;
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(12))
        .build()?
        .post(format!("http://{}/v1/sessions/clock/turn", gateway.addr()))
        .header(GRANT_HEADER, grant.expose())
        .json(&json!({"provider":"openai", "prompt":"continue", "context": {
            "route": {"model":"gpt-6.3-astra", "api_method":"openai-oauth@a"},
            "allow_account_failover":true, "allow_model_fallback":false, "reasoning_effort":"persistent",
            "history":[
                {"role":"user", "content":[{"type":"text", "text":"What time is it?"}]},
                {"role":"assistant", "content":[{"type":"tool_use", "id":PRIOR_CLOCK_ID, "name":"clock", "input":{"action":"curr_time"}}]},
                {"role":"user", "content":[{"type":"tool_result", "tool_use_id":PRIOR_CLOCK_ID, "content":PRIOR_CLOCK_TIME}]},
                {"role":"assistant", "content":[{"type":"text", "text":"14:20 UTC"}]}
            ]
        }}))
        .send()
        .await;
    server.await?;
    let result: Value = response?.error_for_status()?.json().await?;
    assert_eq!(result["served_account"], "openai-api");
    assert_eq!(result["served_model"], "gpt-6.3-astra");
    assert_eq!(result["response"], "ok");
    // The selected OAuth route failed over to an API key. Only the new
    // response (3 input, 2 output) is covered, not the submitted history.
    assert_eq!(
        result["session_api_cost"],
        json!({"nanos":"104000", "partial":true})
    );
    Ok(())
}

#[tokio::test]
async fn byok_gateway_streams_api_fallback_before_turn_completion() -> Result<()> {
    use futures::{AsyncBufReadExt, TryStreamExt, io::BufReader};
    use jcode_serverless::{
        auth_proxy::GRANT_HEADER,
        gateway::{
            RESPONSE_USAGE_HEADER, SERVING_MODEL_HEADER, STREAM_TURN_HEADER, TURN_ID_HEADER,
        },
    };
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_streams_api_fallback_before_turn_completion")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let mut manifest: Value = serde_json::from_str(&openai_routing_response())?;
    manifest["routing"]["routes"][0]["known_exhausted"] = true.into();
    manifest["routing"]["routes"][1]["account_key"] = "openai-api".into();
    // Withhold response.completed until the client sees the actual serving
    // identity. A progress event flushed only at turn end cannot pass.
    let (release, gate) = tokio::sync::oneshot::channel();
    let (provider, server) = native_mock(
        "openai",
        vec![
            ("get /v1/vault/routing ", 200, manifest.to_string()),
            (
                "x-jcode-provider: openai#2\r\n",
                200,
                credential(ALTERNATE_SECRET),
            ),
            (
                "authorization: bearer sk-alternate-regression-secret|model|gpt-future-native-2077",
                200,
                format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"type":"response.output_text.delta", "delta":"API fallback reply"}),
                    json!({"type":"response.completed", "response":{
                        "id":"response-test", "model":"gpt-actual-2077",
                        "usage":{"input_tokens":3, "output_tokens":2, "input_tokens_details":{"cached_tokens":2,"cache_write_tokens":0}}
                    }}),
                ),
            ),
        ],
        Some(gate),
    )
    .await;
    let signer = TenantGrantSigner::new(SecretString::new("fallback-test-key"));
    let grant = signer.issue(&TenantId::remote("fallback-test")?, "openai", 60);
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        provider.proxy_endpoint.clone(),
        signer,
        Arc::new(move |_, _| Ok(provider.fork())),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let session = format!("http://{}/v1/sessions/fallback", gateway.addr());
    let measured = json!({"input_tokens":3, "output_tokens":2, "cache_read_input_tokens":2,
        "cache_creation_input_tokens":0, "input_includes_cache":true});
    let lookup =
        async |path: &str, opt_in: Option<&str>, counters: bool, status: u16| -> Result<Value> {
            let mut request = client
                .get(format!("{session}/turns/reply/{path}"))
                .header(GRANT_HEADER, grant.expose());
            if let Some(value) = opt_in {
                request = request.header(SERVING_MODEL_HEADER, value);
            }
            if counters {
                request = request.header(RESPONSE_USAGE_HEADER, "1");
            }
            let response = request.send().await?;
            assert_eq!(response.status().as_u16(), status);
            let result: Value = response.json().await?;
            assert_eq!(result["served_account"], "openai-api");
            Ok(result)
        };
    let response = client
        .post(format!("{session}/turn"))
        .header(GRANT_HEADER, grant.expose())
        .header(TURN_ID_HEADER, "reply")
        .header(RESPONSE_USAGE_HEADER, "1")
        .header(STREAM_TURN_HEADER, "1")
        .json(&json!({
            "prompt": "reply", "provider": "openai",
            "context": {
                "route": {"model": "gpt-future-native-2077", "api_method": "openai-oauth@a"},
                "allow_account_failover": true
            }
        }))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        response.headers()[reqwest::header::CONTENT_TYPE],
        "text/event-stream"
    );
    let body = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .into_async_read();
    let mut lines = BufReader::new(body).lines();
    let mut release = Some(release);
    let mut ended = false;
    let mut models = Vec::new();
    let mut last_seq = 0;
    while let Some(line) = lines.try_next().await? {
        for secret in [ALTERNATE_SECRET, TEST_GRANT, grant.expose()] {
            assert!(
                !line.contains(secret),
                "credential leaked in gateway stream"
            );
        }
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        assert!(!ended, "unexpected event after terminal response");
        let frame: Value = serde_json::from_str(data)?;
        if frame["type"] == "end" {
            assert!(release.is_none(), "no live serving account before end");
            assert_eq!(frame["status"], "200 OK");
            let receipt: Value = serde_json::from_str(frame["body"].as_str().unwrap())?;
            assert_eq!(receipt["response"], "API fallback reply");
            assert_eq!(receipt["served_account"], "openai-api");
            assert_eq!(receipt["served_model"], "gpt-actual-2077");
            assert!(receipt.get("session_api_cost").is_none(), "unknown model");
            assert_eq!(receipt["response_usage"], measured);
            assert!(receipt.get("usage").is_none());
            assert!(receipt.get("api_cost_usd").is_none());
            ended = true;
        } else if let Some(account) = frame.get("served_account") {
            assert_eq!(frame["type"], "progress");
            assert_eq!(account, "openai-api");
            let seq = frame["seq"].as_u64().unwrap();
            assert!(seq > last_seq);
            last_seq = seq;
            models.push(frame["served_model"].as_str().unwrap().to_owned());
            if let Some(release) = release.take() {
                assert!(frame.get("response_usage").is_none());
                let poll = lookup("progress", None, true, 200).await?;
                assert!(poll.get("response_usage").is_none());
                assert_eq!(poll["served_model"], "gpt-future-native-2077");
                let old = lookup("result", None, false, 202).await?;
                assert!(old.get("served_model").is_none());
                let new = lookup("result", Some("1"), true, 202).await?;
                assert!(new.get("response_usage").is_none());
                assert_eq!(new["served_model"], poll["served_model"]);
                release.send(()).unwrap();
            }
        }
    }
    assert!(ended, "missing terminal response");
    assert_eq!(models, ["gpt-future-native-2077", "gpt-actual-2077"]);
    for (opt_in, counters) in [
        (None, false),
        (Some("0"), false),
        (Some("1"), false),
        (Some("1"), true),
    ] {
        let result = lookup("result", opt_in, counters, 200).await?;
        let mut expected = json!({
            "session_id":"fallback", "turn_id":"reply", "response":"API fallback reply",
            "served_account":"openai-api"
        });
        if opt_in == Some("1") {
            expected["served_model"] = "gpt-actual-2077".into();
        }
        if counters {
            expected["response_usage"] = measured.clone();
        }
        assert_eq!(result, expected);
    }
    server.await?;
    Ok(())
}
