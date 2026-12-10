//! Tenant-wide active-turn accounting. Each concurrent turn consumes its own wall time.
//! One-second prepaid slices bound crash overcharging to one second per live turn.
//! State is fsynced and atomically replaced under a stable, cross-process file lock.
use super::*;
use anyhow::Context;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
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
    let store = Store {
        root: store.root().join("serverless-usage"),
    };
    let _lock = store.lock()?;
    let path = store.root.join("verified_allowance.json");
    match (limit_seconds, active) {
        (Some(_), _) | (_, Some(_)) => {
            let allowance = VerifiedAllowance {
                limit_seconds: limit_seconds.map(|v| v.max(DEFAULT_LIMIT_MS / 1000)),
                plan: plan.map(str::to_owned),
                active,
                account_created_at_unix_s,
            };
            let tmp = store.root.join("verified_allowance.json.pending");
            let mut file = File::create(&tmp)?;
            file.write_all(&serde_json::to_vec(&allowance)?)?;
            file.sync_all()?;
            std::fs::rename(tmp, path)?;
        }
        (None, None) => match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        },
    }
    File::open(&store.root)?.sync_all()?;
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

struct Store {
    root: PathBuf,
}
impl Store {
    fn lock(&self) -> Result<File> {
        std::fs::create_dir_all(&self.root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("usage.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn transaction<T>(
        &self,
        now: u64,
        op: impl FnOnce(&mut Ledger, u64, u64) -> Result<T>,
    ) -> Result<T> {
        let _lock = self.lock()?;
        let path = self.root.join("usage.json");
        let mut state: Ledger = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("decode usage ledger")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
            Err(e) => return Err(e.into()),
        };
        let (month, end) = month_bounds(now);
        state.used_ms = current_used(&state, month);
        state.month_start = month;
        // Operator-only environment configuration, never request or transcript data.
        // Per-tenant overrides are a JSON object mapping tenant IDs to hour limits.
        let tenant = self
            .root
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        // A verified downgrade must replace a prior paid allowance, not keep
        // the historical maximum. Usage itself is never reset by tier changes.
        let limit = match std::fs::read(self.root.join("verified_allowance.json")) {
            Ok(bytes) => {
                let allowance: VerifiedAllowance =
                    serde_json::from_slice(&bytes).context("decode trusted verified allowance")?;
                effective_limit(tenant, Some(&allowance))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                effective_limit(tenant, None)
            }
            Err(error) => return Err(error.into()),
        };
        let result = op(&mut state, limit, end);
        let tmp = self.root.join("usage.json.pending");
        let mut file = File::create(&tmp)?;
        file.write_all(&serde_json::to_vec(&state)?)?;
        file.sync_all()?;
        std::fs::rename(tmp, path)?;
        File::open(&self.root)?.sync_all()?;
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
        let store = Store {
            root: ctx.store.root().join("serverless-usage"),
        };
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

/// Covers the entire executor future, including tools and cancellation by dropping it.
/// No accounting files or timers are created for local execution.
pub(super) async fn meter<T>(
    ctx: &TenantContext,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    if ctx.tenant_id.is_local() {
        return future.await;
    }
    let mut reservation = Reservation::acquire(ctx)?;
    tokio::pin!(future);
    loop {
        let deadline = tokio::time::Instant::from_std(
            reservation.started + Duration::from_millis(reservation.amount),
        );
        tokio::select! {
            biased;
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
