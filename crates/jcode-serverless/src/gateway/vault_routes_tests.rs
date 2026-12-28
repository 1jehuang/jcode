use super::*;
use crate::gateway::{TurnRequest, handoff};
use crate::{SecretString, TenantContext, TenantId};
use serde_json::json;

fn context(root: &std::path::Path, tenant: &str) -> TenantContext {
    TenantContext::remote(
        TenantId::remote(tenant).unwrap(),
        root,
        "http://unused",
        SecretString::new("fixture"),
    )
    .unwrap()
}

fn snapshot(names: &[&str]) -> AuthExchangeRequest {
    let mut credentials = serde_json::Map::new();
    let mut routes = vec![];
    for (i, name) in names.iter().enumerate() {
        let slot = if i == 0 {
            "openai".to_owned()
        } else {
            format!("openai#{}", i + 1)
        };
        credentials.insert(slot.clone(), json!(format!("fixture-key-{i}")));
        routes
            .push(json!({"slot":slot,"provider":"openai","account_key":format!("openai:{name}")}));
    }
    serde_json::from_value(
        json!({"account_token":"fixture", "provider":"openai", "credentials":credentials,
        "routing":{"version":1,"failover_enabled":true,"routes":routes}}),
    )
    .unwrap()
}

fn first(request: &AuthExchangeRequest) -> &VaultAccountRoute {
    &request.routing.as_ref().unwrap().routes[0]
}

#[tokio::test(start_paused = true)]
async fn health_lease_is_bounded_tenant_scoped_and_independent_of_import() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = context(dir.path(), "owner");
    let peer = context(dir.path(), "owner");
    let other = context(dir.path(), "other");
    let lock = owner
        .store()
        .scoped_lock_file("routing/account-health-v1.lock")?;
    lock.try_lock_shared()?;
    peer.store().with_account_health(false, || Ok(())).await?;
    assert!(
        peer.store()
            .with_account_health(true, || -> Result<()> { panic!("writer raced reader") })
            .await
            .is_err()
    );
    lock.unlock()?;
    lock.try_lock()?;
    assert!(
        peer.store()
            .with_account_health(false, || -> Result<()> { panic!("reader raced writer") })
            .await
            .is_err()
    );
    other.store().with_account_health(true, || Ok(())).await?;
    assert!(
        begin_import(peer.store(), &snapshot(&["other"]))
            .await?
            .is_some()
    );
    lock.unlock()?;
    peer.store()
        .with_account_health(true, || {
            assert!(matches!(
                lock.try_lock_shared(),
                Err(TryLockError::WouldBlock)
            ));
            Ok(())
        })
        .await?;
    lock.try_lock()?;
    Ok(())
}

#[tokio::test]
async fn only_live_identities_are_required_and_only_in_the_owning_tenant() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let a = context(dir.path(), "alice");
    let b = context(dir.path(), "bob");
    let old = snapshot(&["active", "idle"]);
    let new = snapshot(&["other"]);
    a.vault_routes().read().await?.reserve(Some(first(&old)))?;
    let writer = context(dir.path(), "alice");
    assert!(begin_import(writer.store(), &new).await?.is_none());
    assert!(begin_import(b.store(), &new).await?.is_some());
    for names in [&["active", "active"][..], &["idle"][..]] {
        assert!(
            begin_import(writer.store(), &snapshot(names))
                .await?
                .is_none()
        );
    }
    let mut wrong = snapshot(&["active"]);
    wrong.routing.as_mut().unwrap().routes[0].provider = "anthropic".into();
    assert!(begin_import(writer.store(), &wrong).await?.is_none());
    let mut legacy = snapshot(&["active"]);
    legacy.routing = None;
    assert!(begin_import(writer.store(), &legacy).await?.is_none());
    // Slot movement, refresh and removing an unused login are all valid.
    assert!(
        begin_import(writer.store(), &snapshot(&["other", "active"]))
            .await?
            .is_some()
    );
    let worker = a.vault_routes().clone();
    drop(a);
    assert!(begin_import(writer.store(), &new).await?.is_none());
    drop(worker);
    assert!(begin_import(writer.store(), &new).await?.is_some());
    assert!(markers(writer.store())?.is_empty());
    Ok(())
}

#[tokio::test]
#[cfg(unix)]
async fn inherited_marker_descriptor_cannot_outlive_the_last_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = context(dir.path(), "owner");
    let writer = context(dir.path(), "owner");
    let initial = snapshot(&["active"]);
    let replacement = snapshot(&["different"]);
    owner
        .vault_routes()
        .read()
        .await?
        .reserve(Some(first(&initial)))?;
    let worker = owner.vault_routes().clone();
    // Like a child between fork and exec: same open file description, no
    // ownership of the turn or authority to reserve a credential.
    let inherited = worker.held.lock().unwrap()[&identity(first(&initial))]
        .0
        .try_clone()?;
    drop(owner);
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    drop(worker);
    assert!(begin_import(writer.store(), &replacement).await?.is_some());
    assert!(markers(writer.store())?.is_empty());
    drop(inherited);
    Ok(())
}

#[tokio::test]
#[cfg(unix)]
async fn inherited_gate_descriptor_cannot_extend_a_finished_transaction() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = context(dir.path(), "owner");
    for writer in [false, true] {
        let lease = gate(owner.store(), writer).await?;
        let inherited = lease.0.try_clone()?;
        let next = owner
            .store()
            .scoped_lock_file(format!("{DIRECTORY}/{GATE}"))?;
        assert!(matches!(next.try_lock(), Err(TryLockError::WouldBlock)));
        drop(lease);
        next.try_lock()?;
        next.unlock()?;
        drop(inherited);
    }
    Ok(())
}

#[tokio::test]
async fn registration_cannot_cross_import_and_import_cannot_cross_renewal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = context(dir.path(), "owner");
    let writer = context(dir.path(), "owner");
    let request = snapshot(&["old"]);
    let import = begin_import(writer.store(), &request).await?.unwrap();
    let mut read = std::pin::pin!(reader.vault_routes().read());
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut read)
            .await
            .is_err()
    );
    drop(import);
    let access = read.await?;
    let replacement = snapshot(&["new"]);
    let mut import = std::pin::pin!(begin_import(writer.store(), &replacement));
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut import)
            .await
            .is_err()
    );
    access.reserve(Some(first(&request)))?;
    drop(access);
    assert!(import.await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pending_handoff_survives_old_owner_exit_then_transfers_without_a_gap() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let old = context(dir.path(), "alice");
    let writer = context(dir.path(), "alice");
    let replacement = snapshot(&["new"]);
    old.vault_routes()
        .read()
        .await?
        .reserve(Some(first(&snapshot(&["active"]))))?;
    let body = br#"{"prompt":"hello","provider":"openai"}"#;
    let req: TurnRequest = serde_json::from_slice(body)?;
    let lease = handoff::Lease::acquire(&old, "session")?.unwrap();
    let token = lease
        .publish(
            "turn",
            &req,
            body,
            Some("openai#2"),
            json!({"completed":1}),
            None,
        )
        .await?;
    drop(lease);
    drop(old);
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    let next = context(dir.path(), "alice");
    let lease = handoff::Lease::acquire(&next, "session")?.unwrap();
    let resume = handoff::Resume {
        token: &token,
        body,
        scope: None,
        grant_provider: Some("openai#2"),
    };
    for invalid in [
        handoff::Resume {
            token: "wrong",
            ..resume
        },
        handoff::Resume {
            grant_provider: Some("openai"),
            ..resume
        },
        handoff::Resume {
            grant_provider: None,
            ..resume
        },
    ] {
        assert!(lease.admit("turn", Some(invalid)).await.is_err());
        assert!(next.store().read_optional(bridge_path(&token))?.is_some());
        assert!(begin_import(writer.store(), &replacement).await?.is_none());
    }
    assert!(lease.admit("turn", Some(resume)).await?.is_some());
    assert!(lease.admit("turn", Some(resume)).await.is_err());
    assert!(next.store().read_optional(bridge_path(&token))?.is_none());
    drop(lease);
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    drop(next);
    assert!(begin_import(writer.store(), &replacement).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn pending_oauth_handoff_needs_a_slot_check_even_without_a_live_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let current = context(dir.path(), "owner");
    let writer = context(dir.path(), "owner");
    let mut reordered = snapshot(&["unused", "active"]);
    reordered.oauth_credentials.insert(
        "openai#2".into(),
        json!({
            "provider":"openai", "refresh_token":"test-only", "expires_at_unix_ms":1
        }),
    );
    let routes = current.vault_routes();
    routes
        .read()
        .await?
        .reserve(Some(first(&snapshot(&["active"]))))?;
    assert!(routes.bridge("pending", now_unix_s() + 60).await?);
    // The marker and the pending receipt refer to the same identity.
    {
        let guard = begin_import(writer.store(), &reordered).await?.unwrap();
        assert_eq!(guard.live_oauth.len(), 1);
        assert_eq!(guard.live_oauth[0].slot, "openai#2");
    }
    drop(current);
    let pending = begin_import(writer.store(), &reordered).await?.unwrap();
    assert_eq!(pending.live_oauth.len(), 1);
    drop(pending);
    reordered.oauth_credentials.clear();
    let omitted = begin_import(writer.store(), &reordered).await?.unwrap();
    assert_eq!(omitted.live_oauth.len(), 1);
    drop(omitted);
    writer.store().remove_scoped(bridge_path("pending"))?;
    assert!(
        begin_import(writer.store(), &reordered)
            .await?
            .unwrap()
            .live_oauth
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn native_login_type_does_not_depend_on_incoming_renewal_data() -> Result<()> {
    for (provider, key, oauth) in [
        ("anthropic", "claude:active", true),
        ("openai", "openai:active", true),
        ("anthropic", "claude", true),
        ("openai", "openai", true),
        ("anthropic", "anthropic-api", false),
        ("openai", "openai-api", false),
        ("gemini", "gemini", false),
    ] {
        let dir = tempfile::tempdir()?;
        let active = context(dir.path(), "owner");
        let upload: AuthExchangeRequest = serde_json::from_value(json!({
            "account_token":"fixture", "provider":provider, "credentials":{(provider):"fixture"},
            "routing":{"version":1,"routes":[{"provider":provider,"slot":provider,"account_key":key}]}
        }))?;
        active
            .vault_routes()
            .read()
            .await?
            .reserve(Some(first(&upload)))?;
        let guard = begin_import(active.store(), &upload).await?.unwrap();
        assert_eq!(guard.live_oauth.len(), usize::from(oauth), "{key}");
    }
    Ok(())
}

#[tokio::test]
async fn abandoned_bridge_expires_and_legacy_primary_requires_no_writes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = context(dir.path(), "alice");
    let writer = context(dir.path(), "alice");
    let replacement = snapshot(&["new"]);
    ctx.vault_routes().read().await?.reserve(None)?;
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    assert!(
        ctx.vault_routes()
            .bridge("never-resumed", now_unix_s() - 1)
            .await?
    );
    drop(ctx);
    assert!(begin_import(writer.store(), &replacement).await?.is_some());
    assert!(markers(writer.store())?.is_empty());
    Ok(())
}

#[tokio::test]
async fn competing_sign_in_preserves_active_turn_across_two_gateways() -> Result<()> {
    use crate::auth_proxy::{AuthProxyServer, GRANT_HEADER, TenantGrantSigner, TenantSecretVault};
    use crate::gateway::{GatewayHandlers, ServerlessGateway, TurnExecutor, TurnResult};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    let dir = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("isolated-signer"));
    let vault = TenantSecretVault::new();
    let bind = "127.0.0.1:0".parse()?;
    let proxy =
        AuthProxyServer::start(bind, "127.0.0.1:1".parse()?, signer.clone(), vault.clone()).await?;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let executor: TurnExecutor = {
        let (entered, release, calls) = (entered.clone(), release.clone(), calls.clone());
        let vault = vault.clone();
        Arc::new(move |ctx, _, _| {
            let (entered, release, vault) = (entered.clone(), release.clone(), vault.clone());
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let tenant = ctx.tenant_id().as_key();
                let policy = vault.routing_snapshot(tenant);
                let route: VaultAccountRoute =
                    serde_json::from_value(policy["routing"]["routes"][0].clone())?;
                assert_eq!(route.account_key, "openai:active");
                ctx.vault_routes().read().await?.reserve(Some(&route))?;
                entered.notify_one();
                release.notified().await;
                let updated = vault.routing_snapshot(tenant);
                assert_eq!(
                    updated["routing"]["routes"][1]["account_key"],
                    route.account_key
                );
                assert_eq!(vault.get(tenant, "openai#2").unwrap().expose(), "rotated");
                Ok(TurnResult {
                    usage: None,
                    response: "finished once".into(),
                    context: None,
                    served_account: Some(route.account_key),
                })
            })
        })
    };
    let start = |executor| {
        ServerlessGateway::start_with_handlers(
            bind,
            dir.path().into(),
            format!("http://{}", proxy.addr()),
            signer.clone(),
            GatewayHandlers {
                account_verifier: Some(Arc::new(|token| {
                    Box::pin(async move {
                        ensure!(token == "fixture", "unknown account");
                        TenantId::remote("owner")
                    })
                })),
                turn_executor: executor,
                ..Default::default()
            },
        )
    };
    let old = start(Some(executor)).await?;
    let new = start(None).await?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let exchange = |request: &AuthExchangeRequest| {
        http.post(format!("http://{}/v1/auth/exchange", new.addr()))
            .json(&json!({
                "account_token": request.account_token,
                "provider": request.provider,
                "credentials": request.credentials,
                "routing": request.routing,
            }))
            .send()
    };
    let initial = snapshot(&["active", "unneeded"]);
    let grant: serde_json::Value = exchange(&initial).await?.error_for_status()?.json().await?;
    let before = vault.routing_snapshot("owner");
    let turn = tokio::spawn(
        http.post(format!("http://{}/v1/sessions/demo/turn", old.addr()))
            .header(GRANT_HEADER, grant["grant"].as_str().unwrap())
            .json(&json!({"provider":"openai","prompt":"once"}))
            .send(),
    );
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await?;
    let partial = snapshot(&["another"]);
    let mut legacy = partial.clone();
    legacy.routing = None;
    for candidate in [&partial, &legacy, &snapshot(&["active", "active"])] {
        let conflict = exchange(candidate).await?;
        assert_eq!(conflict.status(), 409);
        let text = conflict.text().await?;
        assert!(text.contains("No credentials changed"));
        assert!(!text.contains("fixture") && !text.contains("openai:") && !text.contains("grant"));
        assert_eq!(vault.routing_snapshot("owner"), before);
        assert_eq!(
            vault.get("owner", "openai").unwrap().expose(),
            "fixture-key-0"
        );
    }
    legacy.credentials.clear();
    assert_eq!(exchange(&legacy).await?.status(), 200);
    assert_eq!(vault.routing_snapshot("owner"), before);
    let mut reorder = snapshot(&["another", "active"]);
    reorder
        .credentials
        .insert("openai#2".into(), "rotated".into());
    assert_eq!(exchange(&reorder).await?.status(), 200);
    release.notify_one();
    let response = turn.await??.error_for_status()?.text().await?;
    assert!(response.contains("finished once"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(exchange(&partial).await?.status(), 200);
    assert!(vault.get("owner", "openai#2").is_none());
    Ok(())
}
