//! Purpose: Exercise worker claims, stale-fence rejection after takeover, concurrent claimers, cancel races and atomic result-with-effect commits.
//! Invariants: Tests own disposable database paths and perform no real external effects or user-history writes.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/runtime_tests.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: chrono [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use chrono::Duration;
use std::{collections::HashSet, sync::Barrier, thread};
use types::*;

pub(super) fn scope() -> Scope {
    Scope::new("tenant", "owner").unwrap()
}
pub(super) fn ready(store: &mut WorkflowStore, scope: &Scope, id: &str, now: DateTime<Utc>) {
    let record = WorkflowRecord::new(WorkflowId(id.into()), AttemptId("a".into()), "d".into());
    store.create(scope, record, now).unwrap();
    store.ready(scope, id, 0, now).unwrap();
}
pub(super) fn effect(id: &str) -> EffectIntent {
    EffectIntent {
        effect_id: id.into(),
        idempotency_key: format!("key-{id}"),
        operation: "publish".into(),
        input_digest: "digest".into(),
    }
}
/// Claims the next runnable workflow and moves it to Running.
pub(super) fn run(
    store: &mut WorkflowStore,
    scope: &Scope,
    worker: &Worker,
    now: DateTime<Utc>,
) -> (Snapshot, Claim) {
    let (s, claim) = store.claim_next(scope, worker, now, 10).unwrap().unwrap();
    (store.start(scope, &claim, s.revision, now).unwrap(), claim)
}
fn cancel(store: &mut WorkflowStore, scope: &Scope, id: &str, epoch: u64, now: DateTime<Utc>) {
    let revision = store.get(scope, id).unwrap().revision;
    let request = Cancellation {
        epoch,
        reason: CancellationReason::UserRequested,
        requested_at: now,
    };
    store.cancel(scope, id, revision, request, now).unwrap();
}
fn state(store: &WorkflowStore, scope: &Scope, id: &str) -> WorkflowState {
    store.get(scope, id).unwrap().record.state
}

#[test]
fn registered_worker_claims_runnable_work_and_takeover_fences_stale_holder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut a = WorkflowStore::open(&path).unwrap();
    let mut b = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    let worker_a = a.register_worker(&scope, "a", now).unwrap();
    let worker_b = b.register_worker(&scope, "b", now).unwrap();
    assert_eq!(b.register_worker(&scope, "b", now).unwrap().id(), "b");
    let other = Scope::new("tenant", "other").unwrap();
    assert!(a.claim_next(&other, &worker_a, now, 10).is_err());
    let proposed = WorkflowRecord::new(WorkflowId("p".into()), AttemptId("a".into()), "d".into());
    a.create(&scope, proposed, now).unwrap();
    ready(&mut a, &scope, "w", now);
    let (s, old) = run(&mut a, &scope, &worker_a, now);
    assert_eq!(
        (s.record.workflow_id.0.as_str(), s.record.generation),
        ("w", 1)
    );
    assert!(b.claim_next(&scope, &worker_b, now, 10).unwrap().is_none());
    let beat = a
        .heartbeat(&scope, &old, now + Duration::seconds(5), 10)
        .unwrap();
    assert_eq!(beat.record.state, WorkflowState::Running);
    let expired = now + Duration::seconds(15);
    assert!(a.heartbeat(&scope, &old, expired, 10).is_err());
    let (s, new) = run(&mut b, &scope, &worker_b, expired);
    assert_eq!(s.record.generation, 2);
    assert!(a.heartbeat(&scope, &old, expired, 10).is_err());
    assert!(
        a.finish(&scope, &old, Completion::Completed, &[], expired)
            .is_err()
    );
    assert!(
        a.prepare_effect(&scope, &old, s.revision, effect("e"), expired)
            .is_err()
    );
    let done = b
        .finish(&scope, &new, Completion::Completed, &[effect("e")], expired)
        .unwrap();
    assert_eq!(done.record.state, WorkflowState::Completed);
    assert!(
        b.finish(&scope, &new, Completion::Failed, &[], expired)
            .is_err()
    );
}

#[test]
fn concurrent_claimers_on_two_connections_never_share_work() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let scope = scope();
    let now = Utc::now();
    let mut store = WorkflowStore::open(&path).unwrap();
    for i in 0..16 {
        ready(&mut store, &scope, &format!("w{i}"), now);
    }
    let barrier = Barrier::new(2);
    let claimed: Vec<Vec<(String, u64)>> = thread::scope(|threads| {
        let handles: Vec<_> = ["a", "b"]
            .map(|name| {
                let (path, scope, barrier) = (&path, &scope, &barrier);
                threads.spawn(move || {
                    let mut store = WorkflowStore::open(path).unwrap();
                    let worker = store.register_worker(scope, name, now).unwrap();
                    barrier.wait();
                    let mut mine = Vec::new();
                    while let Some((s, _)) = store.claim_next(scope, &worker, now, 60).unwrap() {
                        mine.push((s.record.workflow_id.0, s.record.generation));
                    }
                    mine
                })
            })
            .into_iter()
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let all: Vec<_> = claimed.concat();
    let unique: HashSet<_> = all.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!((all.len(), unique.len()), (16, 16));
    assert!(all.iter().all(|(_, generation)| *generation == 1));
}

#[test]
fn cancel_racing_claim_is_requested_observed_then_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut worker_store = WorkflowStore::open(&path).unwrap();
    let mut canceller = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    let worker = worker_store.register_worker(&scope, "a", now).unwrap();
    // Cancel commits before the claim: nothing is claimable.
    ready(&mut worker_store, &scope, "first", now);
    cancel(&mut canceller, &scope, "first", 1, now);
    assert!(
        worker_store
            .claim_next(&scope, &worker, now, 10)
            .unwrap()
            .is_none()
    );
    // Claim commits first: a canceller holding the old revision must reload.
    ready(&mut worker_store, &scope, "second", now);
    let stale = canceller.get(&scope, "second").unwrap().revision;
    let (s, claim) = worker_store
        .claim_next(&scope, &worker, now, 10)
        .unwrap()
        .unwrap();
    let request = Cancellation {
        epoch: 1,
        reason: CancellationReason::UserRequested,
        requested_at: now,
    };
    assert!(
        canceller
            .cancel(&scope, "second", stale, request, now)
            .is_err()
    );
    cancel(&mut canceller, &scope, "second", 1, now);
    assert_eq!(
        state(&canceller, &scope, "second"),
        WorkflowState::CancelRequested
    );
    assert!(worker_store.start(&scope, &claim, s.revision, now).is_err());
    assert!(
        worker_store
            .claim_next(&scope, &worker, now, 10)
            .unwrap()
            .is_none()
    );
    let observed = worker_store.heartbeat(&scope, &claim, now, 10).unwrap();
    assert_eq!(observed.record.state, WorkflowState::Cancelling);
    let epoch = observed.record.cancellation.as_ref().unwrap().epoch;
    worker_store
        .acknowledge_cancel(&scope, "second", observed.revision, epoch, now)
        .unwrap();
    assert_eq!(
        state(&canceller, &scope, "second"),
        WorkflowState::Cancelled
    );
    assert!(worker_store.heartbeat(&scope, &claim, now, 10).is_err());
    assert!(
        worker_store
            .claim_next(&scope, &worker, now + Duration::hours(1), 10)
            .unwrap()
            .is_none()
    );
}

#[test]
fn cancel_racing_completion_keeps_the_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut store = WorkflowStore::open(&path).unwrap();
    let mut canceller = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    let worker = store.register_worker(&scope, "a", now).unwrap();
    ready(&mut store, &scope, "cancel-first", now);
    let (_, claim) = run(&mut store, &scope, &worker, now);
    cancel(&mut canceller, &scope, "cancel-first", 1, now);
    assert!(
        store
            .finish(
                &scope,
                &claim,
                Completion::Completed,
                &[effect("lost")],
                now
            )
            .is_err()
    );
    assert!(store.effect(&scope, "lost").is_err());
    let observed = store.heartbeat(&scope, &claim, now, 10).unwrap();
    store
        .acknowledge_cancel(&scope, "cancel-first", observed.revision, 1, now)
        .unwrap();
    ready(&mut store, &scope, "complete-first", now);
    let (_, claim) = run(&mut store, &scope, &worker, now);
    store
        .finish(
            &scope,
            &claim,
            Completion::Completed,
            &[effect("kept")],
            now,
        )
        .unwrap();
    let revision = canceller.get(&scope, "complete-first").unwrap().revision;
    let request = Cancellation {
        epoch: 1,
        reason: CancellationReason::UserRequested,
        requested_at: now,
    };
    assert!(
        canceller
            .cancel(&scope, "complete-first", revision, request, now)
            .is_err()
    );
    assert_eq!(
        state(&store, &scope, "complete-first"),
        WorkflowState::Completed
    );
    assert_eq!(
        store.pending_outbox_effects(&scope, MAX_PAGE).unwrap(),
        vec![effect("kept")]
    );
}

#[test]
fn result_commits_with_effects_atomically_and_dispatches_once_per_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sqlite");
    let mut store = WorkflowStore::open(&path).unwrap();
    let scope = scope();
    let now = Utc::now();
    let worker = store.register_worker(&scope, "a", now).unwrap();
    ready(&mut store, &scope, "w", now);
    let (_, claim) = run(&mut store, &scope, &worker, now);
    let effects = [effect("one"), effect("two")];
    store
        .finish(&scope, &claim, Completion::Completed, &effects, now)
        .unwrap();
    assert_eq!(
        store.pending_outbox_effects(&scope, MAX_PAGE).unwrap(),
        effects
    );
    // A reused idempotency key rolls back the entire second result.
    ready(&mut store, &scope, "dup", now);
    let (running, claim) = run(&mut store, &scope, &worker, now);
    let events = store.pending_events(&scope, MAX_PAGE).unwrap().len();
    let mut reused = effect("three");
    reused.idempotency_key = effect("one").idempotency_key;
    assert!(
        store
            .finish(&scope, &claim, Completion::Completed, &[reused], now)
            .is_err()
    );
    assert_eq!(store.get(&scope, "dup").unwrap(), running);
    assert_eq!(
        store.pending_events(&scope, MAX_PAGE).unwrap().len(),
        events
    );
    assert!(store.effect(&scope, "three").is_err());
    store
        .finish(&scope, &claim, Completion::Failed, &[], now)
        .unwrap();
    assert_eq!(
        store.dispatch_outbox_effect(&scope, "one").unwrap(),
        Some(effect("one"))
    );
    assert_eq!(store.dispatch_outbox_effect(&scope, "one").unwrap(), None);
    let winners: usize = thread::scope(|threads| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let (path, scope) = (&path, &scope);
                threads.spawn(move || {
                    let mut store = WorkflowStore::open(path).unwrap();
                    store
                        .dispatch_outbox_effect(scope, "two")
                        .unwrap()
                        .is_some() as usize
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(winners, 1);
    assert!(
        store
            .pending_outbox_effects(&scope, MAX_PAGE)
            .unwrap()
            .is_empty()
    );
    let applied = EffectOutcome::Applied {
        receipt_digest: "receipt".into(),
    };
    let entry = store
        .reconcile_effect(&scope, "one", applied.clone())
        .unwrap();
    assert_eq!(
        store.reconcile_effect(&scope, "one", applied).unwrap(),
        entry
    );
    let rejected = EffectOutcome::Rejected {
        reason: "late".into(),
    };
    assert!(store.reconcile_effect(&scope, "one", rejected).is_err());
}
