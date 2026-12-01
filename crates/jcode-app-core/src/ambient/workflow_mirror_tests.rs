//! Purpose: Exercise the ambient workflow adapter on real temp databases: restart recovery, stale-fence rejection, single dispatch, cancellation and symlinked directories.
//! Invariants: Tests own disposable directories and perform no real delivery, network effects or user-history writes.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/workflow_mirror_tests.rs
//! ├── crates/jcode-app-core/src/ambient/workflow_mirror.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: chrono [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use jcode_workflow_store::EffectStatus;

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap()
}

fn state(mirror: &WorkflowMirror, item: &str) -> WorkflowState {
    let (store, scope) = mirror.store();
    store.get(scope, &workflow_id(item)).unwrap().record.state
}

#[test]
fn delivered_item_records_outbox_and_dispatches_once_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    let mut held = mirror.begin("job-1", at(0)).unwrap();
    assert!(mirror.heartbeat(&mut held, at(5)).unwrap());
    mirror.finish(held, "job-1", true, at(6)).unwrap();
    assert_eq!(state(&mirror, "job-1"), WorkflowState::Completed);

    let mut sent = Vec::new();
    let count = mirror
        .dispatch_outbox(|i| {
            sent.push(i.idempotency_key.clone());
            Ok("ok".into())
        })
        .unwrap();
    assert_eq!((count, sent), (1, vec!["job-1".to_string()]));
    assert_eq!(mirror.dispatch_outbox(|_| panic!("resent")).unwrap(), 0);
    drop(mirror);
    let mut reopened = WorkflowMirror::open_in(dir.path()).unwrap();
    assert_eq!(reopened.dispatch_outbox(|_| panic!("resent")).unwrap(), 0);
    let (store, scope) = reopened.store();
    assert_eq!(
        store.effect(scope, "notify:job-1").unwrap().status,
        EffectStatus::Resolved
    );
}

#[test]
fn failed_send_needs_reconciliation_and_is_not_resent() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    let held = mirror.begin("job-1", at(0)).unwrap();
    mirror.finish(held, "job-1", true, at(1)).unwrap();
    assert_eq!(
        mirror.dispatch_outbox(|_| anyhow::bail!("lost")).unwrap(),
        1
    );
    assert_eq!(mirror.dispatch_outbox(|_| panic!("resent")).unwrap(), 0);
    let (store, scope) = mirror.store();
    let entry = store.effect(scope, "notify:job-1").unwrap();
    assert_eq!(entry.status, EffectStatus::NeedsReconciliation);
}

#[test]
fn failed_delivery_records_no_outbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    let held = mirror.begin("job-1", at(0)).unwrap();
    mirror.finish(held, "job-1", false, at(1)).unwrap();
    assert_eq!(state(&mirror, "job-1"), WorkflowState::Failed);
    assert_eq!(mirror.dispatch_outbox(|_| panic!("no intent")).unwrap(), 0);
}

#[test]
fn crash_recovery_fails_abandoned_attempt_and_fences_stale_claim() {
    let dir = tempfile::tempdir().unwrap();
    let mut crashed = WorkflowMirror::open_in(dir.path()).unwrap();
    let stale = crashed.begin("job-1", at(0)).unwrap();
    drop(crashed);

    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    // Before lease expiry the abandoned attempt is not taken over.
    let early = mirror.begin("job-2", at(10)).unwrap();
    assert_eq!(state(&mirror, "job-1"), WorkflowState::Running);
    mirror.finish(early, "job-2", true, at(11)).unwrap();

    let held = mirror.begin("job-3", at(LEASE_SECONDS + 1)).unwrap();
    assert_eq!(state(&mirror, "job-1"), WorkflowState::Failed);
    assert!(
        mirror
            .finish(stale, "job-1", true, at(LEASE_SECONDS + 2))
            .is_err()
    );
    mirror
        .finish(held, "job-3", true, at(LEASE_SECONDS + 2))
        .unwrap();
    let mut keys = Vec::new();
    mirror
        .dispatch_outbox(|i| {
            keys.push(i.idempotency_key.clone());
            Ok("ok".into())
        })
        .unwrap();
    assert_eq!(keys, vec!["job-2".to_string(), "job-3".to_string()]);
}

#[test]
fn same_item_cannot_begin_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    let held = mirror.begin("job-1", at(0)).unwrap();
    assert!(mirror.begin("job-1", at(1)).is_err());
    mirror.finish(held, "job-1", true, at(2)).unwrap();
    assert!(mirror.begin("job-1", at(3)).is_err());
    assert_eq!(mirror.dispatch_outbox(|_| Ok("ok".into())).unwrap(), 1);
}

#[test]
fn cancel_stops_the_attempt_and_blocks_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    let mut held = mirror.begin("job-1", at(0)).unwrap();
    mirror.cancel("job-1", at(1)).unwrap();
    assert_eq!(state(&mirror, "job-1"), WorkflowState::Cancelled);
    assert!(mirror.heartbeat(&mut held, at(5)).is_err());
    assert!(mirror.finish(held, "job-1", true, at(6)).is_err());
    assert_eq!(mirror.dispatch_outbox(|_| panic!("cancelled")).unwrap(), 0);
    mirror.cancel("job-1", at(7)).unwrap();
}

#[test]
fn heartbeat_observes_external_cancel_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = WorkflowMirror::open_in(dir.path()).unwrap();
    let mut held = mirror.begin("job-1", at(0)).unwrap();
    let (store, scope) = (&mut mirror.store, &mirror.scope);
    let revision = store.get(scope, &workflow_id("job-1")).unwrap().revision;
    let request = Cancellation {
        epoch: 1,
        reason: CancellationReason::UserRequested,
        requested_at: at(1),
    };
    store
        .cancel(scope, &workflow_id("job-1"), revision, request, at(1))
        .unwrap();
    assert!(!mirror.heartbeat(&mut held, at(2)).unwrap());
    assert_eq!(state(&mirror, "job-1"), WorkflowState::Cancelled);
}

#[cfg(unix)]
#[test]
fn opens_through_a_symlinked_directory() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    WorkflowMirror::open_in(&link).unwrap();
    assert!(real.join("workflows.sqlite").is_file());
}
