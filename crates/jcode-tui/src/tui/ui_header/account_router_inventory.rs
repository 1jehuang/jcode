//! Account inventory and width-constrained rows.

use super::*;
use chrono::{DateTime, Local};

/// Use the client's clock, including for remote accounts. A weekday alone is
/// ambiguous when a weekly limit resets on the same weekday next week.
pub(super) fn reset_time(at: &str, now: DateTime<Local>) -> Option<String> {
    let reset = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Local);
    if reset <= now {
        return None;
    }
    let format = match (reset.date_naive() - now.date_naive()).num_days() {
        0 => "%H:%M",
        1..=6 => "%a %H:%M",
        _ => "%b %-d %H:%M",
    };
    Some(reset.format(format).to_string())
}

pub(super) struct Quota {
    bar: Line<'static>,
    used_pct: u8,
    display_used: bool,
    reset: Option<Span<'static>>,
}

impl Quota {
    fn new(label: &str, used_pct: u8, resets_at: Option<&str>, display_used: bool) -> Self {
        let mut bar = crate::tui::info_widget::render_usage_limit_bar(
            label,
            used_pct,
            100 - used_pct,
            None,
            22,
            display_used,
        );
        // Inline quotas do not need the info widget's fixed-width label column.
        bar.spans[0].content = format!("{label} ").into();
        let reset = resets_at
            .and_then(|at| reset_time(at, Local::now()))
            .map(|time| {
                if used_pct == 100 {
                    Span::styled(format!(" resets {time}"), bar.spans[3].style)
                } else {
                    Span::styled(format!(" ↻ {time}"), bar.spans[0].style)
                }
            });
        Self {
            bar,
            used_pct,
            display_used,
            reset,
        }
    }

    fn shrink_bar(&mut self) {
        self.bar.spans.truncate(1);
        self.bar
            .spans
            .extend(crate::tui::info_widget::render_inline_limit_bar(
                100 - self.used_pct,
                3,
                self.display_used,
            ));
    }

    fn fit_reset(&mut self, spare: &mut usize) {
        self.reset = self.reset.take().filter(|reset| reserve(spare, reset));
    }

    pub(super) fn into_spans(self) -> impl Iterator<Item = Span<'static>> {
        self.bar.spans.into_iter().chain(self.reset)
    }
}

fn reserve(spare: &mut usize, span: &Span<'_>) -> bool {
    let Some(remaining) = spare.checked_sub(span.width()) else {
        return false;
    };
    *spare = remaining;
    true
}

pub(super) fn priority_row(mut row: Line<'static>, priority: u32, tiers: &[u32]) -> Line<'static> {
    let rank = tiers.binary_search(&priority).unwrap_or(0);
    let dimming = if tiers.len() < 2 {
        0
    } else {
        rank * 40 / (tiers.len() - 1)
    };
    // Only decorate the identity span. Arrows, status dots and the info widget's
    // usage-limit bars retain their established glyphs and colors.
    if let Some(identity) = row.spans.get_mut(2)
        && dimming > 0
        && let Some(base) = identity.style.fg
    {
        let (r, g, b) = match base {
            Color::Rgb(r, g, b) => (r, g, b),
            Color::Indexed(index) => jcode_tui_style::indexed_to_rgb(index),
            _ => return row,
        };
        let scale = |value: u8| (usize::from(value) * (100 - dimming) / 100) as u8;
        identity.style = identity.style.fg(Color::Rgb(scale(r), scale(g), scale(b)));
    }
    row
}

pub(super) fn inventory_lines(
    auth: &AuthStatus,
    active: ActiveCredentialOverrides,
    inventory: &Inventory,
    provider_name: &str,
    selected_label: Option<&str>,
    serving_key: Option<&str>,
    budget: usize,
) -> Vec<Line<'static>> {
    use crate::auth::{ActiveCredential, resolve_dual_credential_auth};
    use jcode_provider_core::ActiveProvider;
    let mut entries = Vec::new();
    let mut quota_rows = std::collections::BTreeMap::new();
    let runtime = jcode_env::var("JCODE_RUNTIME_PROVIDER").ok();
    let current_provider = jcode_provider_core::parse_provider_hint(provider_name);
    // Preserve the stored login order for defaulted members. Explicit pool
    // positions below take precedence across providers, including API keys.
    for account in &inventory.logins {
        let (name, provider, oauth_state, usage_provider) = if account.provider == "claude" {
            (
                "anthropic",
                ActiveProvider::Claude,
                auth.anthropic.oauth_state,
                crate::usage::MultiAccountProviderKind::Anthropic,
            )
        } else {
            (
                "openai",
                ActiveProvider::OpenAI,
                auth.openai_oauth_state,
                crate::usage::MultiAccountProviderKind::OpenAI,
            )
        };
        let resolved = resolve_dual_credential_auth(provider, auth, runtime.as_deref());
        let credential = active.get(provider).or(resolved.map(|r| r.active));
        let bound = (current_provider == Some(provider))
            .then_some(selected_label)
            .flatten();
        let selected = bound.map_or(account.active, |label| account.label == label);
        let expired = inventory
            .expired
            .iter()
            .any(|(p, label)| *p == account.provider && label == &account.label)
            || (selected && bound.is_none() && oauth_state == AuthState::Expired);
        let key = account_key(account.provider, Some(&account.label));
        let is_current = serving_key.map_or(
            current_provider == Some(provider)
                && selected
                && credential == Some(ActiveCredential::OAuth),
            |serving| serving == key,
        );
        let usage =
            crate::usage::cached_account_usage_status_snapshot(usage_provider, &account.label);
        let display_usage = usage
            .as_ref()
            .or_else(|| inventory.pending_limits(account.provider, &account.label));
        // An expired login cannot serve (and is not uploaded to serverless),
        // so old cached quota bars would wrongly suggest it is usable.
        let quotas = match display_usage {
            _ if expired => Vec::new(),
            Some(usage) => {
                remaining_bars(usage, crate::config::config().display.usage_display_used())
            }
            // Accounts without cached usage have no quota rows yet.
            None => Vec::new(),
        };
        let mut row = oauth_row(
            expired,
            usage.as_ref(),
            format!("{name:<9} {}", masked_identity(account.email.as_deref())),
            is_current,
            serving_key.is_some(),
        );
        if expired {
            row.spans
                .push(Span::styled(" · ", Style::default().fg(dim_color())));
            row.spans.push(Span::styled(
                format!("login expired, /login {}", account.provider),
                Style::default().fg(auth_dot_color(AuthState::Expired)),
            ));
        } else if usage.is_none() && !quotas.is_empty() {
            row.spans
                .push(Span::styled(" · cached", Style::default().fg(dim_color())));
        } else if quotas.is_empty() || usage.as_ref().is_some_and(|usage| usage.error.is_some()) {
            row.spans.push(Span::styled(
                format!(" · {}", usage_status_label(usage.as_ref())),
                Style::default().fg(dim_color()),
            ));
        }
        if let Some(banked) = header_account_banked_resets(usage_provider, &account.label) {
            append_banked_resets(&mut row, &banked);
        }
        quota_rows.insert(key.clone(), quotas);
        entries.push((key, true, row));
    }
    for (name, key, provider) in [
        ("anthropic", "anthropic-api", ActiveProvider::Claude),
        ("openai", "openai-api", ActiveProvider::OpenAI),
    ] {
        if let Some(resolved) = resolve_dual_credential_auth(provider, auth, runtime.as_deref())
            && resolved.has_api_key
        {
            let credential = active.get(provider).unwrap_or(resolved.active);
            let is_current = serving_key.map_or(
                current_provider == Some(provider) && credential == ActiveCredential::ApiKey,
                |serving| serving == key,
            );
            let mut row = detail(
                AuthState::Available,
                format!("{name:<9} API key"),
                is_current,
            );
            if provider == ActiveProvider::OpenAI
                && let Some(remaining) = inventory.openai_remaining_usd
            {
                row.spans.push(Span::styled(
                    format!(" · monthly cap: ~${remaining:.2} left"),
                    Style::default().fg(dim_color()),
                ));
            }
            entries.push((key.into(), false, row));
        }
    }
    for (name, key, state, api_key) in [
        ("jcode", "jcode", auth.jcode, false),
        ("azure", "azure", auth.azure, true),
        ("bedrock", "bedrock", auth.bedrock, true),
        ("grok build", "grok-build", auth.grok_build, true),
        (
            "OpenAI-compatible profiles",
            "openai-compatible",
            auth.openai_compatible_any,
            true,
        ),
        ("openrouter", "openrouter", auth.openrouter, true),
        ("cursor", "cursor", auth.cursor, false),
        ("copilot", "copilot", auth.copilot, false),
        // Code Assist OAuth only serves paid Cloud projects now; personal
        // Google accounts route through the Antigravity row instead.
        (
            "gemini",
            "gemini",
            if jcode_env::var_os("GOOGLE_CLOUD_PROJECT").is_some() {
                auth.gemini
            } else {
                AuthState::NotConfigured
            },
            false,
        ),
    ] {
        if state != AuthState::NotConfigured {
            let is_current = current_provider.is_some()
                && current_provider == jcode_provider_core::parse_provider_hint(key);
            let label = if api_key {
                format!("{name:<9} API key")
            } else {
                name.into()
            };
            entries.push((
                key.into(),
                crate::auth::account_pool::default_member(key, api_key),
                detail(state, label, is_current),
            ));
        }
    }
    if auth.antigravity != AuthState::NotConfigured {
        let key = "antigravity";
        let is_current = current_provider.is_some()
            && current_provider == jcode_provider_core::parse_provider_hint(key);
        let quota = match inventory.antigravity.as_ref() {
            Some(quota) => quota.clone(),
            None => AntigravityQuota::default(),
        };
        let mut row = detail(
            auth.antigravity,
            format!(
                "{:<9} {}",
                "google",
                masked_identity(quota.email.as_deref())
            ),
            is_current,
        );
        if quota.pools.is_empty() {
            row.spans
                .push(Span::styled(" · ", Style::default().fg(dim_color())));
            row.spans.push(Span::styled(
                "quota unknown",
                Style::default().fg(dim_color()),
            ));
        }
        let display_used = crate::config::config().display.usage_display_used();
        let quotas = quota
            .pools
            .iter()
            .map(|(label, used_milli, reset)| {
                let used_pct = ((*used_milli as u32 + 5) / 10).min(100) as u8;
                Quota::new(label, used_pct, reset.as_deref(), display_used)
            })
            .collect::<Vec<_>>();
        quota_rows.insert(key.to_string(), quotas);
        entries.push((
            key.into(),
            crate::auth::account_pool::default_member(key, false),
            row,
        ));
    }
    let keys: Vec<_> = entries
        .iter()
        .map(|(key, default, _)| (key.clone(), *default))
        .collect();
    let (mut ordered, others) = inventory.pool.partition(&keys);
    // Showing a serving credential does not enroll it in automatic routing.
    if let Some(key) = serving_key.filter(|key| others.contains(key)) {
        ordered.push(key);
    }
    let mut tiers: Vec<_> = ordered
        .iter()
        .map(|key| inventory.pool.priority(key))
        .collect();
    tiers.sort_unstable();
    tiers.dedup();
    let vault = serverless_vault_keys();
    let mut lines: Vec<_> = ordered
        .into_iter()
        .filter_map(|key| {
            entries
                .iter()
                .find(|(candidate, _, _)| candidate == key)
                .map(|(_, _, line)| {
                    let mut line = line.clone();
                    if let Some(vault) = vault.as_ref() {
                        let location = if serving_key == Some(key) || vault.iter().any(|k| k == key)
                        {
                            Location::Both
                        } else {
                            Location::LocalOnly
                        };
                        insert_location_glyph(&mut line, location);
                    }
                    let row = priority_row(line, inventory.pool.priority(key), &tiers);
                    match quota_rows.remove(key) {
                        Some(quotas) => inline_account_row(row, quotas, budget),
                        None => row,
                    }
                })
        })
        .collect();
    // The successful inference outranks a missing or stale vault inventory.
    if let Some(key) = serving_key.filter(|key| !entries.iter().any(|(local, _, _)| local == key)) {
        lines.push(hosted_only_row(key));
    }
    if let Some(vault) = vault.as_ref() {
        for key in vault {
            if serving_key == Some(key.as_str())
                || entries.iter().any(|(candidate, _, _)| candidate == key)
            {
                continue;
            }
            let mut line = detail(AuthState::Available, vault_key_label(key), false);
            insert_location_glyph(&mut line, Location::ServerlessOnly);
            lines.push(line);
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No auto-routing accounts · /login to add credential",
            Style::default().fg(dim_color()),
        )));
    }
    if jcode_env::var(crate::serverless_client::SERVERLESS_GRANT_ENV)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        let host = jcode_env::var(crate::serverless_client::SERVERLESS_URL_ENV)
            .unwrap_or_else(|_| crate::serverless_client::DEFAULT_SERVERLESS_URL.to_string());
        let host = host
            .strip_prefix("https://")
            .or_else(|| host.strip_prefix("http://"))
            .unwrap_or(&host)
            .to_string();
        lines.insert(
            0,
            Line::from(Span::styled(
                format!("serverless {host}"),
                Style::default().fg(dim_color()),
            )),
        );
    }
    lines
}

/// Fit while we still know which window owns each time. Never trade another
/// window's label or percentage for a reset, or show half a timestamp.
pub(super) fn inline_account_row(
    mut row: Line<'static>,
    mut quotas: Vec<Quota>,
    budget: usize,
) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;
    if quotas.is_empty() {
        return row;
    }
    let mut suffix = row.spans.split_off(3);
    let provider = row.spans[2].content.split_whitespace().next().unwrap_or("");
    let min_identity = row.width() - row.spans[2].width() + 1 + provider.width();
    let mut separator = "  ";
    let bars_width = |quotas: &[Quota], gap: &str| {
        quotas
            .iter()
            .map(|q| gap.width() + q.bar.width())
            .sum::<usize>()
    };
    let exhausted_width: usize = quotas
        .iter()
        .filter(|q| q.used_pct == 100)
        .filter_map(|q| q.reset.as_ref())
        .map(Span::width)
        .sum();
    // Shorten the bars before dropping the first useful time or banked count.
    let preferred = if exhausted_width > 0 {
        exhausted_width + suffix.first().map_or(0, Span::width)
    } else {
        quotas
            .iter()
            .find_map(|q| q.reset.as_ref())
            .map_or(0, Span::width)
    };
    let mut width = bars_width(&quotas, separator);
    if min_identity + width > budget || (preferred > 0 && row.width() + width + preferred > budget)
    {
        for quota in &mut quotas {
            quota.shrink_bar();
        }
        width = bars_width(&quotas, separator);
    }
    if min_identity + width + exhausted_width > budget {
        separator = " ";
        for (index, quota) in quotas.iter_mut().enumerate() {
            let spans = &mut quota.bar.spans;
            spans[1].content = "".into();
            spans[2].content = "".into();
            // One explicit convention applies to the whole compact row.
            if index > 0 {
                let percent = spans[3].content.split_whitespace().next().unwrap_or("");
                spans[3].content = percent.to_owned().into();
            }
        }
        width = bars_width(&quotas, separator);
    }

    // An exhausted window can shorten the masked email. Other times use
    // spare space only, after status and banked-reset details.
    let mut spare = budget.saturating_sub(min_identity + width);
    for quota in quotas.iter_mut().filter(|q| q.used_pct == 100) {
        quota.fit_reset(&mut spare);
        width += quota.reset.as_ref().map_or(0, Span::width);
    }
    if row.width() + width > budget {
        let identity_budget = budget.saturating_sub(width + row.width() - row.spans[2].width());
        let identity = &mut row.spans[2];
        identity.content = jcode_tui_render::truncate_line_with_ellipsis_to_width(
            &Line::from(identity.clone()),
            identity_budget,
        )
        .to_string()
        .into();
    }
    spare = budget.saturating_sub(row.width() + width);
    let keep = suffix
        .iter()
        .take_while(|span| reserve(&mut spare, span))
        .count();
    suffix.truncate(keep);
    for mut quota in quotas {
        if quota.used_pct < 100 {
            quota.fit_reset(&mut spare);
        }
        row.spans
            .push(Span::styled(separator, Style::default().fg(dim_color())));
        row.spans.extend(quota.into_spans());
    }
    row.spans.extend(suffix);
    row
}

/// Test-only fixture: render the router from these `(provider, label, email)`
/// logins, in priority order, instead of the saved auth files.
#[cfg(test)]
pub(crate) fn set_test_logins(logins: &[(&'static str, &str, &str)]) {
    if logins.is_empty() {
        *TEST_INVENTORY.lock().unwrap() = None;
        return;
    }
    let mut inventory = Inventory {
        logins: logins
            .iter()
            .map(|(provider, label, email)| OAuthLogin {
                provider,
                label: (*label).into(),
                email: Some((*email).into()),
                active: true,
            })
            .collect(),
        pool: AccountPool {
            members: logins
                .iter()
                .map(|(provider, label, _)| account_key(provider, Some(label)))
                .collect(),
            priorities: logins
                .iter()
                .zip(1..)
                .map(|((provider, label, _), priority)| {
                    (account_key(provider, Some(label)), priority)
                })
                .collect(),
            ..Default::default()
        },
        ..Default::default()
    };
    inventory.startup_limits = limits::load(&inventory.logins);
    *TEST_INVENTORY.lock().unwrap() = Some(Arc::new(inventory));
}

pub(super) fn load_inventory() -> Inventory {
    // Local auth files only. Retain metadata, never access/refresh tokens.
    let now = chrono::Utc::now().timestamp_millis();
    let mut expired = Vec::new();
    let claude_accounts = match crate::auth::claude::list_accounts() {
        Ok(accounts) => accounts,
        Err(error) => {
            crate::logging::debug(&format!(
                "Header Claude account inventory unavailable: {error}"
            ));
            Vec::new()
        }
    };
    for account in claude_accounts {
        if account.expires <= now {
            expired.push(("claude", account.label));
        }
    }
    let codex_accounts = match crate::auth::codex::list_accounts() {
        Ok(accounts) => accounts,
        Err(error) => {
            crate::logging::debug(&format!(
                "Header Codex account inventory unavailable: {error}"
            ));
            Vec::new()
        }
    };
    for account in codex_accounts {
        if account.expires_at.is_some_and(|expires| expires <= now) {
            expired.push(("openai", account.label));
        }
    }
    let logins = crate::auth::account_pool::oauth_logins();
    let mut pool = AccountPool::load();
    let keys: std::collections::BTreeSet<_> = logins
        .iter()
        .map(|login| account_key(login.provider, Some(&login.label)))
        .chain(
            crate::provider_catalog::login_providers()
                .iter()
                .map(|provider| provider.id.to_string()),
        )
        .chain(pool.members.iter().cloned())
        .chain(pool.excluded.iter().cloned())
        .chain(["openai-compatible".to_string()])
        .collect();
    // This is an in-memory render snapshot, not saved overrides. Resolve local
    // subscription metadata on this background worker, never on each frame.
    for key in keys {
        let priority = pool.priority(&key);
        pool.priorities.insert(key, priority);
    }
    Inventory {
        startup_limits: limits::load(&logins),
        openai_key: openai_key_budget::Scope::configured(),
        openai_remaining_usd: None,
        logins,
        pool,
        expired,
        antigravity: load_antigravity_quota(),
    }
}

/// Summarize Antigravity's per-model quotas into the shared pools Google
/// meters them by. Models that share a remaining fraction and reset time draw
/// from one pool, so a row shows a handful of limits instead of every model.
fn load_antigravity_quota() -> Option<AntigravityQuota> {
    if !crate::auth::antigravity::official_cli_available() {
        return None;
    }
    // ACP owns the account session and does not expose an account identity.
    // Never extract legacy OAuth tokens while probing header inventory.
    let email = None;
    let models = match crate::provider::antigravity::load_persisted_catalog() {
        Some(catalog) => catalog.models,
        None => Vec::new(),
    };
    Some(AntigravityQuota {
        email,
        pools: antigravity_quota_pools(&models),
    })
}

pub(super) fn antigravity_quota_pools(
    models: &[crate::provider::antigravity::CatalogModel],
) -> Vec<(String, u16, Option<String>)> {
    type QuotaPoolGroup<'a> = (
        (u16, Option<String>),
        Vec<&'a crate::provider::antigravity::CatalogModel>,
    );
    let mut groups: Vec<QuotaPoolGroup<'_>> = Vec::new();
    for model in models {
        let Some(remaining) = model.remaining_fraction_milli else {
            continue;
        };
        if model.id.starts_with("tab_") || model.id.starts_with("chat_") {
            continue;
        }
        let key = (remaining, model.reset_time.clone());
        match groups.iter_mut().find(|(candidate, _)| *candidate == key) {
            Some((_, members)) => members.push(model),
            None => groups.push((key, vec![model])),
        }
    }
    let mut pools: Vec<_> = groups
        .into_iter()
        .map(|((remaining, reset), members)| {
            let has = |prefix: &str| members.iter().any(|m| m.id.starts_with(prefix));
            let label = if has("claude") {
                "Claude"
            } else if members.iter().all(|m| m.id.starts_with("gemini-4-argon")) {
                "Argon"
            } else if has("gemini") {
                "Gemini"
            } else {
                "Other"
            };
            (
                label.to_string(),
                1000u16.saturating_sub(remaining.min(1000)),
                reset,
            )
        })
        .collect();
    let order = |label: &str| match label {
        "Gemini" => 0,
        "Argon" => 1,
        "Claude" => 2,
        _ => 3,
    };
    pools.sort_by_key(|(label, _, _)| order(label));
    pools
}

/// Render every reported quota through the info widget's shared limit renderer.
pub(super) fn remaining_bars(
    usage: &crate::usage::AccountUsageSnapshot,
    display_used: bool,
) -> Vec<Quota> {
    // Older daemons sent only one timestamp. As in the startup cache, it
    // identifies a window only when exactly one of the two slots is present.
    let legacy = (usage.five_hour_ratio.is_some() != usage.seven_day_ratio.is_some())
        .then_some(usage.resets_at.as_deref())
        .flatten();
    let windows = [
        (
            usage.five_hour_ratio,
            usage.primary_label.as_deref().unwrap_or("5h"),
            usage.five_hour_resets_at.as_deref().or(legacy),
        ),
        (
            usage.seven_day_ratio,
            usage.secondary_label.as_deref().unwrap_or("7d"),
            usage.seven_day_resets_at.as_deref().or(legacy),
        ),
    ]
    .into_iter()
    .filter_map(|(ratio, label, reset)| Some((ratio?, label, reset)))
    .chain(usage.additional_windows.iter().map(|window| {
        (
            window.usage_ratio,
            window.label.as_str(),
            window.resets_at.as_deref(),
        )
    }));
    let mut rows = Vec::new();
    for (used, window, reset) in windows {
        if !used.is_finite() || !(0.0..=1.0).contains(&used) {
            continue;
        }
        let label = match window {
            "5-hour" | "5-hour window" => "5h",
            "7-day" | "7-day window" => "7d",
            label => label,
        };
        let used_pct = (used * 100.0).round() as u8;
        let mut quota = Quota::new(label, used_pct, reset, display_used);
        if usage.error.is_some() {
            quota.bar.spans[0].content = format!("{label} stale ").into();
        }
        rows.push(quota);
    }
    rows
}

fn oauth_row(
    expired: bool,
    usage: Option<&crate::usage::AccountUsageSnapshot>,
    label: String,
    current: bool,
    confirmed: bool,
) -> Line<'static> {
    let status = oauth_credential_status(expired, usage);
    let mut row = detail(status, label, current);
    if current
        && confirmed
        && status == CredentialStatus::Blocked
        && usage.is_some_and(|u| u.error.is_none())
    {
        row.spans.push(Span::styled(
            " · still serving via OAuth",
            Style::default().fg(dim_color()),
        ));
    }
    row
}

fn hosted_only_row(key: &str) -> Line<'static> {
    let mut row = detail(AuthState::Available, vault_key_label(key), true);
    insert_location_glyph(&mut row, Location::ServerlessOnly);
    row
}

pub(super) fn remote_inventory_lines(
    anthropic: &[crate::usage::AccountUsageSnapshot],
    openai: &[crate::usage::AccountUsageSnapshot],
    provider_name: &str,
    selected_label: Option<&str>,
    serving_key: Option<&str>,
    budget: usize,
) -> Vec<Line<'static>> {
    use jcode_provider_core::ActiveProvider;
    let current_provider = jcode_provider_core::parse_provider_hint(provider_name);
    let display_used = crate::config::config().display.usage_display_used();
    let mut lines = Vec::new();
    let mut found_current = false;
    for (name, provider, accounts) in [
        ("openai", ActiveProvider::OpenAI, openai),
        ("anthropic", ActiveProvider::Claude, anthropic),
    ] {
        for usage in accounts {
            let account = usage;
            let is_current = current_provider == Some(provider)
                && selected_label.is_some_and(|label| label == account.label);
            found_current |= is_current;
            let mut row = oauth_row(
                false,
                Some(usage),
                format!("{name:<9} {}", masked_identity(account.email.as_deref())),
                is_current,
                serving_key.is_some(),
            );
            let quotas = remaining_bars(usage, display_used);
            if quotas.is_empty() || usage.error.is_some() {
                row.spans.push(Span::styled(
                    format!(" · {}", usage_status_label(Some(usage))),
                    Style::default().fg(dim_color()),
                ));
            }
            let provider_kind = if provider == ActiveProvider::OpenAI {
                crate::usage::MultiAccountProviderKind::OpenAI
            } else {
                crate::usage::MultiAccountProviderKind::Anthropic
            };
            if let Some(banked) =
                crate::usage::remote_account_banked_resets(provider_kind, &account.label)
            {
                append_banked_resets(&mut row, &banked);
            }
            lines.push(inline_account_row(row, quotas, budget));
        }
    }
    if let Some(key) = serving_key.filter(|_| !found_current) {
        lines.push(hosted_only_row(key));
    }
    lines
}

/// Env var the serverless client sets to the account-pool keys it uploaded
/// to the runtime vault (`claude:<label>`, `anthropic-api`, `gemini`, ...).
pub(super) use crate::serverless_client::SERVERLESS_VAULT_KEYS_ENV;

/// Where a credential lives when a serverless runtime is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Location {
    /// Only on this machine; the runtime cannot use it.
    LocalOnly,
    /// Only in the runtime vault.
    ServerlessOnly,
    /// On this machine and uploaded to the runtime vault.
    Both,
}

impl Location {
    pub(super) fn glyph(self) -> &'static str {
        match self {
            Self::LocalOnly => "⌂",
            Self::ServerlessOnly => "☁",
            Self::Both => "⇅",
        }
    }
}

/// Uploaded vault keys, or `None` when detached or inventory is unreadable.
fn serverless_vault_keys() -> Option<Vec<String>> {
    let attached = jcode_env::var(crate::serverless_client::SERVERLESS_GRANT_ENV)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if !attached {
        return None;
    }
    decode_vault_inventory(jcode_env::var(SERVERLESS_VAULT_KEYS_ENV))
}

fn decode_vault_inventory(raw: Result<String, std::env::VarError>) -> Option<Vec<String>> {
    match raw {
        Ok(raw) => Some(parse_vault_keys(&raw)),
        Err(std::env::VarError::NotPresent) => Some(Vec::new()),
        // Unknown inventory: do not label every local credential as local-only.
        Err(std::env::VarError::NotUnicode(_)) => None,
    }
}

pub(super) fn parse_vault_keys(raw: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for key in raw.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_string());
        }
    }
    keys
}

fn vault_key_label(key: &str) -> String {
    match key.split_once(':') {
        Some((provider, label)) => {
            let provider = if provider == "claude" {
                "anthropic"
            } else {
                provider
            };
            format!("{provider:<9} {label}")
        }
        None => match key.strip_suffix("-api") {
            Some(provider) => format!("{provider:<9} API key"),
            None => key.to_string(),
        },
    }
}

/// Replace the status dot with the location glyph, keeping the dot's color so
/// the glyph carries health (color) and location (shape).
pub(super) fn insert_location_glyph(line: &mut Line<'static>, location: Location) {
    // Fold the glyph into the dot span (same color) so the identity stays at
    // span index 2, which priority dimming, quota inlining and fitting rely on.
    if let Some(dot) = line.spans.get_mut(1) {
        dot.content = location.glyph().into();
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;

    #[test]
    fn unknown_vault_inventory_is_not_an_empty_vault() {
        use std::env::VarError;
        assert_eq!(
            decode_vault_inventory(Err(VarError::NotPresent)),
            Some(vec![])
        );
        assert_eq!(
            decode_vault_inventory(Err(VarError::NotUnicode("invalid".into()))),
            None
        );
    }

    #[test]
    fn vault_keys_parse_dedup_and_trim() {
        assert_eq!(
            parse_vault_keys(" claude:a, anthropic-api,,claude:a ,gemini"),
            vec!["claude:a", "anthropic-api", "gemini"]
        );
    }

    #[test]
    fn location_glyph_replaces_dot_and_keeps_color() {
        let mut line = detail(AuthState::Available, "anthropic API key".into(), false);
        let dot_color = line.spans[1].style.fg;
        insert_location_glyph(&mut line, Location::Both);
        assert_eq!(line.spans[1].content, "⇅");
        assert_eq!(line.spans[1].style.fg, dot_color);
        assert!(line.spans[2].content.contains("anthropic"));
        assert_eq!(vault_key_label("claude:work"), "anthropic work");
        assert_eq!(vault_key_label("openai-api"), "openai    API key");
    }
}
