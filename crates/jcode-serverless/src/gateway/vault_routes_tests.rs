use super::*;
use crate::gateway::{TurnRequest, handoff};
use crate::{SecretString, TenantContext, TenantId};
use serde_json::json;

fn context(root: &std::path::Path, tenant: &str) -> TenantContext {
    TenantContext::remote(
        TenantId::remote(tenant).unwrap(),
        root,
        "http://unused".into(),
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
        .publish("turn", &req, body, json!({"completed":1}), None)
        .await?;
    drop(lease);
    drop(old);
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    let next = context(dir.path(), "alice");
    let lease = handoff::Lease::acquire(&next, "session")?.unwrap();
    assert!(lease.admit("turn", Some(("wrong", body))).await.is_err());
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    assert!(lease.admit("turn", Some((&token, body))).await?.is_some());
    assert!(lease.admit("turn", Some((&token, body))).await.is_err());
    assert!(next.store().read_optional(bridge_path(&token))?.is_none());
    drop(lease);
    assert!(begin_import(writer.store(), &replacement).await?.is_none());
    drop(next);
    assert!(begin_import(writer.store(), &replacement).await?.is_some());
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
