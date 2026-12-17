//! Local credential inventory. Rendering never probes credentials or refreshes usage.
use super::*;
#[path = "account_router_inventory.rs"]
mod inventory;
#[path = "account_router_limits.rs"]
pub(in crate::tui) mod limits;
#[path = "openai_key_budget.rs"]
mod openai_key_budget;
pub(super) use inventory::fit_account_row;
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

#[derive(Clone, Default, PartialEq)]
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
    let Some(mut state) = CACHE.get().and_then(|cache| cache.try_lock().ok()) else {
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

pub(super) fn lines(
    auth: &AuthStatus,
    active: ActiveCredentialOverrides,
    provider_name: &str,
    selected_label: Option<&str>,
    serving_key: Option<&str>,
) -> Vec<Line<'static>> {
    inventory_lines(
        auth,
        active,
        &cached_inventory(),
        provider_name,
        selected_label,
        serving_key,
    )
}

/// Rows for a remote (SSH) daemon, built only from its credential-free
/// `AccountUsage` report. `None` until the daemon has answered.
pub(super) fn remote_lines(
    provider_name: &str,
    selected_label: Option<&str>,
    serving_key: Option<&str>,
) -> Option<Vec<Line<'static>>> {
    let (anthropic, openai) =
        crate::usage::remote_account_list().or_else(|| serving_key.map(|_| Default::default()))?;
    Some(remote_inventory_lines(
        &anthropic,
        &openai,
        provider_name,
        selected_label,
        serving_key,
    ))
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

/// Compact banked-reset suffix: "2 resets" when claimable, otherwise when the
/// next one unlocks. Nothing is shown when no reset is known or upcoming.
fn banked_resets_span(banked: &crate::usage::AccountBankedResets) -> Option<Span<'static>> {
    if banked.available > 0 {
        let noun = if banked.available == 1 {
            "reset"
        } else {
            "resets"
        };
        let expiry = banked
            .expires_at
            .as_deref()
            .map(|at| format!(" · exp {}", crate::usage::format_reset_time(at)))
            .unwrap_or_default();
        return Some(Span::styled(
            format!("↻ {} {noun}{expiry}", banked.available),
            Style::default().fg(banked_expiry_color(
                banked.expires_at.as_deref(),
                chrono::Utc::now(),
            )),
        ));
    }
    let at = banked.next_available_at.as_deref()?;
    Some(Span::styled(
        format!("↻ in {}", crate::usage::format_reset_time(at)),
        Style::default().fg(dim_color()),
    ))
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
    let mut spans: Vec<_> = rows.into_iter().flat_map(|row| row.spans).collect();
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
mod tests {
    use super::*;
    use crate::auth::{ActiveCredential, ProviderAuth};

    fn text(lines: Vec<Line<'static>>) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn remote_rows_mask_email_and_show_quota() {
        let account = crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "work".into(),
            email: Some("jeremy@example.com".into()),
            exhausted: false,
            primary_label: Some("5-hour".into()),
            five_hour_ratio: Some(0.15),
            secondary_label: None,
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: None,
            resets_at: None,
            error: None,
        };
        let out = text(remote_inventory_lines(
            &[],
            &[account],
            "openai",
            Some("work"),
            None,
        ));
        assert!(out.contains("openai"), "{out}");
        assert!(out.contains("j***y@example.com"), "{out}");
        assert!(!out.contains("jeremy@"), "{out}");
        assert!(out.contains("85%"), "{out}");
    }

    #[test]
    fn inline_account_rows_prioritize_all_limits_at_80_cells() {
        let usage = crate::usage::AccountUsageSnapshot {
            label: "work".into(),
            email: Some("界界界@example.com".into()),
            exhausted: false,
            primary_label: Some("5-hour".into()),
            five_hour_ratio: Some(0.15),
            secondary_label: Some("7-day".into()),
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: Some(0.42),
            additional_windows: vec![crate::protocol::AccountUsageWindow {
                label: "Fable 7d".into(),
                usage_ratio: 0.73,
                resets_at: None,
            }],
            resets_at: None,
            error: None,
        };
        for display_used in [false, true] {
            let mut identity = detail(
                CredentialStatus::Available,
                "anthropic 界***界@example.com".into(),
                true,
            );
            identity
                .spans
                .push(Span::raw(" · ↻ 2 resets · exp tomorrow"));
            let row = inline_account_row(identity, remaining_bars(&usage, display_used));
            for budget in [79, 119, 239] {
                let fitted = fit_account_row(row.clone(), budget);
                assert!(fitted.width() <= budget);
                let rendered = text(vec![fitted]);
                for label in ["5h", "7d", "Fable 7d"] {
                    assert!(rendered.contains(label), "{rendered}");
                }
                for percent in if display_used {
                    ["15%", "42%", "73%"]
                } else {
                    ["85%", "58%", "27%"]
                } {
                    assert!(rendered.contains(percent), "{rendered}");
                }
            }
            let narrow = fit_account_row(row.clone(), 39);
            assert!(narrow.width() <= 39);
            assert!(text(vec![narrow]).contains('…'));
            assert!(text(vec![fit_account_row(row, 239)]).contains("2 resets"));
        }
    }

    #[test]
    fn account_headers_render_all_usage_windows_and_fit_unicode_widths() {
        let mut usage = crate::usage::AccountUsageSnapshot {
            label: "work".into(),
            email: Some("界界@example.com".into()),
            exhausted: false,
            primary_label: Some("session".into()),
            five_hour_ratio: Some(0.15),
            secondary_label: Some("7-day".into()),
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: Some(0.42),
            additional_windows: vec![
                crate::protocol::AccountUsageWindow {
                    label: "Fable 7d".into(),
                    usage_ratio: 0.73,
                    resets_at: None,
                },
                crate::protocol::AccountUsageWindow {
                    label: "Spark 界".into(),
                    usage_ratio: 0.91,
                    resets_at: None,
                },
                crate::protocol::AccountUsageWindow {
                    label: "future model / month".into(),
                    usage_ratio: 0.32,
                    resets_at: None,
                },
            ],
            resets_at: None,
            error: None,
        };
        for display_used in [false, true] {
            let rendered = text(vec![remaining_bar(&usage, display_used).unwrap()]);
            for label in [
                "session",
                "7d",
                "Fable 7d",
                "Spark 界",
                "future model / month",
            ] {
                assert!(rendered.contains(label), "{rendered}");
            }
            for percent in if display_used {
                [15, 42, 73, 91, 32]
            } else {
                [85, 58, 27, 9, 68]
            } {
                assert!(rendered.contains(&format!("{percent}%")), "{rendered}");
            }
        }
        for (anthropic, openai, provider) in [
            (vec![], vec![usage.clone()], "openai"),
            (vec![usage.clone()], vec![], "anthropic"),
        ] {
            let rows = remote_inventory_lines(&anthropic, &openai, provider, Some("work"), None);
            assert_eq!(
                rows.len(),
                1,
                "identity and all quotas share one logical row"
            );
            for width in [0u16, 1, 2, 8, 24, 40, 80, 120, 240] {
                let fitted = fit_header_lines(rows.clone(), width);
                assert_eq!(fitted.len(), rows.len());
                for result in &fitted {
                    assert!(result.width() <= usize::from(width.saturating_sub(1)));
                }
                if width >= 120 {
                    let rendered = text(fitted);
                    for label in [
                        "session",
                        "7d",
                        "Fable 7d",
                        "Spark 界",
                        "future model / month",
                    ] {
                        assert!(rendered.contains(label), "width={width}: {rendered}");
                    }
                }
            }
        }
        // One malformed window must not hide the valid windows that follow it.
        usage.five_hour_ratio = Some(f32::NAN);
        usage.seven_day_ratio = None;
        let rendered = text(vec![remaining_bar(&usage, false).unwrap()]);
        assert!(!rendered.contains("session"));
        assert!(rendered.contains("Fable 7d"));
        assert!(rendered.contains("future model / month"));
    }

    fn auth() -> AuthStatus {
        AuthStatus {
            anthropic: ProviderAuth {
                state: AuthState::Available,
                has_oauth: true,
                oauth_state: AuthState::Available,
                has_api_key: true,
            },
            openai: AuthState::Available,
            openai_has_oauth: true,
            openai_oauth_state: AuthState::Available,
            openai_has_api_key: true,
            openrouter: AuthState::Available,
            ..Default::default()
        }
    }

    fn login(provider: &'static str, label: &str, email: &str) -> OAuthLogin {
        OAuthLogin {
            provider,
            label: label.into(),
            email: Some(email.into()),
            active: true,
        }
    }

    fn snapshot_fixture() -> Inventory {
        Inventory {
            logins: vec![login("openai", "work", "alice@example.com")],
            pool: AccountPool {
                members: vec!["openai:work".into()],
                priorities: [("openai:work".into(), 1)].into_iter().collect(),
                ..Default::default()
            },
            expired: vec![("openai", "old".into())],
            startup_limits: Vec::new(),
            antigravity: None,
            openai_key: None,
            openai_remaining_usd: None,
        }
    }

    #[test]
    fn monthly_key_cap_is_only_on_the_local_openai_key_row() {
        let mut inventory = snapshot_fixture();
        inventory
            .pool
            .members
            .extend(["openai-api".into(), "anthropic-api".into()]);
        let render = |inventory: &Inventory| {
            inventory_lines(
                &auth(),
                ActiveCredentialOverrides::default(),
                inventory,
                "openai",
                None,
                Some("openai-api"),
            )
        };
        let before = render(&inventory);
        assert!(!text(before.clone()).contains("monthly cap"));
        inventory.openai_remaining_usd = Some(12.3456);
        let after = render(&inventory);
        assert_eq!(before.len(), after.len());
        for (old, new) in before.iter().zip(&after) {
            let line = text(vec![new.clone()]);
            if line.contains("openai") && line.contains("API key") {
                assert!(line.starts_with("> "), "{line}");
                assert!(line.ends_with("monthly cap: ~$12.35 left"), "{line}");
            } else {
                assert_eq!(new, old);
            }
        }
        assert_eq!(text(after.clone()).matches("monthly cap").count(), 1);
        for width in [0, 1, 20, 40, 60, 80, 120] {
            let fitted = fit_header_lines(after.clone(), width);
            assert_eq!(fitted.len(), after.len());
            assert!(
                fitted
                    .iter()
                    .all(|row| row.width() <= usize::from(width.saturating_sub(1)))
            );
        }
        inventory.openai_remaining_usd = Some(0.0);
        assert!(text(render(&inventory)).contains("monthly cap: ~$0.00 left"));
        let remote = remote_inventory_lines(&[], &[], "openai", None, Some("openai-api"));
        assert!(!text(remote).contains("monthly cap"));
    }

    #[test]
    fn antigravity_quota_groups_models_into_shared_pools() {
        let model = |id: &str, remaining: Option<u16>, reset: &str| {
            crate::provider::antigravity::CatalogModel {
                id: id.into(),
                display_name: None,
                reset_time: Some(reset.into()),
                tag_title: None,
                model_provider: None,
                max_tokens: None,
                max_output_tokens: None,
                recommended: false,
                available: true,
                remaining_fraction_milli: remaining,
            }
        };
        let pools = inventory::antigravity_quota_pools(&[
            model("claude-opus-5-5-high", Some(1000), "b"),
            model("gemini-4-neon-high", Some(984), "a"),
            model("gemini-3.8-flash-low", Some(984), "a"),
            model("gemini-4-argon-low", Some(500), "c"),
            model("tab_flash_lite_preview", Some(1000), "a"),
            model("gemini-4-carbon-disabled", None, "a"),
        ]);
        let labels: Vec<_> = pools.iter().map(|(l, u, _)| (l.as_str(), *u)).collect();
        assert_eq!(labels, [("Gemini", 16), ("Argon", 500), ("Claude", 0)]);
    }

    #[test]
    fn inventory_snapshots_share_storage_instead_of_deep_copying() {
        let mut cache = InventoryCache::default();
        assert!(cache.replace_inventory(snapshot_fixture()));
        let original = cache.snapshot();
        let mut legacy_copies = 0;
        for _ in 0..1_000 {
            let legacy = (*original).clone();
            legacy_copies += usize::from(legacy.logins.as_ptr() != original.logins.as_ptr());
            let shared = cache.snapshot();
            assert!(Arc::ptr_eq(&shared, &original));
            assert_eq!(shared.logins.as_ptr(), original.logins.as_ptr());
            assert_eq!(shared.pool.members.as_ptr(), original.pool.members.as_ptr());
            assert_eq!(shared.expired.as_ptr(), original.expired.as_ptr());
        }
        assert_eq!(legacy_copies, 1_000);
        eprintln!(
            "inventory login-vector copies across 1000 reads: legacy={legacy_copies}, shared=0"
        );
    }

    #[test]
    fn inventory_snapshot_publication_preserves_exact_invalidation() {
        let mut cache = InventoryCache::default();
        assert!(!cache.replace_inventory(Inventory::default()));
        assert!(cache.replace_inventory(snapshot_fixture()));
        let original = cache.snapshot();
        assert!(!cache.replace_inventory(snapshot_fixture()));
        assert!(Arc::ptr_eq(&original, &cache.snapshot()));

        for change in 0..3 {
            let mut changed = snapshot_fixture();
            match change {
                0 => changed.logins[0].active = false,
                1 => changed.pool.members.clear(),
                _ => changed.expired.clear(),
            }
            assert!(cache.replace_inventory(changed));
            assert!(!Arc::ptr_eq(&original, &cache.snapshot()));
            assert!(cache.replace_inventory(snapshot_fixture()));
        }
        // A published update cannot mutate a snapshot already held by a frame.
        assert!(*original == snapshot_fixture());
    }

    #[test]
    fn inventory_shared_snapshot_preserves_header_output() {
        let direct = snapshot_fixture();
        let mut cache = InventoryCache::default();
        assert!(cache.replace_inventory(snapshot_fixture()));
        let snapshot = cache.snapshot();
        let active = ActiveCredentialOverrides {
            openai: Some(ActiveCredential::OAuth),
            anthropic: Some(ActiveCredential::OAuth),
        };
        for provider in ["openai", "anthropic"] {
            for selected in [None, Some("work"), Some("other")] {
                let expected = inventory_lines(&auth(), active, &direct, provider, selected, None);
                let actual = inventory_lines(&auth(), active, &snapshot, provider, selected, None);
                assert_eq!(actual, expected);
                for width in [0, 1, 20, 40, 80, 120] {
                    assert_eq!(
                        fit_header_lines(actual.clone(), width),
                        fit_header_lines(expected.clone(), width)
                    );
                }
            }
        }
    }

    #[test]
    fn router_inventory_follows_pool_order_within_priority_without_promoting_active() {
        let inventory = Inventory {
            logins: vec![
                login("claude", "a", "alice@example.com"),
                login("openai", "a", "anna@example.com"),
                login("openai", "b", "bob@example.com"),
            ],
            pool: AccountPool {
                members: vec![
                    "openai:b".into(),
                    "claude:a".into(),
                    "openai-api".into(),
                    "openai:a".into(),
                ],
                excluded: vec![],
                priorities: [("openai-api".into(), 1)].into_iter().collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        let lines = inventory_lines(
            &auth(),
            ActiveCredentialOverrides {
                openai: Some(ActiveCredential::OAuth),
                anthropic: Some(ActiveCredential::OAuth),
            },
            &inventory,
            "openai",
            Some("a"),
            None,
        );
        let rendered = text(lines.clone());
        assert_eq!(lines.len(), 4, "{rendered}");
        assert!(text(vec![lines[0].clone()]).contains("b***b@example.com"));
        assert!(text(vec![lines[1].clone()]).contains("a***e@example.com"));
        assert!(text(vec![lines[2].clone()]).contains("API key"));
        assert!(text(vec![lines[3].clone()]).contains("a***a@example.com"));
        assert_eq!(lines[3].spans[1].content, "○");
        assert_eq!(lines[0].spans[1].content, "○");
        assert_eq!(rendered.matches('●').count(), 1);
        assert_eq!(lines[3].spans[0].content, "> ");
        assert_eq!(rendered.matches('>').count(), 1);
        for (index, line) in lines.iter().enumerate() {
            let state = if index == 2 {
                AuthState::Available
            } else {
                AuthState::NotConfigured
            };
            assert_eq!(line.spans[1].style.fg, Some(auth_dot_color(state)));
        }
        for word in [
            "active",
            "standby",
            "fallback",
            "manual",
            "alice@example.com",
            "bob@example.com",
            "anthropic-api",
        ] {
            assert!(!rendered.contains(word), "{rendered}");
        }
    }

    #[test]
    fn router_inventory_hides_excluded_and_manual_credentials_even_if_active() {
        let inventory = Inventory {
            logins: vec![
                login("openai", "excluded", "secret@example.com"),
                login("claude", "a", "alice@example.com"),
            ],
            pool: AccountPool {
                members: vec!["openrouter".into()],
                excluded: vec!["openai:excluded".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let rendered = text(inventory_lines(
            &auth(),
            ActiveCredentialOverrides {
                openai: Some(ActiveCredential::ApiKey),
                anthropic: None,
            },
            &inventory,
            "openai",
            Some("excluded"),
            None,
        ));
        assert!(rendered.contains("openrouter"));
        assert!(rendered.contains("API key"));
        assert!(rendered.contains("a***e@example.com"));
        assert!(!rendered.contains("openai"));
        assert!(!rendered.contains("s***t@example.com"));
        assert_eq!(rendered.matches("API key").count(), 1);
    }

    #[test]
    fn router_inventory_default_subscriptions_and_expiry_are_account_scoped() {
        let mut status = auth();
        status.openai_oauth_state = AuthState::Expired;
        let inventory = Inventory {
            logins: vec![
                login("openai", "old", "old@example.com"),
                login("openai", "bound", "new@example.com"),
            ],
            expired: vec![("openai", "old".into())],
            ..Default::default()
        };
        let lines = inventory_lines(
            &status,
            ActiveCredentialOverrides {
                openai: Some(ActiveCredential::OAuth),
                anthropic: None,
            },
            &inventory,
            "openai",
            Some("bound"),
            None,
        );
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[1].content, "◐");
        assert_eq!(
            lines[0].spans[1].style.fg,
            Some(auth_dot_color(AuthState::Expired))
        );
        assert_eq!(lines[0].spans[0].content, "  ");
        assert_eq!(lines[1].spans[0].content, "> ");
        assert_eq!(lines[1].spans[1].content, "○");
        assert_eq!(
            lines[1].spans[1].style.fg,
            Some(auth_dot_color(AuthState::NotConfigured))
        );
        assert!(!text(lines).contains("API key"));
    }

    #[test]
    fn router_inventory_selection_is_independent_of_status() {
        for state in [
            AuthState::Available,
            AuthState::Expired,
            AuthState::NotConfigured,
        ] {
            for selected in [false, true] {
                let row = detail(state, "credential".into(), selected);
                assert_eq!(row.spans[0].content, if selected { "> " } else { "  " });
                assert_eq!(row.spans[1].content, auth_dot_char(state));
                assert_eq!(row.spans[1].style.fg, Some(auth_dot_color(state)));
                assert_eq!(row.width(), 14);
            }
        }
    }

    #[test]
    fn router_priorities_only_dim_original_identity_colors_and_fit_narrow_headers() {
        let usage = crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "one".into(),
            email: None,
            exhausted: false,
            primary_label: Some("5h".into()),
            five_hour_ratio: Some(0.48),
            secondary_label: None,
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: None,
            resets_at: None,
            error: None,
        };
        for selected in [false, true] {
            let mut row = detail(
                AuthState::Available,
                "openai 界界@example.com".into(),
                selected,
            );
            row.spans
                .extend(remaining_bar(&usage, false).unwrap().spans);
            let high = priority_row(row.clone(), 20, &[20, 30, 90]);
            let low = priority_row(row.clone(), 90, &[20, 30, 90]);
            assert_eq!(low.spans[2].content, row.spans[2].content);
            assert_eq!(high.spans[2].style.fg, row.spans[2].style.fg);
            assert_eq!(low.spans[..2], row.spans[..2]);
            assert_eq!(low.spans[3..], row.spans[3..]);
            assert_ne!(high.spans[2].style.fg, low.spans[2].style.fg);
            assert_eq!(
                high.spans[2].style.fg,
                priority_row(row.clone(), 0, &[0, 1, 2]).spans[2].style.fg
            );
            assert_eq!(
                high.spans[2].style.fg,
                priority_row(row.clone(), 90, &[90]).spans[2].style.fg
            );
            for width in [0, 1, 4, 12, 24, 40, 80] {
                let fitted = fit_header_lines(vec![low.clone()], width);
                assert!(fitted[0].width() <= usize::from(width.saturating_sub(1)));
            }
        }
    }

    #[test]
    fn router_inventory_usability_requires_account_scoped_evidence() {
        let mut usage = crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "one".into(),
            email: None,
            exhausted: false,
            primary_label: Some("5h".into()),
            five_hour_ratio: Some(0.48),
            secondary_label: None,
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: None,
            resets_at: None,
            error: None,
        };
        assert_eq!(
            oauth_credential_status(false, None),
            CredentialStatus::Unknown
        );
        assert_eq!(
            oauth_credential_status(true, None),
            CredentialStatus::Attention
        );
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Available
        );
        usage.exhausted = true;
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Blocked
        );
        usage.exhausted = false;
        usage.five_hour_ratio = Some(1.0);
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Blocked
        );
        usage.five_hour_ratio = Some(0.48);
        usage.seven_day_ratio = Some(1.0);
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Blocked
        );
        usage.seven_day_ratio = None;
        for error in [
            "Usage API error (401 Unauthorized): invalid token",
            "API error (401 Unauthorized)",
            "HTTP 401",
        ] {
            usage.error = Some(error.into());
            assert_eq!(
                oauth_credential_status(false, Some(&usage)),
                CredentialStatus::Blocked,
                "{error}"
            );
        }
        // Probe failures cannot make old quota values look authoritative.
        usage.exhausted = true;
        for error in [
            "timeout",
            "API error (403 Forbidden)",
            "API error (429 Too Many Requests)",
            "API error (500): body mentions 401 Unauthorized",
            "HTTP 4010",
        ] {
            usage.error = Some(error.into());
            assert_eq!(
                oauth_credential_status(false, Some(&usage)),
                CredentialStatus::Unknown,
                "{error}"
            );
        }
        usage.error = None;
        usage.exhausted = false;
        for ratio in [None, Some(f32::NAN), Some(-0.1), Some(1.1)] {
            usage.five_hour_ratio = ratio;
            assert_eq!(
                oauth_credential_status(false, Some(&usage)),
                CredentialStatus::Unknown
            );
        }
        for (status, dot, color) in [
            (
                CredentialStatus::Available,
                "●",
                auth_dot_color(AuthState::Available),
            ),
            (
                CredentialStatus::Attention,
                "◐",
                auth_dot_color(AuthState::Expired),
            ),
            (CredentialStatus::Blocked, "●", rgb(255, 100, 100)),
            (
                CredentialStatus::Unknown,
                "○",
                auth_dot_color(AuthState::NotConfigured),
            ),
        ] {
            for selected in [false, true] {
                let row = detail(status, "credential".into(), selected);
                assert_eq!(row.spans[0].content, if selected { "> " } else { "  " });
                assert_eq!(row.spans[1].content, dot);
                assert_eq!(row.spans[1].style.fg, Some(color));
                assert_eq!(row.width(), 14);
            }
        }
    }

    #[test]
    fn router_inventory_empty_and_unknown_identities_remain_private() {
        assert_eq!(masked_identity(None), "Email unavailable");
        assert_eq!(
            masked_identity(Some("secret-not-an-email")),
            "Email unavailable"
        );
        assert_eq!(masked_identity(Some("a@bad\ndomain")), "Email unavailable");
        assert_eq!(masked_identity(Some("éx@example.com")), "é*@example.com");
        let rendered = text(inventory_lines(
            &AuthStatus::default(),
            ActiveCredentialOverrides::default(),
            &Inventory::default(),
            "",
            None,
            None,
        ));
        assert!(rendered.contains("No auto-routing accounts"));
        assert!(rendered.contains("/login"));
    }

    #[test]
    fn router_inventory_missing_usage_has_explicit_safe_status() {
        assert_eq!(usage_status_label(None), "limits pending");
        let mut usage = crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "test".into(),
            email: None,
            exhausted: false,
            primary_label: None,
            five_hour_ratio: None,
            secondary_label: None,
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: None,
            resets_at: None,
            error: None,
        };
        assert_eq!(usage_status_label(Some(&usage)), "limits not reported");
        for (error, expected) in [
            (
                "Usage temporarily rate limited (429)",
                "usage throttled, retrying soon",
            ),
            (
                "Couldn't fetch usage (429: lookup throttled)",
                "usage throttled, retrying soon",
            ),
            (
                "Usage authentication failed (401)",
                "usage fetch needs login",
            ),
            ("secret transport diagnostic", "usage fetch failed"),
        ] {
            usage.error = Some(error.into());
            assert_eq!(usage_status_label(Some(&usage)), expected);
            assert!(remaining_bar(&usage, false).is_none());
        }
        usage.error = Some("Usage authentication failed (401)".into());
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Blocked
        );
    }

    #[test]
    fn banked_expiry_colors_cover_boundaries_and_unknown() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-06T08:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        for (hours, expected) in [
            (-1, Color::Rgb(255, 100, 100)),
            (24, Color::Rgb(255, 100, 100)),
            (25, Color::Rgb(255, 180, 80)),
            (72, Color::Rgb(255, 180, 80)),
            (73, Color::Rgb(230, 210, 100)),
            (168, Color::Rgb(230, 210, 100)),
            (169, Color::Rgb(100, 210, 130)),
        ] {
            let expiry = (now + chrono::Duration::hours(hours)).to_rfc3339();
            assert_eq!(banked_expiry_color(Some(&expiry), now), expected);
        }
        for expiry in [None, Some("invalid")] {
            assert_eq!(banked_expiry_color(expiry, now), Color::Rgb(120, 190, 255));
        }
    }

    #[test]
    fn banked_resets_suffix_shows_count_or_next_unlock() {
        let ready = crate::usage::AccountBankedResets {
            available: 2,
            next_available_at: None,
            expires_at: None,
        };
        assert_eq!(banked_resets_span(&ready).unwrap().content, "↻ 2 resets");
        let expiring = crate::usage::AccountBankedResets {
            available: 1,
            next_available_at: None,
            expires_at: Some("2099-01-01T00:00:00Z".into()),
        };
        assert!(
            banked_resets_span(&expiring)
                .unwrap()
                .content
                .starts_with("↻ 1 reset · exp ")
        );
        let spent = crate::usage::AccountBankedResets {
            available: 0,
            next_available_at: Some("2099-01-01T00:00:00Z".into()),
            expires_at: None,
        };
        assert!(
            banked_resets_span(&spent)
                .unwrap()
                .content
                .starts_with("↻ in ")
        );
        let none = crate::usage::AccountBankedResets {
            available: 0,
            next_available_at: None,
            expires_at: None,
        };
        assert!(banked_resets_span(&none).is_none());
    }

    #[test]
    fn router_inventory_weekly_only_usage_shows_reported_window() {
        let mut usage = crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "weekly-only".into(),
            email: None,
            exhausted: false,
            primary_label: None,
            five_hour_ratio: None,
            secondary_label: Some("7-day window".into()),
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: Some(0.0),
            resets_at: None,
            error: None,
        };
        let bar = remaining_bar(&usage, false).unwrap();
        assert_eq!(bar.spans[0].content, "7d ");
        assert!(text(vec![bar]).contains("100% left"));
        usage.seven_day_ratio = Some(1.0);
        assert!(text(vec![remaining_bar(&usage, false).unwrap()]).contains("0% left"));
        for ratio in [None, Some(f32::NAN), Some(-0.1), Some(1.1)] {
            usage.seven_day_ratio = ratio;
            assert!(remaining_bar(&usage, false).is_none());
        }
        usage.seven_day_ratio = Some(0.0);
        usage.error = Some("Usage unavailable".into());
        let stale = text(vec![remaining_bar(&usage, false).unwrap()]);
        assert!(stale.contains("100% left"));
        assert!(stale.contains("7d stale"));
        assert!(stale.contains("usage fetch failed"));
    }

    #[test]
    fn router_inventory_remaining_bar_rejects_unknown_and_invalid_usage() {
        let mut usage = crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "one".into(),
            email: None,
            exhausted: false,
            primary_label: Some("5h".into()),
            five_hour_ratio: Some(0.48),
            secondary_label: None,
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: None,
            resets_at: None,
            error: None,
        };
        let bar = remaining_bar(&usage, false).unwrap();
        assert!(text(vec![bar.clone()]).contains("52% left"));
        assert!(text(vec![bar.clone()]).contains('▰'));
        assert!(text(vec![bar.clone()]).contains('▱'));
        assert!(!text(vec![bar.clone()]).contains('['));
        assert_eq!(bar.spans[0].content, "5h ");
        let shared = crate::tui::info_widget::render_usage_limit_bar("5h", 48, 52, None, 22, false);
        assert_eq!(bar.spans[1..], shared.spans[1..]);
        assert!(text(vec![remaining_bar(&usage, true).unwrap()]).contains("48% used"));
        for ratio in [None, Some(f32::NAN), Some(-0.1), Some(1.1)] {
            usage.five_hour_ratio = ratio;
            assert!(remaining_bar(&usage, false).is_none());
        }
        usage.five_hour_ratio = Some(0.0);
        usage.error = Some("HTTP 429".into());
        let stale = text(vec![remaining_bar(&usage, false).unwrap()]);
        assert!(stale.contains("100% left"));
        assert!(stale.contains("5h stale"));
        assert!(stale.contains("usage throttled, retrying soon"));
        usage.error = Some("HTTP 429 (retry at 2099-01-01T00:00:00Z)".into());
        let stale = text(vec![remaining_bar(&usage, false).unwrap()]);
        assert!(stale.contains("usage throttled, retry in "), "{stale}");
        usage.error = Some("HTTP 429".into());
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Unknown
        );
    }
}
