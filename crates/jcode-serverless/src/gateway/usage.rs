//! Tenant-wide active-turn accounting. Each concurrent turn consumes its own wall time.
//! One-second prepaid slices bound crash overcharging to one second per live turn.
//! State is fsynced and atomically replaced under a stable, cross-process file lock.
use super::*;
use anyhow::Context;
use std::{
    fs::File,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const DEFAULT_LIMIT_MS: u64 = 50 * 60 * 60 * 1000;
const SLICE_MS: u64 = 1000;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Ledger {
    month_start: u64,
    used_ms: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct VerifiedAllowance {
    #[serde(default)]
    pub account_created_at_unix_s: Option<u64>,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    limit_seconds: Option<u64>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: Option<bool>,
}

fn known_plan(plan: &str) -> Option<&str> {
    match plan {
        "none" | "plus" | "pro" | "max" | "ultra" | "flagship" => Some(plan),
        _ => None,
    }
}

fn effective_limit(tenant: &str, record: Option<&VerifiedAllowance>) -> u64 {
    record.and_then(|r| r.limit_seconds).map_or_else(
        || operator_limit(tenant),
        |s| s.max(DEFAULT_LIMIT_MS / 1000).saturating_mul(1000),
    )
}

fn current_used(ledger: &Ledger, month: u64) -> u64 {
    if ledger.month_start == month {
        ledger.used_ms
    } else {
        0
    }
}

#[path = "usage_snapshot.rs"]
mod snapshot;
pub(super) use snapshot::EntitlementCache;
pub use snapshot::TenantEntitlementSnapshot;

/// Persist an allowance from a trusted, server-verified billing/account source.
/// `limit_seconds` is calendar-month session time in seconds. Values below 50 hours are
/// clamped to the free allowance. `None` removes the verified override, restoring
/// the operator environment override (if any), otherwise the free 50 hours.
///
/// Never call this with an unverified client tier or client-supplied allowance.
/// Downgrades preserve consumed time and take effect on the next prepaid slice
/// (within one second). Local execution is unrestricted and rejects this API.
pub fn set_verified_allowance(
    store: &crate::TenantStore,
    limit_seconds: Option<u64>,
) -> Result<()> {
    write_verified(store, limit_seconds, None, None, None)
}

/// Only call after verifying the account with the Jcode account service.
pub fn set_verified_account(
    store: &crate::TenantStore,
    limit_seconds: Option<u64>,
    tier: &str,
    active: bool,
    account_created_at_unix_s: Option<u64>,
) -> Result<()> {
    write_verified(
        store,
        limit_seconds,
        known_plan(tier),
        Some(active),
        account_created_at_unix_s,
    )
}

fn write_verified(
    store: &crate::TenantStore,
    limit_seconds: Option<u64>,
    plan: Option<&str>,
    active: Option<bool>,
    account_created_at_unix_s: Option<u64>,
) -> Result<()> {
    anyhow::ensure!(
        !store.tenant_id().is_local(),
        "local usage has no serverless allowance"
    );
    let _lock = Store(store.clone()).lock()?;
    match (limit_seconds, active) {
        (Some(_), _) | (_, Some(_)) => {
            let allowance = VerifiedAllowance {
                limit_seconds: limit_seconds.map(|v| v.max(DEFAULT_LIMIT_MS / 1000)),
                plan: plan.map(str::to_owned),
                active,
                account_created_at_unix_s,
            };
            store.replace_scoped(ALLOWANCE, &serde_json::to_vec(&allowance)?)?;
        }
        (None, None) => match store.remove_scoped(ALLOWANCE) {
            Ok(()) => {}
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
            Err(e) => return Err(e),
        },
    }
    Ok(())
}

#[derive(Debug, serde::Serialize)]
pub(super) struct Exhausted {
    pub code: &'static str,
    pub used_seconds: f64,
    pub limit_seconds: f64,
    pub remaining_seconds: f64,
    pub reset_at_unix_s: u64,
    pub upgrade_url: &'static str,
}
impl std::fmt::Display for Exhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "serverless session hours exhausted")
    }
}
impl std::error::Error for Exhausted {}

fn operator_limit(tenant: &str) -> u64 {
    // Never trust task overlays for quota increases. Do not log config or tenant IDs.
    #[allow(clippy::disallowed_methods)]
    let Some(config) = std::env::var_os("JCODE_SERVERLESS_TENANT_HOURS") else {
        return DEFAULT_LIMIT_MS;
    };
    if let Some(config) = config.to_str()
        && let Ok(limits) = serde_json::from_str::<std::collections::HashMap<String, f64>>(config)
    {
        match limits.get(tenant) {
            None => return DEFAULT_LIMIT_MS,
            Some(n) if n.is_finite() && *n >= 50.0 => return (n * 3_600_000.0) as u64,
            _ => (),
        }
    }
    // Reservations run every second: report a bad configuration once, not per slice.
    static WARNING: std::sync::Once = std::sync::Once::new();
    WARNING.call_once(|| {
        crate::gateway::oplog::log(
            "Invalid JCODE_SERVERLESS_TENANT_HOURS override, using default allowance".to_string(),
        )
    });
    DEFAULT_LIMIT_MS
}

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("usage clock precedes Unix epoch")?
        .as_millis() as u64)
}

// UTC Gregorian month, without a timezone or platform date dependency.
fn month_bounds(ms: u64) -> (u64, u64) {
    let days = ms / 86_400_000;
    let mut year = 1970u64;
    let mut start = 0;
    loop {
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let lengths = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        for length in lengths {
            let end = start + length;
            if days < end {
                return (start * 86_400_000, end * 86_400_000);
            }
            start = end;
        }
        year += 1;
    }
}

const ALLOWANCE: &str = "serverless-usage/verified_allowance.json";
const LEDGER: &str = "serverless-usage/usage.json";
struct Store(crate::TenantStore);
impl Store {
    fn lock(&self) -> Result<File> {
        let lock = self.0.scoped_lock_file("serverless-usage/usage.lock")?;
        lock.lock()?;
        Ok(lock)
    }

    fn transaction<T>(
        &self,
        now: u64,
        op: impl FnOnce(&mut Ledger, u64, u64) -> Result<T>,
    ) -> Result<T> {
        let _lock = self.lock()?;
        let mut state: Ledger = match self.0.read_optional(LEDGER)? {
            Some(bytes) => serde_json::from_slice(&bytes).context("decode usage ledger")?,
            None => Ledger::default(),
        };
        let (month, end) = month_bounds(now);
        state.used_ms = current_used(&state, month);
        state.month_start = month;
        // Operator-only environment configuration, never request or transcript data.
        // Per-tenant overrides are a JSON object mapping tenant IDs to hour limits.
        let tenant = self.0.tenant_id().as_key();
        // A verified downgrade must replace a prior paid allowance, not keep
        // the historical maximum. Usage itself is never reset by tier changes.
        let limit = match self.0.read_optional(ALLOWANCE)? {
            Some(bytes) => {
                let allowance: VerifiedAllowance =
                    serde_json::from_slice(&bytes).context("decode trusted verified allowance")?;
                effective_limit(tenant, Some(&allowance))
            }
            None => effective_limit(tenant, None),
        };
        let result = op(&mut state, limit, end);
        self.0
            .replace_scoped(LEDGER, &serde_json::to_vec(&state)?)?;
        result
    }
    fn reserve(&self, now: u64) -> Result<(u64, u64)> {
        self.transaction(now, |s, limit, end| {
            if s.used_ms >= limit {
                return Err(Exhausted {
                    code: "serverless_hours_exhausted",
                    used_seconds: s.used_ms as f64 / 1000.0,
                    limit_seconds: limit as f64 / 1000.0,
                    remaining_seconds: 0.0,
                    reset_at_unix_s: end / 1000,
                    upgrade_url: "https://jcode.sh/pricing",
                }
                .into());
            }
            let amount = SLICE_MS.min(limit - s.used_ms).min(end - now);
            s.used_ms += amount;
            Ok((amount, s.month_start))
        })
    }
}

struct Reservation {
    store: Store,
    amount: u64,
    month: u64,
    started: Instant,
}
impl Reservation {
    fn acquire(ctx: &TenantContext) -> Result<Self> {
        let store = Store(ctx.store().clone());
        // Include tenant key in the override lookup without trusting client input.
        let (amount, month) = store.reserve(now_ms()?)?;
        Ok(Self {
            store,
            amount,
            month,
            started: Instant::now(),
        })
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let unused = self
            .amount
            .saturating_sub(self.started.elapsed().as_millis() as u64);
        if unused == 0 {
            return;
        }
        if let Err(error) = now_ms().and_then(|now| {
            self.store.transaction(now, |s, _, _| {
                if s.month_start == self.month {
                    s.used_ms = s.used_ms.saturating_sub(unused);
                }
                Ok(())
            })
        }) {
            crate::gateway::oplog::log(format!(
                "usage reservation refund failed (prepaid usage retained): {error:#}"
            ));
        }
    }
}

// Only the coordinator at a completed response boundary yields a listener.
// Keep the executor (including its grant and session lease) pinned but unpolled
// until we hold a new reservation. No detached task can resume a cancelled turn.
type TodoListener = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
tokio::task_local! {
    static TODO_IDLE: tokio::sync::mpsc::UnboundedSender<TodoListener>;
}

/// Await a passive todo signal, never a model or tool call. This is not a
/// general-purpose sleep: normal `bg wait` and tool execution stay metered.
pub async fn park_for_todo_event<T: Send + 'static>(
    listener: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let Ok(sender) = TODO_IDLE.try_with(Clone::clone) else {
        return listener.await;
    };
    let (done, result) = tokio::sync::oneshot::channel();
    sender
        .send(Box::pin(async move {
            if done.send(listener.await).is_err() {
                oplog::log("gateway todo receiver closed before delivery");
            }
        }))
        .map_err(|_| anyhow::anyhow!("todo listener lost its turn"))?;
    result.await.context("todo listener was dropped")?
}

/// Covers active execution, including tools and cancellation by dropping it.
/// No accounting files or timers are created for local execution.
pub async fn meter<T>(
    ctx: &TenantContext,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    if ctx.tenant_id().is_local() {
        return future.await;
    }
    reserved(ctx, future)?.await
}

/// Acquire the first slice before starting any live-turn maintenance. Keep
/// the executor pinned inside the meter, including across passive listeners.
pub(super) fn reserved<T>(
    ctx: &TenantContext,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<impl std::future::Future<Output = Result<T>>> {
    Ok(run_reserved(ctx, Reservation::acquire(ctx)?, future))
}

async fn run_reserved<T>(
    ctx: &TenantContext,
    mut reservation: Reservation,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let (sender, mut idle) = tokio::sync::mpsc::unbounded_channel();
    let future = TODO_IDLE.scope(sender, future);
    tokio::pin!(future);
    loop {
        let deadline = tokio::time::Instant::from_std(
            reservation.started + Duration::from_millis(reservation.amount),
        );
        tokio::select! {
            biased;
            Some(listener) = idle.recv() => {
                drop(reservation);
                listener.await;
                reservation = Reservation::acquire(ctx)?;
            }
            _ = tokio::time::sleep_until(deadline) => {
                drop(reservation);
                reservation = Reservation::acquire(ctx)?;
            }
            result = &mut future => return result,
        }
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
