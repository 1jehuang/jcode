//! Purpose: Exercise simulated crashes and reopen recovery: expired lease reclaim, immutable results, undispatched outbox survival, no effect replay and version 1 migration.
//! Invariants: Tests own disposable database paths and perform no real external effects or user-history writes.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/recovery_tests.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/runtime_tests.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: chrono [test]
//! ├── external: rusqlite [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::runtime_tests::{effect, ready, run, scope};
use super::*;
use chrono::Duration;
use types::*;

#[test]
fn crash_mid_run_then_reopen_reclaims_without_loss_or_duplication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let scope = scope();
    let now = Utc::now();
    let mut store = WorkflowStore::open(&path).unwrap();
    let worker = store.register_worker(&scope, "a", now).unwrap();
    ready(&mut store, &scope, "done", now);
    ready(&mut store, &scope, "busy", now);
    let (_, claim) = run(&mut store, &scope, &worker, now);
    store
        .finish(&scope, &claim, Completion::Completed, &[effect("out")], now)
        .unwrap();
    let (s, stale) = run(&mut store, &scope, &worker, now);
    store
        .prepare_effect(&scope, &stale, s.revision, effect("inflight"), now)
        .unwrap();
    store
        .expose_effect(&scope, &stale, s.revision, "inflight", now)
        .unwrap();
    let events = store.pending_events(&scope, MAX_PAGE).unwrap();
    // Simulated crash: no destructor, no checkpoint, WAL left behind.
    std::mem::forget(store);

    let mut store = WorkflowStore::open(&path).unwrap();
    assert_eq!(store.pending_events(&scope, MAX_PAGE).unwrap(), events);
    let worker = store.register_worker(&scope, "a", now).unwrap();
    assert!(
        store
            .claim_next(&scope, &worker, now, 10)
            .unwrap()
            .is_none()
    );
    let expired = now + Duration::seconds(10);
    let (s, claim) = run(&mut store, &scope, &worker, expired);
    assert_eq!(
        (s.record.workflow_id.0.as_str(), s.record.generation),
        ("busy", 2)
    );
    assert!(store.heartbeat(&scope, &stale, expired, 10).is_err());
    assert_eq!(
        store.effect(&scope, "inflight").unwrap().status,
        EffectStatus::NeedsReconciliation
    );
    assert!(
        store
            .dispatch_outbox_effect(&scope, "inflight")
            .unwrap()
            .is_none()
    );
    store
        .finish(&scope, &claim, Completion::Completed, &[], expired)
        .unwrap();
    assert_eq!(
        store.pending_outbox_effects(&scope, MAX_PAGE).unwrap(),
        vec![effect("out")]
    );
    assert_eq!(
        store.dispatch_outbox_effect(&scope, "out").unwrap(),
        Some(effect("out"))
    );
    std::mem::forget(store);

    let mut store = WorkflowStore::open(&path).unwrap();
    assert!(
        store
            .dispatch_outbox_effect(&scope, "out")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.effect(&scope, "out").unwrap().status,
        EffectStatus::NeedsReconciliation
    );
    let done = store.get(&scope, "done").unwrap();
    assert_eq!(done.record.state, WorkflowState::Completed);
    assert!(
        store
            .finish(&scope, &claim, Completion::Failed, &[], expired)
            .is_err()
    );
    let request = Cancellation {
        epoch: 1,
        reason: CancellationReason::UserRequested,
        requested_at: expired,
    };
    assert!(
        store
            .cancel(&scope, "done", done.revision, request, expired)
            .is_err()
    );
    assert_eq!(store.get(&scope, "done").unwrap(), done);
    assert!(
        store
            .claim_next(&scope, &worker, expired + Duration::hours(2), 10)
            .unwrap()
            .is_none()
    );
}

#[test]
fn version_one_database_migrates_on_reopen_and_keeps_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let scope = scope();
    let now = Utc::now();
    let mut store = WorkflowStore::open(&path).unwrap();
    ready(&mut store, &scope, "w", now);
    store
        .conn
        .execute_batch(
            "DROP TABLE workers; ALTER TABLE workflows DROP COLUMN worker;
             ALTER TABLE effects DROP COLUMN outbox; PRAGMA user_version=1;",
        )
        .unwrap();
    drop(store);
    let mut store = WorkflowStore::open(&path).unwrap();
    let version: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let worker = store.register_worker(&scope, "a", now).unwrap();
    let (s, _) = run(&mut store, &scope, &worker, now);
    assert_eq!(s.record.workflow_id.0, "w");
}
