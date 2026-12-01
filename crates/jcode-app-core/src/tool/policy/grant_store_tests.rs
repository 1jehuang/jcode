//! Purpose: Prove one-use, expiry, revocation, attenuation, fail-closed corruption and concurrent single consumption of persisted grants.
//! Invariants: Tests write only under temporary directories.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/grant_store_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/session.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use serde_json::json;
use std::collections::HashSet;

fn store(dir: &tempfile::TempDir) -> GrantStore {
    GrantStore::open(dir.path().join("policy/grants.json"))
}

fn request<'a>(
    tool: &'a str,
    args: Option<&'a Value>,
    lifetime: GrantLifetime,
) -> GrantRequest<'a> {
    GrantRequest {
        session_id: Some("s1"),
        tool,
        arguments: args,
        lifetime,
        actor: "local-user",
        provenance: "test approval",
        ttl_secs: None,
    }
}

#[test]
fn one_use_grant_binds_final_arguments_and_is_consumed_once_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let args = json!({"command": "cargo test", "cwd": "/w"});
    store(&dir)
        .issue(
            request("bash", Some(&args), GrantLifetime::OneUse),
            None,
            100,
        )
        .unwrap();
    let reopened = store(&dir);
    let other = json!({"command": "rm -rf /w", "cwd": "/w"});
    assert!(
        reopened
            .consume("s1", "bash", &other, None, 101)
            .unwrap()
            .is_none()
    );
    assert!(
        reopened
            .consume("s2", "bash", &args, None, 101)
            .unwrap()
            .is_none()
    );
    let reordered = json!({"cwd": "/w", "command": "cargo test"});
    assert!(
        reopened
            .consume("s1", "bash", &reordered, None, 101)
            .unwrap()
            .is_some()
    );
    assert!(
        store(&dir)
            .consume("s1", "bash", &args, None, 102)
            .unwrap()
            .is_none()
    );
}

#[test]
fn expiry_and_revocation_end_grants_durably() {
    let dir = tempfile::tempdir().unwrap();
    let grants = store(&dir);
    let mut timed = request("write", None, GrantLifetime::Session);
    timed.ttl_secs = Some(10);
    grants.issue(timed, None, 100).unwrap();
    let any = json!({});
    assert!(
        grants
            .consume("s1", "write", &any, None, 109)
            .unwrap()
            .is_some()
    );
    assert!(
        grants
            .consume("s1", "write", &any, None, 110)
            .unwrap()
            .is_none()
    );
    assert!(grants.active(110).unwrap().is_empty());

    let mut persistent = request("read", None, GrantLifetime::Persistent);
    persistent.session_id = None;
    let kept = grants.issue(persistent, None, 100).unwrap();
    let session = grants.issue(request("edit", None, GrantLifetime::Session), None, 100);
    let session = session.unwrap();
    assert!(
        grants
            .consume("s9", "read", &any, None, 100)
            .unwrap()
            .is_some()
    );
    assert_eq!(grants.revoke_session("s1", 100).unwrap(), 1);
    assert!(
        grants
            .consume("s1", "edit", &any, None, 100)
            .unwrap()
            .is_none()
    );
    assert!(!grants.revoke(&session.id, 100).unwrap());
    assert!(store(&dir).revoke(&kept.id, 100).unwrap());
    assert!(grants.active(100).unwrap().is_empty());
}

#[test]
fn grants_only_attenuate_the_session_ceiling_and_require_human_actor() {
    let dir = tempfile::tempdir().unwrap();
    let grants = store(&dir);
    let ceiling = PolicyGrant::new(None, HashSet::from(["bash".into()]));
    assert!(
        grants
            .issue(
                request("bash", None, GrantLifetime::Session),
                Some(&ceiling),
                1
            )
            .is_err()
    );
    grants
        .issue(request("write", None, GrantLifetime::Session), None, 1)
        .unwrap();
    let narrowed = PolicyGrant::new(Some(HashSet::from(["read".into()])), HashSet::new());
    assert!(
        grants
            .consume("s1", "write", &json!({}), Some(&narrowed), 1)
            .unwrap()
            .is_none()
    );
    let mut anonymous = request("read", None, GrantLifetime::Session);
    anonymous.actor = " ";
    assert!(grants.issue(anonymous, None, 1).is_err());
    let mut sessionless = request("read", None, GrantLifetime::OneUse);
    sessionless.session_id = None;
    assert!(grants.issue(sessionless, None, 1).is_err());
}

#[test]
fn corrupt_store_fails_closed_without_resurrecting_consumed_backup() {
    let dir = tempfile::tempdir().unwrap();
    let grants = store(&dir);
    let args = json!({"x": 1});
    grants
        .issue(request("bash", Some(&args), GrantLifetime::OneUse), None, 1)
        .unwrap();
    assert!(
        grants
            .consume("s1", "bash", &args, None, 1)
            .unwrap()
            .is_some()
    );
    let path = dir.path().join("policy/grants.json");
    std::fs::write(&path, b"{\"version\":1,\"grants\":[").unwrap();
    assert!(grants.consume("s1", "bash", &args, None, 1).is_err());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{\"version\":1,\"grants\":["
    );
    std::fs::write(&path, b"{\"version\":99,\"grants\":[]}").unwrap();
    assert!(grants.active(1).is_err());
}

#[test]
fn concurrent_consumers_admit_a_one_use_grant_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let args = json!({"command": "deploy"});
    store(&dir)
        .issue(request("bash", Some(&args), GrantLifetime::OneUse), None, 1)
        .unwrap();
    let path = dir.path().join("policy/grants.json");
    let admitted: usize = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let (path, args) = (path.clone(), args.clone());
                scope.spawn(move || {
                    GrantStore::open(path)
                        .consume("s1", "bash", &args, None, 1)
                        .unwrap()
                        .is_some() as usize
                })
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).sum()
    });
    assert_eq!(admitted, 1);
}
