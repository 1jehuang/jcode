#[path = "../../crates/jcode-serverless/src/isolation.rs"]
mod policy;
use policy as isolation; // The production device module uses crate::isolation.

#[path = "../../crates/jcode-serverless/src/gateway/mobile_device/scope.rs"]
mod scope;

#[path = "../../crates/jcode-serverless/src/gateway/workspace_access.rs"]
mod access;

// Checked-in oracle from the certified Form truth table. Only the harness
// imports it. No production function is replaced by the reference model.
mod form_gates;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[kani::proof]
#[kani::unwind(24)]
fn hosted_account_matches_verified_remote() {
    let (a, b) = (kani::any(), kani::any());
    let (owner, verified) = (device_account(&a), device_account(&b));
    let present: bool = kani::any();
    let admitted = access::authenticated(owner, present.then_some(verified));
    assert!(
        admitted == form_gates::account(present, owner != "local", owner == verified),
        "both account checks require the authenticated remote tenant"
    );
}

fn turn() -> access::Turn<'static> {
    access::Turn {
        tenant: if kani::any() { "local" } else { label() },
        session: label(),
        live: kani::any(),
        expires: kani::any(),
    }
}

#[kani::proof]
#[kani::unwind(24)]
fn hosted_device_requires_current_selection() {
    let selected = turn();
    let current = turn();
    let (env, request, connected, now) = (kani::any(), kani::any(), kani::any(), kani::any());
    let same = selected.same(&current, request);
    let exact = form_gates::turn(
        request,
        selected.tenant == current.tenant,
        selected.session == current.session,
    );
    assert!(
        same == exact,
        "turn identity includes request, tenant and session"
    );
    let live = form_gates::active(
        selected.live,
        selected.tenant != "local",
        selected.expires > now,
    );
    let permit = selected.permits_selection(env, same, now);
    assert!(
        permit == form_gates::selection(live, env, exact),
        "selection requires the current live env permit"
    );
    // Unrestricted scope outcome. The scope and frame harnesses verify the
    // implementation that produces it, including legacy grants.
    let scope = kani::any();
    let allowed = selected.permits_device(scope, connected, now);
    assert!(
        allowed == form_gates::device(live, scope, connected),
        "dispatch requires both leases and scope"
    );
}

#[kani::proof]
#[kani::unwind(24)]
fn hosted_device_renewal_requires_live_owner() {
    let origin = turn();
    let now: u64 = kani::any();
    let verified = kani::any::<bool>().then(label);
    let remote = origin.tenant != "local";
    let (next, overflow) = now.overflowing_add(3600);
    let authorized = form_gates::renew(
        form_gates::active(origin.live, remote, now < origin.expires),
        form_gates::account(verified.is_some(), remote, verified == Some(origin.tenant)),
        !overflow && next > origin.expires,
    );
    assert!(
        origin.renewed_device_expiry(verified, now) == authorized.then_some(next),
        "only a freshly verified live owner gains one bounded device lease"
    );
}

fn ipv4() -> Ipv4Addr {
    Ipv4Addr::from(kani::any::<[u8; 4]>())
}

#[kani::proof]
#[kani::unwind(24)]
fn hosted_git_source_is_independent() {
    let forwarded = kani::any::<bool>().then(ipv4);
    let (peer, proxy) = if kani::any() {
        let addr = ipv4();
        (IpAddr::V4(addr), addr.octets() == [127, 0, 0, 1])
    } else {
        let addr = Ipv6Addr::from(kani::any::<[u8; 16]>());
        (IpAddr::V6(addr), addr.to_bits() == 1)
    };
    let result = access::guest_source(peer, forwarded);
    assert!(
        result
            == if form_gates::source(proxy, forwarded.is_some()) {
                forwarded
            } else {
                None
            },
        "only the local ingress can attest a source"
    );
}

#[kani::proof]
#[kani::unwind(24)]
fn hosted_git_needs_own_live_guest() {
    let origin = turn();
    let (tenant, session, address) = (label(), label(), ipv4());
    let (now, same_command) = (kani::any(), kani::any());
    let observed = kani::any::<bool>().then(ipv4);
    let guest = access::Guest {
        tenant,
        session,
        address,
    };
    let live = form_gates::active(origin.live, origin.tenant != "local", now < origin.expires);
    let eligible = form_gates::guest(live, origin.tenant == tenant, origin.session == session);
    assert!(
        origin.permits_guest(tenant, session, now) == eligible,
        "Git issuance requires a live matching tenant and session"
    );
    let allowed = origin.permits_git(guest, observed, same_command, now);
    assert!(
        allowed == form_gates::git(eligible, same_command, observed == Some(address)),
        "Git release requires the original command and independent guest address"
    );
}

fn device_account(bytes: &[u8; 4]) -> &str {
    if kani::any() {
        return "local";
    }
    kani::assume(bytes.iter().all(|&b| policy::valid_byte(b)));
    let n: usize = kani::any();
    kani::assume((1..=bytes.len()).contains(&n));
    &std::str::from_utf8(bytes).unwrap()[..n]
}

// Parsed grant, owner-wide, permits a second direct chat.
fn device_scope() -> (scope::DeviceScope, bool, bool) {
    use scope::DeviceScope;
    match kani::any::<u8>() {
        0 => (DeviceScope::parse("session_exec-a").unwrap(), false, false),
        1 => (DeviceScope::parse("*").unwrap(), false, true),
        _ => (DeviceScope::parse("@owner-v1").unwrap(), true, true),
    }
}

#[kani::proof]
#[kani::unwind(24)]
fn hosted_device_turns_are_scoped() {
    let (a, b) = (kani::any(), kani::any());
    let (owner, tenant) = (device_account(&a), device_account(&b));
    let (scope, wide, other) = device_scope();
    let direct = kani::any();
    let (id, expected) = match kani::any::<u8>() {
        0 => ("session_exec-a", direct || wide),
        1 => ("session_exec-aa", if direct { other } else { wide }),
        2 => ("native", !direct && wide),
        3 => ("session_exec-", !direct && wide),
        4 => ("session_exec-a::b", false),
        _ => ("", false),
    };
    let accepted = scope.permits_turn(owner, tenant, id, direct);
    if owner != tenant || owner == "local" {
        assert!(!accepted, "device turn requires same remote owner");
    } else {
        assert!(
            accepted == expected,
            "device turn respects provenance and scope"
        );
    }
}

#[kani::proof]
#[kani::unwind(24)]
fn hosted_device_frames_are_scoped() {
    let bytes = kani::any();
    let owner = device_account(&bytes);
    let (scope, wide, other) = device_scope();
    let (frame, tenant, expected) = match kani::any::<u8>() {
        0 => ("a::mobile::session_exec-a", "a", !wide),
        1 => ("a::mobile::session_exec-aa", "a", !wide && other),
        2 => ("a::owner::native", "a", wide),
        3 => ("a::owner::mobile::native", "a", wide),
        4 => ("a::owner::mobile::session_exec-a", "a", wide),
        5 => ("aa::owner::native", "aa", wide),
        6 => ("aa::mobile::session_exec-a", "aa", !wide),
        7 => ("local::owner::native", "local", false),
        8 => ("a::native", "a", false),
        9 => ("a::mobile::native", "a", false),
        10 => ("a::owner::mobile::a::b", "a", false),
        _ => ("a::owner::", "a", false),
    };
    let accepted = scope.permits_frame(owner, frame);
    if owner != tenant || owner == "local" {
        assert!(!accepted, "device frame requires same remote owner");
    } else {
        assert!(
            accepted == expected,
            "device frame requires exact scope namespace"
        );
    }
}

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
