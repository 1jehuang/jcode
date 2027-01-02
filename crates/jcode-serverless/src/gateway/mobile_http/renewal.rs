//! Computer permission for an executing turn, not a new client grant. The
//! gateway checks the submitting account again, just as at grant exchange.
//! Nothing is sent to the agent or persisted for a future request.
use super::*;
use tokio::time::{sleep, timeout};

#[cfg(test)]
mod tests;

// Allows two full verifier timeouts plus backoff before the old lease closes.
const LEAD: u64 = 45;

/// Only a known transient verifier failure may be retried. In particular an
/// account denial, malformed identity or unknown error is not a timeout.
#[derive(Debug)]
pub struct AccountCheckUnavailable;

impl std::fmt::Display for AccountCheckUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Jcode account verification temporarily unavailable")
    }
}

impl std::error::Error for AccountCheckUnavailable {}

// The executor owns the only writer. Closing the request or cancelling its
// future drops the timer AND any in-flight account check, even if a tool or
// a response writer still holds a copy of the workspace.
struct Execution<'a>(&'a MobileWorkspace);

impl Drop for Execution<'_> {
    fn drop(&mut self) {
        self.0.device_expires.store(0, Ordering::Release);
    }
}

impl MobileWorkspace {
    pub(in crate::gateway) async fn meter_turn<T>(
        ctx: &TenantContext,
        session: &str,
        request: &TurnRequest,
        verifier: Option<AccountVerifier>,
        executor: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let device = ctx.sandbox_workspace(session).filter(|w| {
            w.device_authorized() && request.tool_scope().is_none_or(|s| s.permits("env"))
        });
        let (Some(workspace), Some(verify)) = (device, verifier) else {
            return usage::meter(ctx, executor).await;
        };
        // The meter deliberately stops polling the executor while parked
        // on a passive todo. Keep only this check and the listener awake.
        let work = usage::reserved(ctx, executor)?;
        tokio::pin!(work);
        let lease = Execution(workspace);
        tokio::select! {
            biased;
            _ = workspace.renew_devices(&verify, now_unix_s) => {
                // A rejection disables the computer, not unrelated inference.
                drop(lease);
                work.await
            }
            output = &mut work => output,
        }
    }

    async fn renew_devices(&self, verify: &AccountVerifier, now: impl Fn() -> u64) {
        let mut backoff = 1;
        loop {
            let lease = self.device_authority();
            let start = now();
            if !lease.active(start) {
                return;
            }
            let left = lease.expires - start;
            if left > LEAD {
                sleep(Duration::from_secs(left - LEAD)).await;
                continue;
            }

            // No strong reference across the network await. A verifier
            // callback, delayed response or retained tool cannot own a turn.
            let Some(token) = self.account.upgrade().map(|a| a.expose().to_owned()) else {
                return;
            };
            let budget = REQUEST_READ_TIMEOUT.min(Duration::from_secs(left));
            let checked = match timeout(budget, verify(token)).await {
                Ok(Ok(tenant)) => tenant,
                Ok(Err(error)) if !error.is::<AccountCheckUnavailable>() => return,
                _ => {
                    let remaining = lease.expires.saturating_sub(now());
                    if remaining <= backoff {
                        // Preserve the existing permission until its deadline,
                        // but never issue another check beyond it.
                        sleep(Duration::from_secs(remaining)).await;
                        return;
                    }
                    sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(8);
                    continue;
                }
            };
            let Some(next) = self
                .device_authority()
                .renewed_device_expiry(Some(checked.as_key()), now())
            else {
                return;
            };
            self.device_expires.store(next, Ordering::Release);
            backoff = 1;
        }
    }
}
