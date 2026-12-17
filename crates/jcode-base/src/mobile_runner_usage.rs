//! The only machine-wide account data allowed on a local presence report.
//! Never serialize the source snapshot (which includes login labels and email).
use super::context::valid_mask;
use crate::auth::{AuthState, AuthStatus, account_store};
use jcode_protocol::AccountUsageSnapshot;
use jcode_provider_core::ResolvedCredential::{self, ApiKey, Oauth};
use serde::Serialize;

const MAX_ROWS: usize = 16;
const MAX_WINDOWS: usize = 6;
const MAX_BYTES: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(transparent)]
pub struct LiveAccountUsage(Vec<Row>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Provider {
    OpenAI,
    Anthropic,
    Google,
    Gemini,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Row {
    provider: Provider,
    auth_method: ResolvedCredential,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    windows: Vec<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    banked_resets: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    banked_expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Window {
    label: &'static str,
    left_pct: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at_ms: Option<i64>,
}

fn timestamp(value: Option<&str>) -> Option<i64> {
    let value = value.filter(|s| s.len() <= 64)?;
    let Ok(time) = chrono::DateTime::parse_from_rfc3339(value) else {
        return None;
    };
    let ms = time.timestamp_millis();
    (1..=253_402_300_799_999).contains(&ms).then_some(ms)
}

fn windows(account: &AccountUsageSnapshot, now: i64) -> Vec<Window> {
    let primary = [
        (
            account.primary_label.as_deref().unwrap_or("5h"),
            account.five_hour_ratio,
            account.five_hour_resets_at.as_deref(),
        ),
        (
            account.secondary_label.as_deref().unwrap_or("7d"),
            account.seven_day_ratio,
            account.seven_day_resets_at.as_deref(),
        ),
    ];
    let extra = account
        .additional_windows
        .iter()
        .take(MAX_WINDOWS)
        .map(|w| {
            (
                w.label.as_str(),
                Some(w.usage_ratio),
                w.resets_at.as_deref(),
            )
        });
    primary
        .into_iter()
        .chain(extra)
        .filter_map(|(label, used, reset)| {
            let used = used.filter(|ratio| (0.0..=1.0).contains(ratio))?;
            let resets_at_ms = timestamp(reset);
            if resets_at_ms.is_some_and(|at| at <= now) {
                return None;
            }
            let label = match label {
                "5h" | "5-hour" | "5-hour window" => "5h",
                "7d" | "7-day" | "7-day window" => "7d",
                "Gemini" => "Gemini",
                "Claude" => "Claude",
                "Sonnet" | "Sonnet 7d" => "Sonnet",
                "Opus" | "Opus 7d" => "Opus",
                "" => return None,
                _ => "Other",
            };
            // Same rounding as the desktop's remaining-limit bars.
            Some(Window {
                label,
                left_pct: 100 - (used * 100.0).round() as u8,
                resets_at_ms,
            })
        })
        .take(MAX_WINDOWS)
        .collect()
}

impl Row {
    fn configured(provider: Provider, auth_method: ResolvedCredential) -> Self {
        Self {
            provider,
            auth_method,
            email: None,
            status: None,
            windows: Vec::new(),
            banked_resets: None,
            banked_expires_at_ms: None,
        }
    }

    fn oauth(provider: Provider, account: &AccountUsageSnapshot, now: i64) -> Option<Self> {
        let mut row = Self::configured(provider, Oauth);
        row.email = account
            .email
            .as_deref()
            .filter(|email| email.len() <= 254 * 4)
            .map(|email| account_store::masked_account_name(Some(email)))
            .filter(|masked| valid_mask(masked));
        // A failed lookup can carry stale bars for the TUI. Mobile has no
        // stale-bar marker, so never present them as current limits.
        row.status = match account.error.as_deref() {
            Some("Usage authentication failed (401)") => Some("expired"),
            Some(error) if error.starts_with("Couldn't fetch usage (429:") => Some("throttled"),
            Some(_) => Some("unavailable"),
            None => {
                row.windows = windows(account, now);
                account.exhausted.then_some("exhausted")
            }
        };
        let expiry = timestamp(account.banked_expires_at.as_deref());
        if let Some(count @ 1..=1000) = account.banked_resets
            && expiry.is_none_or(|at| at > now)
        {
            row.banked_resets = Some(count);
            row.banked_expires_at_ms = expiry;
        }
        (row.email.is_some()
            || row.status.is_some()
            || !row.windows.is_empty()
            || row.banked_resets.is_some())
        .then_some(row)
    }
}

impl LiveAccountUsage {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Use only already-polled OAuth accounts and cached configuration flags.
    /// Do not read credentials, load a catalog or ask a provider for usage.
    pub fn from_cached(
        anthropic: &[AccountUsageSnapshot],
        openai: &[AccountUsageSnapshot],
    ) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        let Some(mut auth) = AuthStatus::try_cached() else {
            // An unavailable auth snapshot must not hide known OAuth windows.
            return Self::from_snapshots(anthropic, openai, &AuthStatus::default(), now);
        };
        // Match the header's Code Assist visibility rule. Personal Google
        // logins use Antigravity, never the unrelated Gmail integration.
        if jcode_env::var_os("GOOGLE_CLOUD_PROJECT").is_none() {
            auth.gemini = AuthState::NotConfigured;
        }
        Self::from_snapshots(anthropic, openai, &auth, now)
    }

    pub(super) fn from_snapshots(
        anthropic: &[AccountUsageSnapshot],
        openai: &[AccountUsageSnapshot],
        auth: &AuthStatus,
        now: i64,
    ) -> Self {
        use Provider::*;
        let oauth = [(OpenAI, openai), (Anthropic, anthropic)]
            .into_iter()
            .flat_map(|(provider, accounts)| {
                accounts.iter().map(move |account| (provider, account))
            })
            .take(MAX_ROWS)
            .filter_map(|(provider, account)| Row::oauth(provider, account, now));
        let keys = [
            (OpenAI, auth.openai_has_api_key),
            (Anthropic, auth.anthropic.has_api_key),
        ]
        .into_iter()
        .filter(|(_, present)| *present)
        .map(|(provider, _)| Row::configured(provider, ApiKey));
        let google = [
            (Google, auth.antigravity, Oauth),
            (
                Gemini,
                auth.gemini,
                if auth.gemini_uses_api_key {
                    ApiKey
                } else {
                    Oauth
                },
            ),
        ]
        .into_iter()
        .filter_map(|(provider, state, method)| {
            if state == AuthState::NotConfigured {
                return None;
            }
            let mut row = Row::configured(provider, method);
            row.status = (state == AuthState::Expired).then_some("expired");
            Some(row)
        });

        let mut rows = Vec::new();
        let mut bytes = 2; // JSON array delimiters
        for row in oauth.chain(keys).chain(google).take(MAX_ROWS) {
            let Ok(encoded) = serde_json::to_vec(&row) else {
                continue;
            };
            bytes += encoded.len() + usize::from(!rows.is_empty());
            if bytes > MAX_BYTES {
                break;
            }
            rows.push(row);
        }
        Self(rows)
    }
}

#[cfg(test)]
#[path = "mobile_runner_usage_tests.rs"]
mod tests;
