//! Purpose: Exercise durable reopen, stale writers, cancellation races, effect reconciliation, schema rejection and transaction rollback.
//! Invariants: Tests own disposable database paths and perform no real external effects or user-history writes.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/tests.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: chrono [test]
//! ├── external: rusqlite [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use chrono::Duration;
use types::*;

fn scope() -> Scope {
    Scope::new("tenant", "owner").unwrap()
}
fn record(id: &str) -> WorkflowRecord {
    WorkflowRecord::new(
        WorkflowId(id.into()),
        AttemptId("initial".into()),
        "digest".into(),
    )
}
fn running(
    store: &mut WorkflowStore,
    scope: &Scope,
    id: &str,
    now: DateTime<Utc>,
) -> (Snapshot, Claim) {
    store.create(scope, record(id), now).unwrap();
    store.ready(scope, id, 0, now).unwrap();
    let (_, claim) = store.claim(scope, id, 1, now, 10).unwrap();
    let snapshot = store.start(scope, &claim, 2, now).unwrap();
    (snapshot, claim)
}
fn cancellation(now: DateTime<Utc>) -> Cancellation {
    Cancellation {
        epoch: 1,
        reason: CancellationReason::UserRequested,
        requested_at: now,
    }
}
fn intent() -> EffectIntent {
    EffectIntent {
        effect_id: "effect".into(),
        idempotency_key: "external-key".into(),
        operation: "publish".into(),
        input_digest: "digest".into(),
    }
}
#[test]
fn reopen_outbox_and_idempotent_ack_are_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workflows.sqlite");
    let owner = scope();
    let other = Scope::new("tenant", "other").unwrap();
    let mut store = WorkflowStore::open(&path).unwrap();
    let now = Utc::now();
    let (snapshot, claim) = running(&mut store, &owner, "w", now);
    store
        .complete(
            &owner,
            &claim,
            snapshot.revision,
            Completion::Completed,
            now,
        )
        .unwrap();
    let events = store.pending_events(&owner, MAX_PAGE).unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(events.last().unwrap().state, WorkflowState::Completed);
    assert!(store.acknowledge(&other, &events[0].event_id).is_err());
    store.acknowledge(&owner, &events[0].event_id).unwrap();
    store.acknowledge(&owner, &events[0].event_id).unwrap();
    drop(store);
    let store = WorkflowStore::open(&path).unwrap();
    assert_eq!(
        store.get(&owner, "w").unwrap().record.state,
        WorkflowState::Completed
    );
    assert_eq!(store.pending_events(&owner, MAX_PAGE).unwrap().len(), 4);
    assert!(store.get(&other, "w").is_err());
    assert!(store.pending_events(&other, MAX_PAGE).unwrap().is_empty());
    assert!(store.pending_events(&owner, MAX_PAGE + 1).is_err());
}
#[test]
fn two_handles_conflict_and_fence_expired_and_old_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut first = WorkflowStore::open(&path).unwrap();
    let mut second = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    first.create(&scope, record("w"), now).unwrap();
    first.ready(&scope, "w", 0, now).unwrap();
    assert!(second.ready(&scope, "w", 0, now).is_err());
    assert_eq!(second.pending_events(&scope, MAX_PAGE).unwrap().len(), 2);
    let (_, old) = first.claim(&scope, "w", 1, now, 10).unwrap();
    assert!(second.claim(&scope, "w", 1, now, 10).is_err());
    let s = first.start(&scope, &old, 2, now).unwrap();
    assert_eq!(s.record.generation, 1);
    assert_eq!(s.revision, 3);
    let expired = now + Duration::seconds(10);
    assert!(first.renew(&scope, &old, 3, expired, 10).is_err());
    assert!(
        first
            .complete(&scope, &old, 3, Completion::Completed, expired)
            .is_err()
    );
    let (new_snapshot, new) = second.claim(&scope, "w", 3, expired, 10).unwrap();
    assert_eq!(new_snapshot.record.generation, 2);
    assert_ne!(new_snapshot.record.attempt_id, s.record.attempt_id);
    assert!(
        first
            .complete(&scope, &old, 4, Completion::Completed, expired)
            .is_err()
    );
    let s = second.start(&scope, &new, 4, expired).unwrap();
    let renewed = second
        .renew(&scope, &new, s.revision, expired + Duration::seconds(1), 20)
        .unwrap();
    assert_eq!(renewed.record.generation, 2);
    assert!(
        first
            .complete(&scope, &new, s.revision, Completion::Completed, expired)
            .is_err()
    );
    first
        .complete(
            &scope,
            &new,
            renewed.revision,
            Completion::Completed,
            expired + Duration::seconds(11),
        )
        .unwrap();
}
#[test]
fn cancellation_and_completion_preserve_first_terminal_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut first = WorkflowStore::open(&path).unwrap();
    let mut second = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    let (s, claim) = running(&mut first, &scope, "cancel", now);
    second
        .cancel(&scope, "cancel", s.revision, cancellation(now), now)
        .unwrap();
    assert!(
        first
            .complete(&scope, &claim, s.revision, Completion::Completed, now)
            .is_err()
    );
    assert!(
        first
            .complete(&scope, &claim, s.revision + 1, Completion::Completed, now)
            .is_err()
    );
    assert_eq!(
        first.get(&scope, "cancel").unwrap().record.state,
        WorkflowState::CancelRequested
    );
    assert!(
        first
            .acknowledge_cancel(&scope, "cancel", s.revision + 1, 2, now)
            .is_err()
    );
    first
        .acknowledge_cancel(&scope, "cancel", s.revision + 1, 1, now)
        .unwrap();
    let (s, claim) = running(&mut first, &scope, "complete", now);
    first
        .complete(&scope, &claim, s.revision, Completion::Completed, now)
        .unwrap();
    assert!(
        second
            .cancel(&scope, "complete", s.revision + 1, cancellation(now), now)
            .is_err()
    );
    assert_eq!(
        first.get(&scope, "cancel").unwrap().record.state,
        WorkflowState::Cancelled
    );
    assert_eq!(
        first.get(&scope, "complete").unwrap().record.state,
        WorkflowState::Completed
    );
}
#[test]
fn effect_exposure_survives_restart_without_blind_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut store = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    let (s, claim) = running(&mut store, &scope, "w", now);
    let entry = store
        .prepare_effect(&scope, &claim, s.revision, intent(), now)
        .unwrap();
    assert_eq!(entry.status, EffectStatus::Prepared);
    assert_eq!(
        store
            .prepare_effect(&scope, &claim, s.revision, intent(), now)
            .unwrap(),
        entry
    );
    let mut conflict = intent();
    conflict.input_digest = "changed".into();
    assert!(
        store
            .prepare_effect(&scope, &claim, s.revision, conflict, now)
            .is_err()
    );
    let mut collision = intent();
    collision.effect_id = "different".into();
    assert!(
        store
            .prepare_effect(&scope, &claim, s.revision, collision, now)
            .is_err()
    );
    assert_eq!(
        store
            .expose_effect(&scope, &claim, s.revision, "effect", now)
            .unwrap(),
        intent()
    );
    drop(store);
    let mut store = WorkflowStore::open(&path).unwrap();
    assert_eq!(
        store.effect(&scope, "effect").unwrap().status,
        EffectStatus::NeedsReconciliation
    );
    assert!(
        store
            .expose_effect(&scope, &claim, s.revision, "effect", now)
            .is_err()
    );
    let outcome = EffectOutcome::Applied {
        receipt_digest: "receipt".into(),
    };
    assert!(
        store
            .settle_effect(
                &scope,
                &claim,
                s.revision,
                "effect",
                outcome.clone(),
                now + Duration::seconds(10)
            )
            .is_err()
    );
    let other = Scope::new("other", "owner").unwrap();
    assert!(store.effect(&other, "effect").is_err());
    assert!(
        store
            .reconcile_effect(&other, "effect", outcome.clone())
            .is_err()
    );
    let resolved = store
        .reconcile_effect(&scope, "effect", outcome.clone())
        .unwrap();
    assert_eq!(resolved.status, EffectStatus::Resolved);
    assert_eq!(
        store.reconcile_effect(&scope, "effect", outcome).unwrap(),
        resolved
    );
    assert!(
        store
            .reconcile_effect(
                &scope,
                "effect",
                EffectOutcome::Rejected {
                    reason: "conflict".into()
                }
            )
            .is_err()
    );
    assert!(
        store
            .expose_effect(&scope, &claim, s.revision, "effect", now)
            .is_err()
    );
}
#[test]
fn effects_cannot_cross_workflows_or_survive_cancellation_as_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = WorkflowStore::open(&dir.path().join("w.sqlite")).unwrap();
    let scope = scope();
    let now = Utc::now();
    let (s, claim) = running(&mut store, &scope, "w", now);
    store
        .prepare_effect(&scope, &claim, s.revision, intent(), now)
        .unwrap();
    let (other, other_claim) = running(&mut store, &scope, "other", now);
    assert!(
        store
            .expose_effect(&scope, &other_claim, other.revision, "effect", now)
            .is_err()
    );
    assert!(
        store
            .prepare_effect(&scope, &other_claim, other.revision, intent(), now)
            .is_err()
    );
    store
        .cancel(&scope, "w", s.revision, cancellation(now), now)
        .unwrap();
    assert!(
        store
            .expose_effect(&scope, &claim, s.revision + 1, "effect", now)
            .is_err()
    );
    assert!(
        store
            .reconcile_effect(&scope, "effect", EffectOutcome::NeedsReconciliation)
            .is_err()
    );
}
#[test]
fn unrelated_future_corrupt_and_incomplete_databases_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let store = WorkflowStore::open(&path).unwrap();
    store.conn.execute_batch("PRAGMA user_version=99").unwrap();
    drop(store);
    assert!(WorkflowStore::open(&path).is_err());
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA user_version=1; DROP TABLE effects")
        .unwrap();
    drop(conn);
    assert!(WorkflowStore::open(&path).is_err());
    let unrelated = dir.path().join("unrelated.sqlite");
    // Establish private permissions before intentionally replacing the schema.
    let store = WorkflowStore::open(&unrelated).unwrap();
    store
        .conn
        .execute_batch("PRAGMA application_id=0; PRAGMA user_version=0")
        .unwrap();
    drop(store);
    assert!(WorkflowStore::open(&unrelated).is_err());
    let corrupt = dir.path().join("corrupt.sqlite");
    let store = WorkflowStore::open(&corrupt).unwrap();
    drop(store);
    std::fs::write(&corrupt, b"not a sqlite database").unwrap();
    assert!(WorkflowStore::open(&corrupt).is_err());
}
#[test]
fn corrupt_record_and_failed_journal_roll_back_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = WorkflowStore::open(&dir.path().join("w.sqlite")).unwrap();
    let scope = scope();
    let now = Utc::now();
    store.create(&scope, record("w"), now).unwrap();
    store.conn.execute_batch("CREATE TRIGGER reject_event BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'injected journal failure'); END;").unwrap();
    assert!(store.ready(&scope, "w", 0, now).is_err());
    assert_eq!(store.get(&scope, "w").unwrap().revision, 0);
    assert_eq!(
        store.get(&scope, "w").unwrap().record.state,
        WorkflowState::Proposed
    );
    store
        .conn
        .execute("UPDATE workflows SET record='{}'", [])
        .unwrap();
    assert!(store.get(&scope, "w").is_err());
    assert!(store.ready(&scope, "w", 0, now).is_err());
}
#[test]
fn limits_and_sqlite_durability_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = WorkflowStore::open(&dir.path().join("w.sqlite")).unwrap();
    let mode: String = store
        .conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    let sync: i64 = store
        .conn
        .query_row("PRAGMA synchronous", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(sync, 2);
    assert!(Scope::new("", "owner").is_err());
    assert!(WorkflowStore::open(std::path::Path::new(":memory:")).is_err());
    let now = Utc::now();
    let scope = scope();
    store.create(&scope, record("w"), now).unwrap();
    store.ready(&scope, "w", 0, now).unwrap();
    assert!(store.claim(&scope, "w", 1, now, 0).is_err());
    assert!(
        store
            .claim(&scope, "w", 1, now, MAX_LEASE_SECONDS + 1)
            .is_err()
    );
}

#[test]
fn replacement_attempt_must_reconcile_old_effects() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = WorkflowStore::open(&dir.path().join("w.sqlite")).unwrap();
    let scope = scope();
    let now = Utc::now();
    let (s, old) = running(&mut store, &scope, "w", now);
    store
        .prepare_effect(&scope, &old, s.revision, intent(), now)
        .unwrap();
    store
        .expose_effect(&scope, &old, s.revision, "effect", now)
        .unwrap();
    let later = now + Duration::seconds(10);
    let (s, new) = store.claim(&scope, "w", s.revision, later, 10).unwrap();
    let s = store.start(&scope, &new, s.revision, later).unwrap();
    let outcome = EffectOutcome::Applied {
        receipt_digest: "receipt".into(),
    };
    assert!(
        store
            .settle_effect(&scope, &new, s.revision, "effect", outcome.clone(), later)
            .is_err()
    );
    assert!(
        store
            .expose_effect(&scope, &new, s.revision, "effect", later)
            .is_err()
    );
    store.reconcile_effect(&scope, "effect", outcome).unwrap();
}

#[cfg(unix)]
#[test]
fn refuses_final_symlink_and_public_database_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let store = WorkflowStore::open(&path).unwrap();
    drop(store);
    let link = dir.path().join("link.sqlite");
    symlink(&path, &link).unwrap();
    assert!(WorkflowStore::open(&link).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(WorkflowStore::open(&path).is_err());
}
