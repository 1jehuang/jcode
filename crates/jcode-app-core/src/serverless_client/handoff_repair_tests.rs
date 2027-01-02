use super::*;

#[tokio::test]
async fn live_worker_can_repair_its_own_missing_route_without_reposting() -> Result<()> {
    live_vault_repair(false).await
}

#[tokio::test]
async fn live_relay_can_renew_before_inference_without_reposting() -> Result<()> {
    live_vault_repair(true).await
}

async fn live_vault_repair(renewal: bool) -> Result<()> {
    use jcode_serverless::auth_proxy::{AuthProxyServer, TenantGrantSigner, TenantSecretVault};
    use jcode_serverless::gateway::{
        GatewayHandlers, LiveVaultSync, ServerlessGateway, TurnResult,
    };
    use jcode_serverless::{SecretString, TenantId};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _token = jcode_env::EnvVarGuard::set("JCODE_API_KEY", "test-account-only");
    let label = crate::auth::codex::upsert_account_from_tokens(
        &crate::auth::codex::primary_account_label(),
        "fixture-oauth",
        "fixture-refresh",
        None,
        Some(9_999_999_999_999),
    )?;
    let key = format!("openai:{label}");
    let _keys = jcode_env::EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, &key);
    let signer = TenantGrantSigner::new(SecretString::new("sync-test"));
    let tenant = TenantId::remote("sync-tenant")?;
    let vault = TenantSecretVault::new();
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse()?,
        "127.0.0.1:1".parse()?,
        signer.clone(),
        vault.clone(),
    )
    .await?;
    let grant = signer.issue(&tenant, "openai", 600);
    let root = tempfile::tempdir()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let attempts = calls.clone();
    let observed = vault.clone();
    let expected = key.clone();
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        format!("http://{}", proxy.addr()),
        signer,
        GatewayHandlers {
            account_verifier: Some(Arc::new(|token| {
                Box::pin(async move {
                    anyhow::ensure!(token == "test-account-only", "invalid token");
                    TenantId::remote("sync-tenant")
                })
            })),
            worker_attach: Some(Arc::new(|_, _, mut socket, _, _, _, _| {
                Box::pin(async move {
                    let _ = socket.read_u8().await;
                })
            })),
            turn_executor: Some(Arc::new(move |ctx, _, req| {
                let observed = observed.clone();
                let expected = expected.clone();
                assert_eq!(attempts.fetch_add(1, Ordering::SeqCst), 0);
                Box::pin(async move {
                    // A scheduled worker may start before the first text/tool event.
                    let signal = LiveVaultSync::capture();
                    assert!(!signal.request());
                    if renewal {
                        assert!(signal.request_renewal(&expected));
                        assert!(!signal.request_renewal(&expected));
                    } else {
                        tokio::spawn(async move {
                            signal.worker_dispatched();
                            assert!(signal.request());
                            assert!(signal.request());
                        })
                        .await?;
                    }
                    let owner = ctx.tenant_id().as_key();
                    while observed.routing_snapshot(owner)["routing_revision"] == 0 {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    assert_eq!(
                        observed.routing_snapshot(owner)["routing"]["routes"][0]["account_key"],
                        expected
                    );
                    Ok(TurnResult {
                        response: "continued".into(),
                        served_account: Some(expected),
                        context: req.context,
                        usage: None,
                    })
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: format!("http://{}", gateway.addr()),
        grant: grant.expose().into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("openai".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(sandbox.root().to_owned()),
    };
    provider.set_session_id("repair-test");
    provider.set_model(&format!("openai-oauth@{label}:gpt-future-2077"))?;
    let (_, context) = conversation::prepare_turn(&[Message::user("one turn")], "")?;
    let wrong = reupload_local_vault(
        &provider.gateway_url,
        "openai",
        "other:openai:0.sig",
        Some(&context),
        None,
    )
    .await
    .unwrap_err();
    assert!(wrong.to_string().contains("account changed"));
    assert_eq!(
        vault.routing_snapshot(tenant.as_key())["routing_revision"],
        0
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = provider
            .complete(&[Message::user("one turn")], &[], "", None)
            .await?;
        let mut reply = String::new();
        while let Some(event) = stream.next().await {
            if let StreamEvent::TextDelta(text) = event? {
                reply.push_str(&text);
            }
        }
        assert_eq!(reply, "continued");
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        vault.routing_snapshot(tenant.as_key())["routing_revision"],
        1
    );
    assert_eq!(provider.serving_account_key().as_ref(), Some(&key));
    Ok(())
}

#[tokio::test]
async fn form_requires_a_full_terminal_and_cannot_replay_after_text() {
    use jcode_form_wire::{self as wire, Tag};
    let prefix = || {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
            wire::TURN_MIME
        )
        .into_bytes()
    };
    let mut complete = prefix();
    let end = wire::end("200 OK", r#"{"response":"done"}"#).unwrap();
    complete.extend_from_slice(&end);
    assert_eq!(after_submission(&complete).await.unwrap(), "done");
    complete.pop();
    assert_unknown(after_submission(&complete).await.unwrap_err());
    for (tag, payload) in [
        (
            Tag::Progress,
            br#"{"type":"end","status":"200 OK","body":"{}"}"#.as_slice(),
        ),
        (Tag::Text, &[255]),
        (Tag::Ping, &[0; 8]),
    ] {
        let mut malformed = prefix();
        wire::append(&mut malformed, tag, payload).unwrap();
        malformed.extend_from_slice(&end);
        assert_unknown(after_submission(&malformed).await.unwrap_err());
    }
    let mut conflict = prefix();
    wire::append(&mut conflict, Tag::Text, b"data: end\n\n").unwrap();
    conflict.extend(wire::end("409 Conflict","turn execution or persistence failed: selected serverless account is not in the uploaded vault").unwrap());
    assert_unknown(after_submission(&conflict).await.unwrap_err());
}
