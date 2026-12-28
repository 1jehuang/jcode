//! One polling thread also reclaims the displayed generation. Dropping the
//! poller's reference alone leaves thousands of frees on the input thread.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

enum Command {
    Refresh,
    Retire(Arc<Snapshot>),
}

pub(super) struct Poller {
    tx: mpsc::Sender<Command>,
    requested: Arc<AtomicBool>,
}

impl Poller {
    pub fn start(
        shared: Arc<Mutex<DashboardState>>,
        url: String,
        token: Option<String>,
        waker: Waker,
    ) -> Self {
        // At most one queued refresh and one retirement per new generation
        // produced by this same consumer. Neither ever waits for slow I/O.
        let (tx, rx) = mpsc::channel();
        let requested = Arc::new(AtomicBool::new(false));
        let pending = requested.clone();
        std::thread::spawn(move || {
            let mut body = Vec::new();
            loop {
                let result =
                    admin::fetch_status(&url, token.as_deref(), &mut body).map(Snapshot::prepare);
                let retired = dashboard_lock(&shared).publish(result);
                waker.wake_by_ref();
                let next = Instant::now() + Duration::from_secs(1);
                drop(retired);
                loop {
                    match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                        Ok(Command::Retire(old)) => drop(old),
                        Ok(Command::Refresh) => {
                            pending.store(false, Ordering::Relaxed);
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        });
        Self { tx, requested }
    }

    pub fn refresh(&self) -> Result<()> {
        if !self.requested.swap(true, Ordering::Relaxed) {
            self.tx
                .send(Command::Refresh)
                .context("dashboard poller stopped")?;
        }
        Ok(())
    }

    pub fn retire(&self, old: Arc<Snapshot>) {
        if let Err(err) = self.tx.send(Command::Retire(old)) {
            // A stopped poller cannot reclaim the old frame for us.
            drop(err.0);
        }
    }
}

#[cfg(test)]
#[test]
fn refresh_bursts_do_not_queue_reads_or_lose_retirements() {
    let (tx, rx) = mpsc::channel();
    let poller = Poller {
        tx,
        requested: Arc::new(AtomicBool::new(false)),
    };
    let mut view = DashboardState::default();
    let shared = Mutex::new(DashboardState::default());
    dashboard_lock(&shared).publish(Ok(Snapshot::prepare(demo_snapshot())));
    assert!(view.sync(&shared, false, Some(&poller)));
    let old = Arc::downgrade(view.snapshot.as_ref().unwrap());
    for _ in 0..100 {
        poller.refresh().unwrap();
    }
    dashboard_lock(&shared).publish(Err(anyhow::anyhow!("stale")));
    assert!(view.sync(&shared, false, Some(&poller)));
    assert!(matches!(rx.try_recv(), Ok(Command::Refresh)));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

    dashboard_lock(&shared).publish(Ok(Snapshot::prepare(demo_snapshot())));
    assert!(view.sync(&shared, false, Some(&poller)));
    assert_eq!(old.strong_count(), 1);
    assert!(matches!(rx.try_recv(), Ok(Command::Retire(_))));
    assert_eq!(old.strong_count(), 0);
}
