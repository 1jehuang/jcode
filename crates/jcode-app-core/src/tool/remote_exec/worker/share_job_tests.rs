//! Cancellation and cutoff tests use held tasks so they can check ownership
//! without depending on OS process scheduling. The socket tests run real Bash.
use super::*;
use std::time::SystemTime;
use tokio::sync::oneshot;
use tokio::time::{advance, timeout};

fn connect(cache: &Cache, seconds: u64, jobs: bool) {
    let until = SystemTime::now() + Duration::from_secs(seconds);
    cache.connected(Uuid::new_v4(), DeviceLease::new(until, false), jobs);
}

fn hold(cache: &Cache, id: u64) -> oneshot::Receiver<()> {
    let (held, dropped) = oneshot::channel();
    let job = async move {
        let _held = held;
        std::future::pending::<u64>().await
    };
    assert!(cache.start(id, "chat", job).is_ok());
    dropped
}

async fn stopped(job: oneshot::Receiver<()>) {
    assert!(
        timeout(Duration::from_millis(50), job)
            .await
            .expect("orphan task survived")
            .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn only_a_unique_matching_claim_can_take_over_until_original_expiry() {
    let cache = Cache::default();
    connect(&cache, 14, true);
    let mut held = hold(&cache, 1);
    cache.disconnected();
    connect(&cache, 120, true);
    assert!(matches!(
        cache.lookup(1, "other".into()).await,
        Frame::ReceiptMiss { id: 1 }
    ));
    cache.cancel_previous(1, "other");
    assert!(matches!(
        cache.lookup(2, "chat".into()).await,
        Frame::ReceiptMiss { id: 2 }
    ));
    let claim = cache.lookup(1, "chat".into());
    assert!(matches!(
        cache.lookup(1, "chat".into()).await,
        Frame::ReceiptMiss { id: 1 }
    ));
    advance(Duration::from_secs(11)).await;
    tokio::task::yield_now().await;
    assert_eq!(held.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    assert!(matches!(
        timeout(Duration::from_secs(4), claim).await.unwrap(),
        Frame::ReceiptMiss { id: 1 }
    ));
    stopped(held).await;
}

#[tokio::test(start_paused = true)]
async fn unclaimed_jobs_die_at_the_earlier_cutoff_even_without_a_new_socket() {
    for (ttl, loss) in [(60, 10), (3, 3)] {
        for reconnected in [false, true] {
            let cache = Cache::default();
            connect(&cache, ttl, true);
            let mut job = hold(&cache, 7);
            cache.disconnected();
            if reconnected {
                connect(&cache, 90, true);
            }
            advance(Duration::from_secs(loss - 1)).await;
            tokio::task::yield_now().await;
            assert_eq!(job.try_recv(), Err(oneshot::error::TryRecvError::Empty));
            advance(Duration::from_secs(1)).await;
            assert!(matches!(
                cache.lookup(7, "chat".into()).await,
                Frame::ReceiptMiss { id: 7 }
            ));
            stopped(job).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_logout_downgrade_and_second_loss_never_grant_another_window() {
    for reason in [
        "stop",
        "clear",
        "downgrade",
        "second",
        "offline_stop",
        "claimed_stop",
    ] {
        let cache = Cache::default();
        connect(&cache, 60, true);
        let job = hold(&cache, 7);
        if reason == "stop" {
            cache.cancel(7);
        }
        cache.disconnected();
        connect(&cache, 60, reason != "downgrade");
        match reason {
            "clear" => cache.clear(),
            "second" => cache.disconnected(),
            "offline_stop" => {
                let mut fresh = hold(&cache, 7);
                cache.cancel_previous(7, "chat");
                assert_eq!(fresh.try_recv(), Err(oneshot::error::TryRecvError::Empty));
            }
            "claimed_stop" => drop(cache.lookup(7, "chat".into())),
            _ => {}
        }
        stopped(job).await;
        assert!(matches!(
            cache.lookup(7, "chat".into()).await,
            Frame::ReceiptMiss { id: 7 }
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn excess_and_unnegotiated_jobs_are_returned_unstarted() {
    let cache = Cache::default();
    connect(&cache, 120, false);
    assert!(cache.start(1, "chat", std::future::pending()).is_err());
    connect(&cache, 120, true);
    let jobs: Vec<_> = (1..=COUNT as u64).map(|id| hold(&cache, id)).collect();
    assert!(cache.start(55, "chat", std::future::pending()).is_err());
    cache.clear();
    for job in jobs {
        stopped(job).await;
    }
}
