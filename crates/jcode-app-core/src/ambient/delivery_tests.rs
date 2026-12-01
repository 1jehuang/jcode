//! Purpose: Exercise scheduled journal recovery, fencing, cancellation and concurrent writers.
//! Invariants: Fixtures use isolated paths and process exits without user sessions.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/delivery_tests.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/delivery.rs
//! ├── crates/jcode-app-core/src/ambient/persistence.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: chrono [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;

#[test]
fn held_queue_lock_returns_promptly_without_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let mut queue = ScheduledQueue::load(path.clone());
    queue.try_push(item("kept")).unwrap();
    let before = std::fs::read(&path).unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("json.lock"))
        .unwrap();
    lock.lock().unwrap();
    let start = std::time::Instant::now();
    assert!(queue.try_push(item("busy")).is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn admitted_effect_owner_loss_is_visible_and_never_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let mut queue = ScheduledQueue::load(path.clone());
    queue.try_push(item("uncertain")).unwrap();
    let claim = queue.claim_direct().unwrap().unwrap();
    assert!(queue.begin_delivery(&claim).unwrap());
    drop(claim);
    let mut recovered = ScheduledQueue::load(path);
    assert!(recovered.claim_direct().unwrap().is_none());
    assert_eq!(recovered.len(), 1);
    assert!(matches!(
        recovered.delivery_states().unwrap()[0].1,
        DeliveryState::Uncertain { .. }
    ));
}

#[test]
fn admitted_failure_keeps_uncertain_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = ScheduledQueue::load(dir.path().join("queue.json"));
    queue.try_push(item("uncertain")).unwrap();
    let claim = queue.claim_direct().unwrap().unwrap();
    queue.begin_delivery(&claim).unwrap();
    queue
        .finish_delivery(&claim, Some("connection closed after send".into()))
        .unwrap();
    drop(claim);
    assert!(queue.claim_direct().unwrap().is_none());
    assert!(matches!(
        queue.delivery_states().unwrap()[0].1,
        DeliveryState::Uncertain { .. }
    ));
}

fn item(name: &str) -> ScheduledItem {
    AmbientManager::scheduled_item(ScheduleRequest {
        wake_in_minutes: None,
        wake_at: Some(Utc::now() - chrono::Duration::seconds(1)),
        context: name.into(),
        priority: Priority::Normal,
        target: ScheduleTarget::Session {
            session_id: name.into(),
        },
        created_by_session: name.into(),
        working_dir: None,
        task_description: None,
        relevant_files: vec![],
        git_branch: None,
        additional_context: None,
    })
}

#[test]
fn durable_claim_restart_retry_fence_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    // Legacy JSON list migrates in place, preserving item fields.
    storage::write_json(&path, &vec![item("owner")]).unwrap();
    let mut first = ScheduledQueue::load(path.clone());
    let claim = first.claim_direct().unwrap().unwrap();
    let mut second = ScheduledQueue::load(path.clone());
    assert!(second.claim_direct().unwrap().is_none());
    assert_eq!(second.len(), 1);
    assert!(
        second
            .cancel_owned(&claim.item.id, Some("intruder"))
            .is_err()
    );
    let old_token = claim.token.clone();
    let original = claim.item.clone();
    drop(claim);
    let recovered = second.claim_direct().unwrap().unwrap();
    assert_eq!(recovered.item, original);
    assert_ne!(old_token, recovered.token);
    // A stale receipt cannot acknowledge a replacement claim.
    let stale = DeliveryClaim {
        item: original.clone(),
        token: old_token,
        _owner: std::fs::File::open(&path).unwrap(),
    };
    assert!(!first.finish_delivery(&stale, None).unwrap());
    assert!(
        second
            .finish_delivery(&recovered, Some("offline".into()))
            .unwrap()
    );
    drop(recovered);
    let mut reopened = ScheduledQueue::load(path.clone());
    assert_eq!(reopened.len(), 1);
    assert!(reopened.claim_direct().unwrap().is_none());
    reopened
        .transact_records(|records| {
            if let DeliveryState::Retry { retry_at, .. } = &mut records[0].delivery {
                *retry_at = Utc::now() - chrono::Duration::seconds(1);
            } else {
                panic!("retry not persisted")
            }
            Ok(())
        })
        .unwrap();
    let retry = reopened.claim_direct().unwrap().unwrap();
    first
        .cancel_owned(&retry.item.id, Some("owner"))
        .unwrap()
        .unwrap();
    assert!(!reopened.claim_current(&retry).unwrap());
    assert!(!reopened.finish_delivery(&retry, None).unwrap());
    assert!(ScheduledQueue::load(path).is_empty());
    assert!(matches!(
        first.delivery_states().unwrap()[0].1,
        DeliveryState::Cancelled { .. }
    ));
}

#[test]
fn durable_claim_concurrent_mutations_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let mut queue = ScheduledQueue::load(path.clone());
    let low = item("low");
    let mut high = item("high");
    high.priority = Priority::High;
    queue.try_push(low).unwrap();
    queue.try_push(high.clone()).unwrap();
    let claim = queue.claim_direct().unwrap().unwrap();
    assert_eq!(claim.item.id, high.id);
    std::thread::scope(|scope| {
        for index in 0..8 {
            let path = path.clone();
            scope.spawn(move || {
                let mut queue = ScheduledQueue::load(path);
                let item = item(&format!("writer-{index}"));
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while let Err(error) = queue.try_push(item.clone()) {
                    assert!(std::time::Instant::now() < deadline, "{error:#}");
                    std::thread::yield_now();
                }
            });
        }
    });
    queue.finish_delivery(&claim, None).unwrap();
    let mut reopened = ScheduledQueue::load(path);
    assert_eq!(reopened.len(), 9);
    assert!(matches!(
        reopened
            .delivery_states()
            .unwrap()
            .iter()
            .find(|(i, _)| i.id == high.id)
            .unwrap()
            .1,
        DeliveryState::Delivered { .. }
    ));
}

#[test]
fn durable_claim_process_child() {
    let Some(path) = std::env::var_os("JCODE_DURABLE_QUEUE_CHILD") else {
        return;
    };
    let mut queue = ScheduledQueue::load(path.into());
    let _claim = queue.claim_direct().unwrap().unwrap();
    // Exit without destructors, like a daemon crash. The kernel releases locks.
    std::process::exit(0);
}

#[test]
fn durable_claim_process_exit_recovers_repository_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let mut original = item("isolated");
    original.working_dir = Some(dir.path().display().to_string());
    original.git_branch = Some("fixture-branch".into());
    original.relevant_files = vec!["fixture.rs".into()];
    let mut queue = ScheduledQueue::load(path.clone());
    queue.try_push(original.clone()).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ambient::delivery::tests::durable_claim_process_child",
        ])
        .env("JCODE_DURABLE_QUEUE_CHILD", &path)
        .status()
        .unwrap();
    assert!(status.success());
    let recovered = queue.claim_direct().unwrap().unwrap();
    assert_eq!(recovered.item, original);
    queue.finish_delivery(&recovered, None).unwrap();
    assert!(ScheduledQueue::load(path).is_empty());
}
