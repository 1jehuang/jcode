use super::*;
use crate::isolation::credential_key;
use jcode_provider_core::{VaultAccountRoute, VaultRoutingManifest};

const FIRST: &str = "anthropic";
const SECOND: &str = "anthropic#2";
const THIRD: &str = "anthropic#3";

#[derive(Clone, Copy)]
struct Login {
    account_key: &'static str,
    access: &'static str,
    refresh: &'static str,
    expiry: u64,
}

const A: Login = Login {
    account_key: "claude:a",
    access: "access-a",
    refresh: "refresh-a",
    expiry: 1,
};
const B: Login = Login {
    account_key: "claude:b",
    access: "access-b",
    refresh: "refresh-b",
    expiry: 2,
};
const ROTATED_A: Login = Login {
    access: "rotated-access-a",
    refresh: "rotated-refresh-a",
    expiry: 101,
    ..A
};
const ROTATED_B: Login = Login {
    access: "rotated-access-b",
    refresh: "rotated-refresh-b",
    expiry: 102,
    ..B
};

fn oauth_for(slot: &str, login: Login) -> oauth::OAuthCredential {
    serde_json::from_value(serde_json::json!({
        "provider": slot.split('#').next().unwrap(),
        "refresh_token": login.refresh,
        "expires_at_unix_ms": login.expiry,
    }))
    .unwrap()
}

fn upload(slots: &[(&str, Login)]) -> VaultImport {
    let mut routing = VaultRoutingManifest::default();
    let mut credentials = HashMap::new();
    let mut oauth_credentials = HashMap::new();
    for &(slot, login) in slots {
        routing.routes.push(VaultAccountRoute {
            slot: slot.into(),
            provider: slot.split('#').next().unwrap().into(),
            account_key: login.account_key.into(),
            ..Default::default()
        });
        credentials.insert(slot.into(), login.access.into());
        oauth_credentials.insert(slot.into(), oauth_for(slot, login));
    }
    VaultImport::Snapshot {
        credentials,
        routing,
        oauth_credentials,
    }
}

// Simulate a completed rotation without contacting a provider or changing the upload origins.
fn rotate(vault: &TenantSecretVault, tenant: &TenantId, slots: &[(&str, Login)]) {
    let mut state = vault.state.write().unwrap();
    for &(slot, login) in slots {
        let key = credential_key(tenant.as_key(), slot);
        state
            .secrets
            .insert(key.clone(), SecretString::new(login.access));
        state.oauth.insert(key, oauth_for(slot, login));
    }
    vault.persist_rotated_state(&state).unwrap();
}

fn assert_slots(vault: &TenantSecretVault, tenant: &TenantId, expected: &[(&str, Login)]) {
    let state = vault.state.read().unwrap();
    let routes = &state.routing[tenant.as_key()].routes;
    assert_eq!(routes.len(), expected.len());
    for (route, &(slot, login)) in routes.iter().zip(expected) {
        assert_eq!(route.slot, slot);
        assert_eq!(route.account_key, login.account_key);
        let key = credential_key(tenant.as_key(), slot);
        assert_eq!(state.secrets[&key].expose(), login.access, "{slot}");
        let oauth = &state.oauth[&key];
        assert_eq!(
            oauth.refresh_fingerprint(),
            oauth_for(slot, login).refresh_fingerprint(),
            "{slot}"
        );
        assert_eq!(oauth.expires_at_unix_ms, login.expiry, "{slot}");
    }
}

#[test]
fn rotated_accounts_follow_a_slot_swap_across_restarts_and_identical_reimport() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vault.json");
    let tenant = TenantId::remote("reorder").unwrap();
    let vault = TenantSecretVault::open(&path).unwrap();
    vault
        .import(&tenant, upload(&[(FIRST, A), (SECOND, B)]))
        .unwrap();
    rotate(&vault, &tenant, &[(FIRST, ROTATED_A), (SECOND, ROTATED_B)]);
    drop(vault);

    let swapped = [(FIRST, B), (SECOND, A)];
    let expected = [(FIRST, ROTATED_B), (SECOND, ROTATED_A)];
    let vault = TenantSecretVault::open(&path).unwrap();
    vault.import(&tenant, upload(&swapped)).unwrap();
    assert_slots(&vault, &tenant, &expected);
    drop(vault);

    let vault = TenantSecretVault::open(&path).unwrap();
    assert_slots(&vault, &tenant, &expected);
    vault.import(&tenant, upload(&swapped)).unwrap();
    assert_slots(&vault, &tenant, &expected);
}

#[test]
fn changed_access_or_refresh_is_authoritative_during_a_swap() {
    let tenant = TenantId::remote("relogin").unwrap();
    let vault = TenantSecretVault::new();
    vault
        .import(&tenant, upload(&[(FIRST, A), (SECOND, B)]))
        .unwrap();
    rotate(&vault, &tenant, &[(FIRST, ROTATED_A), (SECOND, ROTATED_B)]);

    let new_a = Login {
        access: "new-login-access",
        ..A
    };
    let new_b = Login {
        refresh: "new-login-refresh",
        ..B
    };
    let swapped = [(FIRST, new_b), (SECOND, new_a)];
    vault.import(&tenant, upload(&swapped)).unwrap();
    assert_slots(&vault, &tenant, &swapped);
}

#[test]
fn duplicate_old_identity_cannot_supply_a_different_slot() {
    let tenant = TenantId::remote("duplicate-old").unwrap();
    // Both matching origins and a single matching origin must fail the uniqueness check.
    for duplicate in [
        A,
        Login {
            account_key: A.account_key,
            ..B
        },
    ] {
        let vault = TenantSecretVault::new();
        vault
            .import(&tenant, upload(&[(FIRST, A), (SECOND, duplicate)]))
            .unwrap();
        rotate(&vault, &tenant, &[(FIRST, ROTATED_A), (SECOND, ROTATED_A)]);

        vault.import(&tenant, upload(&[(THIRD, A)])).unwrap();
        assert_slots(&vault, &tenant, &[(THIRD, A)]);
    }
}

#[test]
fn duplicate_new_identity_preserves_only_an_exact_same_slot_match() {
    let tenant = TenantId::remote("duplicate-new").unwrap();
    for (target, expected) in [(FIRST, ROTATED_A), (SECOND, A)] {
        let vault = TenantSecretVault::new();
        vault.import(&tenant, upload(&[(FIRST, A)])).unwrap();
        rotate(&vault, &tenant, &[(FIRST, ROTATED_A)]);

        vault
            .import(&tenant, upload(&[(target, A), (THIRD, A)]))
            .unwrap();
        assert_slots(&vault, &tenant, &[(target, expected), (THIRD, A)]);
    }
}

#[test]
fn matching_original_pair_cannot_cross_tenant_provider_or_account() {
    let tenant = TenantId::remote("owner").unwrap();
    let other = TenantId::remote("other").unwrap();
    let vault = TenantSecretVault::new();
    vault.import(&tenant, upload(&[(FIRST, A)])).unwrap();
    rotate(&vault, &tenant, &[(FIRST, ROTATED_A)]);

    vault.import(&other, upload(&[(SECOND, A)])).unwrap();
    assert_slots(&vault, &other, &[(SECOND, A)]);
    assert_slots(&vault, &tenant, &[(FIRST, ROTATED_A)]);

    let renamed = Login {
        account_key: B.account_key,
        ..A
    };
    let changed = [("openai", A), (SECOND, renamed)];
    vault.import(&tenant, upload(&changed)).unwrap();
    assert_slots(&vault, &tenant, &changed);
}

#[tokio::test]
async fn import_waits_for_the_rotating_reader_but_not_another_tenant() {
    use std::future::Future;
    use std::task::{Context, Waker};

    let vault = TenantSecretVault::new();
    let tenant = TenantId::remote("renewing").unwrap();
    let other = TenantId::remote("unrelated").unwrap();
    vault
        .import_snapshot(&tenant, upload(&[(FIRST, A)]))
        .await
        .unwrap();
    let locks = vault.tenant_locks(tenant.as_key());
    let slot = locks.slot(FIRST);
    let rotating = slot.lock().await;
    // Park the real credential read behind an in-progress refresh. The rejected
    // access differs after rotation, so resolving the read never goes online.
    let mut read =
        std::pin::pin!(vault.refreshed_credential(tenant.as_key(), FIRST, Some(A.access)));
    let mut import = std::pin::pin!(vault.import_snapshot(&tenant, upload(&[(SECOND, A)])));
    let mut independent = std::pin::pin!(vault.import_snapshot(&other, upload(&[(FIRST, B)])));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(read.as_mut().poll(&mut cx).is_pending());
    assert!(import.as_mut().poll(&mut cx).is_pending());
    assert!(matches!(
        independent.as_mut().poll(&mut cx),
        std::task::Poll::Ready(Ok((1, _)))
    ));
    assert_slots(&vault, &tenant, &[(FIRST, A)]);
    rotate(&vault, &tenant, &[(FIRST, ROTATED_A)]);
    drop(rotating);
    let snapshot = read.await.unwrap().unwrap();
    assert_eq!(snapshot["secret"], ROTATED_A.access);
    assert_eq!(snapshot["routing_revision"], 1);
    assert_eq!(import.await.unwrap(), (1, vec![SECOND.to_owned()]));
    assert!(vault.get(tenant.as_key(), FIRST).is_none());
    assert_slots(&vault, &tenant, &[(SECOND, ROTATED_A)]);
    assert_slots(&vault, &other, &[(FIRST, B)]);
}

#[tokio::test]
async fn forwarding_and_native_reads_wait_for_snapshot_publication() {
    use std::future::Future;
    use std::task::{Context, Waker};

    let vault = TenantSecretVault::new();
    let tenant = TenantId::remote("publishing").unwrap();
    let locks = vault.tenant_locks(tenant.as_key());
    let writing = locks.snapshot.write().await;
    let mut native = std::pin::pin!(vault.refreshed_credential(tenant.as_key(), FIRST, None));
    let mut forwarded = std::pin::pin!(vault.refreshed_secret(tenant.as_key(), FIRST));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(native.as_mut().poll(&mut cx).is_pending());
    assert!(forwarded.as_mut().poll(&mut cx).is_pending());
    let fresh = Login {
        expiry: u64::MAX,
        ..A
    };
    vault.import(&tenant, upload(&[(FIRST, fresh)])).unwrap();
    drop(writing);
    assert_eq!(native.await.unwrap().unwrap()["secret"], fresh.access);
    assert_eq!(forwarded.await.unwrap().unwrap().expose(), fresh.access);
}
