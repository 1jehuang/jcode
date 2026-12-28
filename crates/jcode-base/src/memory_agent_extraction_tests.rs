use super::{FINAL_EXTRACTION_SHUTDOWN_GRACE, guard_final_extraction};
use crate::runtime_activity::ActivityGate;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::oneshot;

#[test]
fn admission_precedes_spawn_and_respects_existing_fences() {
    let gate = ActivityGate::default();
    let prepare = || guard_final_extraction(&gate, "source", std::future::pending());
    let source = BTreeSet::from(["source".to_owned()]);

    // The fallback thread has not even built its runtime yet.
    let task = prepare().unwrap();
    assert!(gate.try_idle().is_none());
    assert!(gate.try_idle_sessions(&source).is_none());
    assert!(
        gate.try_idle_sessions(&BTreeSet::from(["other".to_owned()]))
            .is_some()
    );
    drop(task);

    let shutdown = gate.try_idle().unwrap();
    assert!(prepare().is_none());
    drop(shutdown);
    let _transfer = gate.try_idle_sessions(&source).unwrap();
    assert!(prepare().is_none());
}

#[tokio::test]
async fn detached_extraction_blocks_idle_until_completion_or_abort() {
    for abort in [false, true] {
        let gate = ActivityGate::default();
        let (started, running) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        let task = guard_final_extraction(&gate, "source", async move {
            started.send(()).unwrap();
            wait.await.unwrap();
        })
        .unwrap();
        let handle = tokio::spawn(task);
        running.await.unwrap();
        assert!(gate.try_idle().is_none());
        if abort {
            handle.abort();
            assert!(handle.await.unwrap_err().is_cancelled());
            assert!(release.is_closed());
        } else {
            release.send(()).unwrap();
            handle.await.unwrap();
        }
        assert!(gate.try_idle().is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn grace_releases_only_the_reservation_not_the_request() {
    let gate = ActivityGate::default();
    let (release, wait) = oneshot::channel();
    let (receipt, received) = oneshot::channel();
    let task = guard_final_extraction(&gate, "source", async move {
        receipt.send(wait.await.unwrap()).unwrap();
    })
    .unwrap();
    tokio::pin!(task);
    assert!(futures::poll!(task.as_mut()).is_pending());
    // Paused-time sleep drives the timer wheel before the next explicit poll.
    tokio::time::sleep(FINAL_EXTRACTION_SHUTDOWN_GRACE - Duration::from_secs(1)).await;
    assert!(futures::poll!(task.as_mut()).is_pending());
    assert!(gate.try_idle().is_none());

    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(futures::poll!(task.as_mut()).is_pending());
    assert!(gate.try_idle().is_some());
    release.send("original response").unwrap();
    task.await;
    assert_eq!(received.await.unwrap(), "original response");
}
