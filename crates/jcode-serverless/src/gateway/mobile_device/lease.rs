//! The connection and its RPCs are not the authorization timer. Only a live,
//! authenticated endpoint can refresh its own deadline. No credentials, socket
//! handles, commands or tool results are kept in this object.
use super::*;
use tokio::time::{Instant as Timer, sleep, timeout};

const MAX_AGE: Duration = Duration::from_secs(workspace_access::GRANT_TTL_SECS);
const LEAD: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
struct Deadline {
    wall: SystemTime,
    timer: Timer,
}

impl Deadline {
    fn new(until: SystemTime) -> Self {
        let wall = until.min(SystemTime::now() + MAX_AGE);
        let timer = Timer::now()
            + wall
                .duration_since(SystemTime::now())
                .unwrap_or(Duration::ZERO);
        Self { wall, timer }
    }

    fn remaining(self) -> Duration {
        self.timer.saturating_duration_since(Timer::now()).min(
            self.wall
                .duration_since(SystemTime::now())
                .unwrap_or(Duration::ZERO),
        )
    }
}

#[derive(Clone)]
pub struct DeviceLease {
    deadline: Arc<StdMutex<Deadline>>,
    renewable: bool,
}

pub enum DeviceCheck {
    Confirmed(SystemTime),
    Unavailable,
    Denied,
}

impl DeviceLease {
    pub const HEADER: &'static str = "x-jcode-device-lease";
    pub const VERSION: &'static str = "v1";

    pub fn new(until: SystemTime, renewable: bool) -> Self {
        Self {
            deadline: Arc::new(StdMutex::new(Deadline::new(until))),
            renewable,
        }
    }

    pub fn remaining(&self) -> Duration {
        self.deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remaining()
    }

    pub fn renewable(&self) -> bool {
        self.renewable
    }

    fn extend(&self, until: SystemTime) -> bool {
        let next = Deadline::new(until);
        let mut current = self.deadline.lock().unwrap_or_else(|e| e.into_inner());
        if current.remaining().is_zero() || next.wall <= current.wall || next.timer <= current.timer
        {
            return false;
        }
        *current = next;
        true
    }

    /// Poll alongside the *same* serving future until denial or expiry.
    /// A transport EOF drops this future, never the other way round on success.
    /// The return value distinguishes an explicit denial from a timed-out lease.
    pub async fn maintain<F: Future<Output = DeviceCheck> + Send>(
        &self,
        mut check: impl FnMut() -> F + Send,
    ) -> bool {
        let mut backoff = Duration::from_secs(1);
        loop {
            let left = self.remaining();
            if left.is_zero() {
                return false;
            }
            if !self.renewable || left > LEAD {
                sleep(if self.renewable { left - LEAD } else { left }).await;
                continue;
            }
            match timeout(REQUEST_READ_TIMEOUT.min(left), check()).await {
                Ok(DeviceCheck::Denied) => {
                    *self.deadline.lock().unwrap_or_else(|e| e.into_inner()) =
                        Deadline::new(UNIX_EPOCH);
                    return true;
                }
                Ok(DeviceCheck::Confirmed(until)) if self.extend(until) => {
                    backoff = Duration::from_secs(1);
                    if self.remaining() > LEAD {
                        continue;
                    }
                }
                // A stale sample, transient outage or late confirmation never
                // buys extra time. Bound attempts even on unusually short TTLs.
                _ => {}
            }
            sleep(backoff.min(self.remaining())).await;
            backoff = (backoff * 2).min(Duration::from_secs(15));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test(start_paused = true)]
    async fn repeated_renewals_keep_one_live_lease_and_never_stack_time() {
        let lease = DeviceLease::new(SystemTime::now() + Duration::from_secs(3600), true);
        let calls = AtomicUsize::new(0);
        let start = tokio::time::Instant::now();
        let work = lease.maintain(|| async {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => DeviceCheck::Unavailable,
                1 => std::future::pending().await,
                _ => DeviceCheck::Confirmed(SystemTime::now() + Duration::from_secs(7200)),
            }
        });
        tokio::select! {
            biased;
            _ = work => panic!("renewal ended a live device"),
            _ = async {
                tokio::time::sleep_until(start + Duration::from_secs(3479)).await;
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                tokio::time::sleep_until(start + Duration::from_secs(3601)).await;
                assert_eq!(calls.load(Ordering::SeqCst), 3);
                assert!((3400..=3500).contains(&lease.remaining().as_secs()));
                tokio::time::sleep_until(start + Duration::from_secs(7200)).await;
                assert_eq!(calls.load(Ordering::SeqCst), 4);
                assert!((3300..=3400).contains(&lease.remaining().as_secs()));
            } => ()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn legacy_denied_stalled_and_late_checks_cannot_extend_device_access() {
        let new = |enabled| DeviceLease::new(SystemTime::now() + Duration::from_secs(10), enabled);
        let legacy = new(false);
        assert!(!legacy.maintain(|| async { panic!("legacy renewal") }).await);
        assert!(legacy.remaining().is_zero());
        let denied = new(true);
        assert!(denied.maintain(|| async { DeviceCheck::Denied }).await);
        assert!(denied.remaining().is_zero());
        let stale = new(true);
        assert!(
            !stale
                .maintain(|| async { DeviceCheck::Confirmed(UNIX_EPOCH) })
                .await
        );
        assert!(stale.remaining().is_zero());
        let late = new(true);
        assert!(!late.maintain(std::future::pending).await);
        assert!(!late.extend(SystemTime::now() + Duration::from_secs(3600)));
        assert!(late.remaining().is_zero());
    }
}
