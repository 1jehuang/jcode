use super::*;
use tokio_util::sync::CancellationToken;

fn delta(text: &str) -> Part {
    Part::Event {
        event: Box::new(StreamEvent::TextDelta(text.into())),
        input_includes_cache: None,
    }
}

fn pending(pool: &Arc<InferenceJobs>, id: u64, tx: &Writer) -> Result<CancellationToken> {
    let stopped = CancellationToken::new();
    let guard = stopped.clone().drop_guard();
    pool.start(
        id,
        tx,
        Default::default(),
        CancellationToken::new(),
        async move {
            let _guard = guard;
            std::future::pending().await
        },
    )?;
    Ok(stopped)
}

#[tokio::test]
async fn only_the_unacknowledged_suffix_survives_one_or_more_disconnects() -> Result<()> {
    let pool = Arc::new(InferenceJobs::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stopped = pending(&pool, 7, &tx)?;
    pool.publish(7, delta("one")).unwrap();
    pool.publish(7, delta("two")).unwrap();
    assert!(matches!(rx.try_recv()?, Frame::InferPart { seq: 1, .. }));
    assert!(matches!(rx.try_recv()?, Frame::InferPart { seq: 2, .. }));
    assert!(pool.resume(7, 0, None, &tx).is_err());
    pool.acknowledge(7, 1, None)?;
    pool.detach();
    assert!(pool.acknowledge(7, 2, None).is_err());
    pool.publish(7, delta("three")).unwrap();
    assert!(rx.try_recv().is_err());
    assert!(pool.resume(7, 0, None, &tx).is_err());
    assert!(pool.resume(7, 4, None, &tx).is_err());
    pool.resume(7, 2, None, &tx)?;
    assert!(matches!(rx.try_recv()?, Frame::InferPart { seq: 3, .. }));
    pool.detach();
    pool.publish(7, Part::End { error: None }).unwrap();
    pool.resume(7, 3, None, &tx)?;
    assert!(matches!(
        rx.try_recv()?,
        Frame::InferPart {
            seq: 4,
            part: Part::End { error: None },
            ..
        }
    ));
    pool.acknowledge(7, 4, None)?;
    stopped.cancelled().await;
    assert!(pool.lock().jobs.is_empty());
    assert!(pending(&pool, 7, &tx).is_err());
    pool.resume(7, 4, None, &tx)?;
    assert!(matches!(rx.try_recv()?, Frame::InferGone { id: 7 }));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn expiry_cannot_be_extended_by_an_unclaimed_repair_and_cancel_does_not_restart() -> Result<()>
{
    let pool = Arc::new(InferenceJobs::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let expired = pending(&pool, 1, &tx)?;
    let cancelled = pending(&pool, 2, &tx)?;
    let live = pending(&pool, 3, &tx)?;
    pool.detach();
    tokio::time::advance(GRACE - Duration::from_millis(1)).await;
    assert!(!expired.is_cancelled());
    pool.cancel(2);
    pool.detach();
    pool.resume(3, 0, None, &tx)?;
    tokio::time::advance(Duration::from_millis(1)).await;
    for id in [1, 2] {
        pool.resume(id, 0, None, &tx)?;
        assert!(matches!(rx.try_recv()?,Frame::InferGone{id:x} if x==id));
        assert!(pending(&pool, id, &tx).is_err());
    }
    tokio::task::yield_now().await;
    assert!(expired.is_cancelled() && cancelled.is_cancelled());
    assert!(!live.is_cancelled());
    drop(Connection(Some(pool.clone())));
    tokio::task::yield_now().await;
    assert!(live.is_cancelled());
    Ok(())
}

#[tokio::test]
async fn exhausted_journal_aborts_instead_of_truncating_or_resubmitting() -> Result<()> {
    let pool = Arc::new(InferenceJobs::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stopped = pending(&pool, 9, &tx)?;
    pool.detach();
    for _ in 0..MAX_EVENTS {
        pool.publish(9, delta("x")).unwrap();
    }
    assert!(pool.publish(9, Part::End { error: None }).is_err());
    pool.resume(9, 0, None, &tx)?;
    assert!(matches!(rx.try_recv()?, Frame::InferGone { id: 9 }));
    assert!(pending(&pool, 9, &tx).is_err());
    stopped.cancelled().await;
    Ok(())
}

#[tokio::test]
async fn retiring_a_turn_revokes_its_detached_result_before_any_join() -> Result<()> {
    let pool = Arc::new(InferenceJobs::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let lifetime = CancellationToken::new();
    pool.start(4, &tx, Default::default(), lifetime.clone(), async { 4 })?;
    pool.detach();
    pool.publish(4, Part::End { error: None }).unwrap();
    lifetime.cancel();
    pool.resume(4, 0, None, &tx)?;
    assert!(matches!(rx.try_recv()?, Frame::InferGone { id: 4 }));
    assert!(pool.lock().jobs.is_empty());
    Ok(())
}
