use super::*;

fn ex(expires_in: u64) -> GrantExchange {
    GrantExchange {
        tenant_id: "t".into(),
        provider: "anthropic".into(),
        grant: "g".into(),
        expires_in,
        imported_providers: 0,
        stored_providers: vec![],
    }
}

#[test]
fn fresh_matching_grant_is_reused() {
    let c = CachedGrant {
        fingerprint: "f".into(),
        expires_at: 1000 + 3600,
        exchange: ex(3600),
    };
    assert!(cached_grant_if_fresh(c, "f", 1000).is_some());
}

#[test]
fn nearly_expired_or_mismatched_grant_is_refetched() {
    let near = CachedGrant {
        fingerprint: "f".into(),
        expires_at: 1000 + 60,
        exchange: ex(3600),
    };
    assert!(cached_grant_if_fresh(near, "f", 1000).is_none());
    let other = CachedGrant {
        fingerprint: "f".into(),
        expires_at: 1000 + 3600,
        exchange: ex(3600),
    };
    assert!(cached_grant_if_fresh(other, "g", 1000).is_none());
}

#[test]
fn fingerprint_changes_when_a_credential_rotates() {
    let mut creds = HashMap::new();
    creds.insert("anthropic".to_string(), "a".to_string());
    let before = grant_cache_fingerprint("https://x", "tok", "anthropic", &creds);
    creds.insert("anthropic".to_string(), "b".to_string());
    assert_ne!(
        before,
        grant_cache_fingerprint("https://x", "tok", "anthropic", &creds)
    );
    assert_eq!(
        grant_cache_fingerprint("https://x/", "tok", "anthropic", &creds),
        grant_cache_fingerprint("https://x", "tok", "anthropic", &creds)
    );
}
