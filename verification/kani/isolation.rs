#[path = "../../crates/jcode-serverless/src/isolation.rs"]
mod policy;

#[kani::proof]
#[kani::unwind(132)]
fn hosted_namespace_is_safe() {
    let bytes: [u8; 129] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= bytes.len());
    let id = &bytes[..len];
    if policy::valid_remote(id) {
        assert!(len > 0 && len <= 128 && id != b"local");
        let i: usize = kani::any();
        kani::assume(i < len);
        assert!(matches!(id[i], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'));
    }
}

#[kani::proof]
#[kani::unwind(132)]
fn hosted_session_component_is_safe() {
    let bytes: [u8; 129] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= bytes.len());
    if policy::valid_component(&bytes[..len]) {
        assert!(len > 0 && len <= 128);
        let i: usize = kani::any();
        kani::assume(i < len);
        assert!(matches!(bytes[i], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'));
    }
}

fn label() -> &'static str {
    match kani::any::<u8>() {
        0 => "a",
        1 => "aa",
        2 => "b",
        _ => "a-b",
    }
}

#[kani::proof]
#[kani::unwind(16)]
fn hosted_routes_do_not_alias() {
    let (a, b, x, y) = (label(), label(), label(), label());
    let same = a == b && x == y;
    assert_eq!(policy::owns_session(a, x, b, y), same);
    assert_eq!(
        policy::credential_key(a, x) == policy::credential_key(b, y),
        same
    );
    let (t, u) = (label(), label());
    assert_eq!(
        policy::turn_key(a, x, t) == policy::turn_key(b, y, u),
        same && t == u
    );
}

#[kani::proof]
#[kani::unwind(16)]
fn hosted_worker_keys_preserve_scope() {
    // Distinct backing allocations. Check both provenance and full slice
    // length across the entire supported range, not just equal contents.
    let a = "a".repeat(128);
    let b = "b".repeat(128);
    let m: usize = kani::any();
    let n: usize = kani::any();
    kani::assume((1..=128).contains(&m) && (1..=128).contains(&n));
    let tenant = &a[..m];
    let session = &b[..n];
    let [prefix, separator, suffix] = policy::session_parts(tenant, session);
    assert!(std::ptr::eq(prefix, tenant), "worker tenant prefix");
    assert!(separator == "::", "worker separator");
    assert!(std::ptr::eq(suffix, session), "worker session suffix");
}

#[kani::proof]
fn hosted_handoff_only_consumes_owned_state() {
    use policy::Handoff;
    let owner: bool = kani::any();
    let expired: bool = kani::any();
    let same_turn: bool = kani::any();
    let receipt: Option<bool> = kani::any();
    let request: bool = kani::any();
    let decision = policy::handoff(owner, expired, same_turn, receipt, request);
    assert_eq!(
        decision == Handoff::Resume,
        owner && !expired && same_turn && receipt == Some(true) && request
    );
    assert_eq!(
        decision == Handoff::DiscardExpired,
        owner && expired && !same_turn && receipt.is_none()
    );
    if !owner {
        assert_eq!(decision, Handoff::Reject);
    }
}

#[path = "../../crates/jcode-app-core/src/tool/remote_exec/policy.rs"]
mod worker;

#[kani::proof]
fn hosted_worker_routes_are_private() {
    use worker::Route;
    let scoped: bool = kani::any();
    let required: bool = kani::any();
    let mode: bool = kani::any();
    let command_empty: Option<bool> = kani::any();
    let route = worker::select(scoped, required, mode, command_empty);
    if scoped || required {
        assert_eq!(route == Route::Attached, command_empty == Some(true));
        assert_eq!(route == Route::Offline, command_empty != Some(true));
        assert!(!matches!(
            route,
            Route::Default | Route::Local | Route::DedicatedCommand
        ));
    } else if mode {
        assert_eq!(route, Route::Local);
    } else {
        assert_eq!(route == Route::Default, command_empty.is_none());
        assert_eq!(
            route == Route::DedicatedCommand,
            command_empty == Some(false)
        );
        assert_eq!(route == Route::Attached, command_empty == Some(true));
    }
}

#[kani::proof]
#[kani::unwind(16)]
fn hosted_worker_namespace_is_recognized() {
    let mut bytes: [u8; 8] = kani::any();
    kani::assume(bytes.iter().all(|&c| policy::valid_byte(c)));
    let offset: usize = kani::any();
    kani::assume(offset >= 1 && offset <= 5);
    assert!(!worker::scoped(std::str::from_utf8(&bytes).unwrap()));
    bytes[offset] = b':';
    bytes[offset + 1] = b':';
    assert!(worker::scoped(std::str::from_utf8(&bytes).unwrap()));
}

#[path = "../../crates/jcode-app-core/src/tool/inflight/key.rs"]
mod inflight;

#[kani::proof]
#[kani::unwind(16)]
fn hosted_inflight_calls_are_session_scoped() {
    let (a, b, x, y) = (label(), label(), label(), label());
    assert_eq!(inflight::key(a, x) == inflight::key(b, y), a == b && x == y);
}

#[path = "../../crates/jcode-base/src/background/ownership.rs"]
mod background;

#[kani::proof]
#[kani::unwind(16)]
fn hosted_background_ownership() {
    let (owner, requester, id, stored) = (label(), label(), label(), label());
    assert_eq!(
        background::matches(requester, id, owner, stored),
        owner == requester && id == stored
    );
    assert!(background::valid_id(id));
    let byte = kani::any::<u8>();
    if let Ok(candidate) = std::str::from_utf8(&[byte]) {
        assert_eq!(background::valid_id(candidate), policy::valid_byte(byte));
    }
    assert!(!background::valid_id(""));
    assert!(!background::valid_id("../other"));
}
