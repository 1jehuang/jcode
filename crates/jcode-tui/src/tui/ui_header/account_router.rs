//! Local credential inventory. Rendering never probes credentials or refreshes usage.
use super::*;
#[path = "account_router_inventory.rs"]
mod inventory;
#[path = "account_router_limits.rs"]
pub(in crate::tui) mod limits;
#[path = "openai_key_budget.rs"]
mod openai_key_budget;
use inventory::inventory_lines;
use inventory::load_inventory;
use inventory::remote_inventory_lines;
#[cfg(test)]
pub(crate) use inventory::set_test_logins;
#[cfg(test)]
use inventory::{inline_account_row, priority_row, remaining_bars};

use crate::auth::account_pool::{AccountPool, OAuthLogin, account_key};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static GENERATION: AtomicU64 = AtomicU64::new(0);
static CACHE: OnceLock<Mutex<InventoryCache>> = OnceLock::new();

pub(in crate::tui::ui) fn generation() -> u64 {
    if crate::tui::is_ssh_remote() {
        return 0;
    }
    let _ = cached_inventory();
    GENERATION.load(Ordering::Acquire)
}

<<<<<<< HEAD
#[derive(Clone, Default, PartialEq)]
=======
#[derive(Default, PartialEq, Eq, Clone)]
>>>>>>> 1d7ca4eaa4 (feat(provider): custom OpenAI-compatible provider enhancements)
struct Inventory {
    logins: Vec<OAuthLogin>,
    pool: AccountPool,
    expired: Vec<(&'static str, String)>,
    startup_limits: Vec<(&'static str, crate::usage::AccountUsageSnapshot)>,
    /// Antigravity quota pools from the persisted model catalog, read on the
    /// inventory worker so rendering never touches disk.
    antigravity: Option<AntigravityQuota>,
    openai_key: Option<openai_key_budget::Scope>,
    openai_remaining_usd: Option<f64>,
}

#[derive(Default, PartialEq, Eq, Clone, Debug)]
struct AntigravityQuota {
    email: Option<String>,
    /// (pool label, used per-mille, reset time) per quota pool.
    pools: Vec<(String, u16, Option<String>)>,
}

#[derive(Default)]
struct InventoryCache {
    inventory: Arc<Inventory>,
    updated: Option<Instant>,
    refreshing: bool,
    budget: openai_key_budget::Monitor,
    budget_cleared: bool,
}

impl InventoryCache {
    fn snapshot(&self) -> Arc<Inventory> {
        Arc::clone(&self.inventory)
    }

    fn replace_inventory(&mut self, mut inventory: Inventory) -> bool {
        if self.inventory.openai_key == inventory.openai_key {
            inventory.openai_remaining_usd = self.inventory.openai_remaining_usd;
        } else {
            // A different key or month must not inherit an in-flight lookup.
            self.budget_cleared |= self.inventory.openai_remaining_usd.is_some();
            self.budget = Default::default();
        }
        if *self.inventory == inventory {
            return false;
        }
        self.inventory = Arc::new(inventory);
        true
    }

    fn poll_budget(&mut self, scope: openai_key_budget::Scope) -> bool {
        let std::task::Poll::Ready(remaining) = self.budget.poll(scope) else {
            return false;
        };
        if self.inventory.openai_remaining_usd == remaining {
            return false;
        }
        Arc::make_mut(&mut self.inventory).openai_remaining_usd = remaining;
        true
    }
}

/// Only the live client polls. No admin calls from replay, SSH, or layout code.
pub(in crate::tui) fn poll_openai_key_budget(app: &dyn TuiState) -> bool {
    let Some(Ok(mut state)) = CACHE.get().map(Mutex::try_lock) else {
        return false;
    };
    if let Some(scope) = state.inventory.openai_key
        && !crate::tui::is_ssh_remote()
        && (state.inventory.pool.is_member("openai-api", false)
            || app.confirmed_serverless_account_key().as_deref() == Some("openai-api"))
        && state.poll_budget(scope)
    {
        GENERATION.fetch_add(1, Ordering::Release);
        return true;
    }
    std::mem::take(&mut state.budget_cleared)
}

#[cfg(test)]
static TEST_INVENTORY: Mutex<Option<Arc<Inventory>>> = Mutex::new(None);

/// Pin the header account inventory empty (no account rows) until the
/// returned guard drops. Render tests that compare frames against each
/// other use this so the background inventory refresh (which reads whatever
/// `JCODE_HOME` is ambient) cannot flip account rows between frames.
/// Callers must hold the shared render-state test lock before creating the
/// guard.
#[cfg(test)]
pub(crate) fn scoped_empty_inventory_for_tests() -> InventoryOverrideGuard {
    *TEST_INVENTORY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(Arc::new(Inventory::default()));
    InventoryOverrideGuard
}

#[cfg(test)]
pub(crate) struct InventoryOverrideGuard;

#[cfg(test)]
impl Drop for InventoryOverrideGuard {
    fn drop(&mut self) {
        *TEST_INVENTORY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

fn cached_inventory() -> Arc<Inventory> {
    #[cfg(test)]
    if let Some(inventory) = TEST_INVENTORY.lock().unwrap().clone() {
        return inventory;
    }
    static EMPTY: OnceLock<Arc<Inventory>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let Ok(mut state) = cache.try_lock() else {
        return Arc::clone(EMPTY.get_or_init(Default::default));
    };
    let inventory = state.snapshot();
    if !state.refreshing
        && state
            .updated
            .is_none_or(|when| when.elapsed() >= Duration::from_secs(2))
    {
        state.refreshing = true;
        // Never read auth files, migrate credentials, or probe on the render thread.
        let spawned = std::thread::Builder::new()
            .name("header-account-inventory".into())
            .spawn(move || {
                let inventory = load_inventory();
                if let Ok(mut state) = cache.lock() {
                    if state.replace_inventory(inventory) {
                        GENERATION.fetch_add(1, Ordering::Release);
                    }
                    state.updated = Some(Instant::now());
                    state.refreshing = false;
                }
            });
        if spawned.is_err() {
            state.refreshing = false;
        }
    }
    inventory
}

use crate::auth::account_store::masked_account_name as masked_identity;

/// A receipt identifies a route, not its present health or a local login.
pub(super) fn replay_row(label: String, selected: bool) -> Line<'static> {
    let mut row = detail(CredentialStatus::Unknown, label, selected);
    inventory::insert_location_glyph(&mut row, inventory::Location::ServerlessOnly);
    row.alignment(Alignment::Left)
}

pub(super) fn lines(
    auth: &AuthStatus,
    active: ActiveCredentialOverrides,
    provider_name: &str,
    selected_label: Option<&str>,
    serving_key: Option<&str>,
    budget: usize,
) -> Vec<Line<'static>> {
    #[cfg(test)]
    if let Some(inventory) = test_inventory_override() {
        return inventory_lines(auth, active, &inventory, provider_name, selected_label);
    }
    inventory_lines(
        auth,
        active,
        &cached_inventory(),
        provider_name,
        selected_label,
        serving_key,
        budget,
    )
}

/// Rows for a remote (SSH) daemon, built only from its credential-free
/// `AccountUsage` report. `None` until the daemon has answered.
pub(super) fn remote_lines(
    provider_name: &str,
    selected_label: Option<&str>,
    serving_key: Option<&str>,
    budget: usize,
) -> Option<Vec<Line<'static>>> {
    let (anthropic, openai) =
        crate::usage::remote_account_list().or_else(|| serving_key.map(|_| Default::default()))?;
    Some(remote_inventory_lines(
        &anthropic,
        &openai,
        provider_name,
        selected_label,
        serving_key,
        budget,
    ))
}

/// Render tests compare frames against each other, so the background inventory
/// refresh (which reads whatever `JCODE_HOME` is ambient and flips the account
/// rows between frames) must be pinned. This override freezes the inventory for
/// the guard's lifetime. Callers must hold the shared render-state test lock
/// before creating the guard.
#[cfg(test)]
fn test_inventory_override() -> Option<Inventory> {
    TEST_INVENTORY_OVERRIDE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[cfg(test)]
static TEST_INVENTORY_OVERRIDE: Mutex<Option<Inventory>> = Mutex::new(None);

/// Pin the header account inventory to the given value until the returned
/// guard drops.
#[cfg(test)]
fn scoped_inventory_override_for_tests(inventory: Option<Inventory>) -> InventoryOverrideGuard {
    *TEST_INVENTORY_OVERRIDE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = inventory;
    InventoryOverrideGuard
}

/// Pin the header account inventory empty (no account rows) until the
/// returned guard drops. Render tests that compare frames against each other
/// use this so the background inventory refresh (which reads whatever
/// `JCODE_HOME` is ambient) cannot flip account rows between frames.
#[cfg(test)]
pub(crate) fn scoped_empty_inventory_for_tests() -> InventoryOverrideGuard {
    scoped_inventory_override_for_tests(Some(Inventory::default()))
}

#[cfg(test)]
pub(crate) struct InventoryOverrideGuard;

#[cfg(test)]
impl Drop for InventoryOverrideGuard {
    fn drop(&mut self) {
        *TEST_INVENTORY_OVERRIDE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

// Quotas already use the daemon mirror for connected local clients. Resets must
// use the same source rather than an unrelated, process-local endpoint cache.
fn header_account_banked_resets(
    provider: crate::usage::MultiAccountProviderKind,
    label: &str,
) -> Option<crate::usage::AccountBankedResets> {
    if crate::usage::remote_account_usage_received() {
        crate::usage::remote_account_banked_resets(provider, label)
    } else {
        crate::usage::cached_account_banked_resets(provider, label)
    }
}

/// Warmer colors mean less time to spend a reset. Unknown expiry stays blue.
fn banked_expiry_color(expires_at: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> Color {
    let Some(expiry) = expires_at.and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
    else {
        return Color::Rgb(120, 190, 255);
    };
    let remaining = expiry.signed_duration_since(now);
    if remaining <= chrono::Duration::hours(24) {
        Color::Rgb(255, 100, 100)
    } else if remaining <= chrono::Duration::days(3) {
        Color::Rgb(255, 180, 80)
    } else if remaining <= chrono::Duration::days(7) {
        Color::Rgb(230, 210, 100)
    } else {
        Color::Rgb(100, 210, 130)
    }
}

/// Keep expiry separate so a narrow row can still show the claimable count.
fn append_banked_resets(row: &mut Line<'static>, banked: &crate::usage::AccountBankedResets) {
    if banked.available > 0 {
        let noun = if banked.available == 1 {
            "reset"
        } else {
            "resets"
        };
        let style = Style::default().fg(banked_expiry_color(
            banked.expires_at.as_deref(),
            chrono::Utc::now(),
        ));
        row.spans.push(Span::styled(
            format!(" · ↻ {} {noun}", banked.available),
            style,
        ));
        if let Some(at) = banked.expires_at.as_deref() {
            row.spans.push(Span::styled(
                format!(" · exp {}", crate::usage::format_reset_time(at)),
                style,
            ));
        }
    } else if let Some(at) = banked.next_available_at.as_deref() {
        row.spans.push(Span::styled(
            format!(" · ↻ in {}", crate::usage::format_reset_time(at)),
            Style::default().fg(dim_color()),
        ));
    }
}

/// Explain missing bars without exposing raw endpoint errors or implying zero usage.
fn usage_status_label(usage: Option<&crate::usage::AccountUsageSnapshot>) -> String {
    match usage {
        None => "limits pending".into(),
        Some(usage) => match usage.error.as_deref() {
            Some(error) if error.contains("429") => {
                match crate::usage::usage_error_retry_at(error).map(crate::usage::format_reset_time)
                {
                    Some(wait) if wait != "now" => format!("usage throttled, retry in {wait}"),
                    _ => "usage throttled, retrying soon".into(),
                }
            }
            Some(error) if error.contains("401") => "usage fetch needs login".into(),
            Some(_) => "usage fetch failed".into(),
            None => "limits not reported".into(),
        },
    }
}

#[cfg(test)]
fn remaining_bar(
    usage: &crate::usage::AccountUsageSnapshot,
    display_used: bool,
) -> Option<Line<'static>> {
    let rows = remaining_bars(usage, display_used);
    if rows.is_empty() {
        return None;
    }
    let mut spans: Vec<_> = rows
        .into_iter()
        .flat_map(inventory::Quota::into_spans)
        .collect();
    if usage.error.is_some() {
        spans.push(Span::styled(
            format!(" · {}", usage_status_label(Some(usage))),
            Style::default().fg(dim_color()),
        ));
    }
    Some(Line::from(spans))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialStatus {
    Available,
    Attention,
    Blocked,
    Unknown,
}

impl From<AuthState> for CredentialStatus {
    fn from(state: AuthState) -> Self {
        match state {
            AuthState::Available => Self::Available,
            AuthState::Expired => Self::Attention,
            AuthState::NotConfigured => Self::Unknown,
        }
    }
}

fn oauth_credential_status(
    expired: bool,
    usage: Option<&crate::usage::AccountUsageSnapshot>,
) -> CredentialStatus {
    if expired {
        return CredentialStatus::Attention;
    }
    let Some(usage) = usage else {
        return CredentialStatus::Unknown;
    };
    if let Some(error) = usage.error.as_deref() {
        // Only an explicit HTTP authentication rejection is conclusive. A
        // timeout, 403 quota-scope denial, or 429 usage-endpoint throttle is not.
        let unauthorized = error == "Usage authentication failed (401)"
            || ["Usage API error (401", "API error (401", "HTTP 401"]
                .iter()
                .filter_map(|prefix| error.strip_prefix(prefix))
                .any(|suffix| suffix.starts_with([' ', ')', ':']) || suffix.is_empty());
        return if unauthorized {
            CredentialStatus::Blocked
        } else {
            CredentialStatus::Unknown
        };
    }
    if usage.exhausted
        || [usage.five_hour_ratio, usage.seven_day_ratio]
            .into_iter()
            .flatten()
            .any(|ratio| ratio == 1.0)
    {
        return CredentialStatus::Blocked;
    }
    if [usage.five_hour_ratio, usage.seven_day_ratio]
        .into_iter()
        .flatten()
        .chain(
            usage
                .additional_windows
                .iter()
                .map(|window| window.usage_ratio),
        )
        .any(|ratio| ratio.is_finite() && (0.0..=1.0).contains(&ratio))
    {
        CredentialStatus::Available
    } else {
        CredentialStatus::Unknown
    }
}

fn detail(state: impl Into<CredentialStatus>, label: String, selected: bool) -> Line<'static> {
    let (dot, color) = match state.into() {
        CredentialStatus::Available => ("●", auth_dot_color(AuthState::Available)),
        CredentialStatus::Attention => ("◐", auth_dot_color(AuthState::Expired)),
        CredentialStatus::Blocked => ("●", rgb(255, 100, 100)),
        CredentialStatus::Unknown => ("○", auth_dot_color(AuthState::NotConfigured)),
    };
    Line::from(vec![
        Span::styled(
            if selected { "> " } else { "  " },
            Style::default().fg(auth_dot_color(AuthState::Available)),
        ),
        Span::styled(dot, Style::default().fg(color)),
        Span::styled(format!(" {label}"), Style::default().fg(dim_color())),
    ])
}

#[cfg(test)]
#[path = "account_router_tests.rs"]
mod tests;
