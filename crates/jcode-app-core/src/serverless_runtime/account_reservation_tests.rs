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
