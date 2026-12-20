//! Cross-provider activity ledger.
//!
//! Tracks two things per login/credential ("source key"):
//!   1. When jcode last successfully used it (for recency-sorted `/usage`).
//!   2. Locally accumulated API-key spend in USD (day / month / all-time),
//!      calculated at provider completion (not by attached clients), since most
//!      providers do not expose per-key spend through their public APIs.
//!
//! Data persists to `~/.jcode/provider_activity.json` and is shared across
//! processes. Writers hold a stable sidecar lock across read/modify/atomic
//! replacement. Readers always take a fresh snapshot of the current home.
//!
//! ChatGPT and Anthropic OAuth token counts and API-equivalent estimates use
//! separate `openai_oauth_usage.json` and `anthropic_oauth_usage.json` ledgers,
//! written only by provider completion hooks. See [`openai_oauth_usage_summary`]
//! and [`anthropic_oauth_usage_summary`]. These never enter API-key spend.
//!
//! Source key conventions:
//!   - `claude:oauth:<label>` / `claude:api-key`
//!   - `openai:oauth:<label>` / `openai:api-key`
//!   - `openai-compatible:<profile-id>` (DeepSeek, Moonshot, NVIDIA NIM, ...)
//!   - `openrouter`, `jcode`, `copilot`, `gemini`, `cursor`, `bedrock`,
//!     `antigravity`, `azure-openai`

#[path = "provider_activity_response.rs"]
mod response;
pub use response::{AttemptUsage, ResponseUsage, UsageDestination, anthropic_credential_label};

#[path = "provider_activity_oauth.rs"]
mod oauth_usage;
pub use oauth_usage::{
    anthropic_oauth_usage_summary, openai_oauth_usage_summary, record_anthropic_oauth_usage,
    record_openai_oauth_usage, record_openai_oauth_usage_with_writes,
};

use anyhow::Result;
use chrono::{Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

/// Skip persisting a new last-used timestamp when the stored one is within
/// this many seconds, so busy sessions do not rewrite the file on every call.
const LAST_USED_WRITE_THROTTLE_SECS: u64 = 30;

// These compatible profiles exist for provider-doctor probes. Their actual
// login targets are the native providers with the same credential, unlike a
// custom compatible endpoint or the separate Gemini-compatible transport.
const NATIVE_PROFILE_ALIASES: [(&str, &str); 3] = [
    ("openai-api", "openai:api-key"),
    ("anthropic-api", "claude:api-key"),
    ("openrouter", "openrouter"),
];

pub(crate) fn native_profile_source_key(id: &str) -> Option<&'static str> {
    NATIVE_PROFILE_ALIASES
        .iter()
        .find_map(|&(alias, key)| (id == alias).then_some(key))
}

fn canonical_source_key(key: &str) -> &str {
    let key = key.trim();
    key.strip_prefix("openai-compatible:")
        .and_then(native_profile_source_key)
        .unwrap_or(key)
}

pub fn profile_source_key(id: &str) -> String {
    native_profile_source_key(id)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("openai-compatible:{id}"))
}

/// A plan key is still an HTTP API key, but it is not a metered login.
/// Z.AI also supports pay-as-you-go, so it needs a route or quota check.
pub fn subscription_profile(id: &str) -> bool {
    matches!(
        id,
        "kimi"
            | "opencode-go"
            | "alibaba-coding-plan"
            | "muse-subscription"
            | "grok-build"
            | "jcode"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderSpend {
    /// `YYYY-MM-DD` the `day_usd` bucket belongs to.
    #[serde(default)]
    pub day_date: String,
    #[serde(default)]
    pub day_usd: f64,
    /// `YYYY-MM` the `month_usd` bucket belongs to.
    #[serde(default)]
    pub month: String,
    #[serde(default)]
    pub month_usd: f64,
    #[serde(default)]
    pub all_time_usd: f64,
    /// Requests with no reliable cost are not zero-dollar requests. Keep
    /// coverage for each window independently of the sum of known costs.
    #[serde(default)]
    pub day_unpriced_requests: u64,
    #[serde(default)]
    pub month_unpriced_requests: u64,
    #[serde(default)]
    pub all_time_unpriced_requests: u64,
}

impl ProviderSpend {
    fn valid_amounts(&self) -> bool {
        [self.day_usd, self.month_usd, self.all_time_usd]
            .into_iter()
            .all(|usd| usd.is_finite() && usd >= 0.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderActivityEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_unix_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<ProviderSpend>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderActivityStore {
    pub entries: HashMap<String, ProviderActivityEntry>,
}

fn ledger_path() -> Result<PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("provider_activity.json"))
}

fn parse_store(data: &[u8]) -> Result<ProviderActivityStore> {
    let store: ProviderActivityStore = serde_json::from_slice(data)?;
    anyhow::ensure!(
        store.entries.values().all(|entry| entry
            .spend
            .as_ref()
            .is_none_or(ProviderSpend::valid_amounts)),
        "invalid amount in provider activity ledger"
    );
    Ok(store)
}

fn load_store(path: &Path, locked_for_update: bool) -> Result<ProviderActivityStore> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error.into()),
    };
    // storage::read_json repairs a corrupt primary in place. A reader doing
    // that could overwrite a concurrent commit, so recover read-only instead.
    // Never turn a damaged or unreadable ledger into an empty write.
    parse_store(&data).or_else(|error| {
        let backup = path.with_extension("bak");
        if !backup.try_exists()? {
            return Err(error);
        }
        let recovered = parse_store(&fs::read(&backup)?)?;
        if locked_for_update {
            // Promote the known-good version before write_json rotates the
            // primary into .bak. A failed commit then still has a good copy.
            fs::rename(backup, path)?;
        }
        Ok(recovered)
    })
}

fn now_unix_secs() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

fn roll_spend(spend: &mut ProviderSpend, date: NaiveDate) {
    let today = date.to_string();
    let month = date.format("%Y-%m").to_string();
    if spend.day_date != today {
        spend.day_date = today;
        spend.day_usd = 0.0;
        spend.day_unpriced_requests = 0;
    }
    if spend.month != month {
        spend.month = month;
        spend.month_usd = 0.0;
        spend.month_unpriced_requests = 0;
    }
}

fn update_store(
    path: &Path,
    mutate: impl FnOnce(&mut ProviderActivityStore) -> bool,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Lock the stable sidecar, not the JSON inode replaced by write_json.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut store = load_store(path, true)?;
    if mutate(&mut store) {
        crate::storage::write_json(path, &store)?;
    }
    Ok(())
}

fn with_fresh_store(mutate: impl FnOnce(&mut ProviderActivityStore) -> bool) {
    if let Err(error) = ledger_path().and_then(|path| update_store(&path, mutate)) {
        crate::logging::warn(&format!("Could not persist provider activity: {error}"));
    }
}

/// Record a successful use of a login/credential right now.
pub fn record_use(source_key: &str) {
    let source_key = canonical_source_key(source_key);
    if source_key.is_empty() {
        return;
    }
    with_fresh_store(|store| {
        let now = now_unix_secs();
        let entry = store.entries.entry(source_key.to_owned()).or_default();
        let throttled = entry
            .last_used_unix_secs
            .map(|prev| now.saturating_sub(prev) < LAST_USED_WRITE_THROTTLE_SECS)
            .unwrap_or(false);
        if throttled {
            return false;
        }
        entry.last_used_unix_secs = Some(now);
        true
    });
}

/// Accumulate locally computed API-key spend (in USD) for a credential.
pub fn record_spend(source_key: &str, usd: f64) {
    if !usd.is_finite() || usd <= 0.0 {
        return;
    }
    record_api_request(source_key, Some(usd));
}

/// Record one API-key request whose price or token coverage is unknown.
pub fn record_unpriced_spend(source_key: &str) {
    record_api_request(source_key, None);
}

fn record_api_request(source_key: &str, usd: Option<f64>) {
    let source_key = canonical_source_key(source_key);
    if source_key.is_empty() || source_key.contains(":oauth:") {
        return;
    }
    with_fresh_store(|store| {
        let now = Local::now();
        let entry = store.entries.entry(source_key.to_owned()).or_default();
        // Spend implies use; keep recency in the same write.
        entry.last_used_unix_secs = Some(now.timestamp().max(0) as u64);
        let spend = entry.spend.get_or_insert_with(ProviderSpend::default);
        roll_spend(spend, now.date_naive());
        if let Some(usd) = usd {
            spend.day_usd += usd;
            spend.month_usd += usd;
            spend.all_time_usd += usd;
        } else {
            spend.day_unpriced_requests = spend.day_unpriced_requests.saturating_add(1);
            spend.month_unpriced_requests = spend.month_unpriced_requests.saturating_add(1);
            spend.all_time_unpriced_requests = spend.all_time_unpriced_requests.saturating_add(1);
        }
        // Never serialize an overflow as JSON null and ruin the entire ledger.
        spend.valid_amounts()
    });
}

fn activity_snapshot() -> Result<ProviderActivityStore> {
    let mut store = load_store(&ledger_path()?, false)?;
    let date = Local::now().date_naive();
    for entry in store.entries.values_mut() {
        if let Some(spend) = entry.spend.as_mut() {
            roll_spend(spend, date);
        }
    }
    // Old TUI versions wrote some native charges under the probe profile.
    // Combine only after rolling both sides, and only in this read-only view.
    for (profile, key) in NATIVE_PROFILE_ALIASES {
        let Some(alias) = store
            .entries
            .remove(&format!("openai-compatible:{profile}"))
        else {
            continue;
        };
        let entry = store.entries.entry(key.into()).or_default();
        entry.last_used_unix_secs = entry.last_used_unix_secs.max(alias.last_used_unix_secs);
        if let Some(old) = alias.spend {
            if let Some(spend) = &mut entry.spend {
                spend.day_usd += old.day_usd;
                spend.month_usd += old.month_usd;
                spend.all_time_usd += old.all_time_usd;
                spend.day_unpriced_requests = spend
                    .day_unpriced_requests
                    .saturating_add(old.day_unpriced_requests);
                spend.month_unpriced_requests = spend
                    .month_unpriced_requests
                    .saturating_add(old.month_unpriced_requests);
                spend.all_time_unpriced_requests = spend
                    .all_time_unpriced_requests
                    .saturating_add(old.all_time_unpriced_requests);
                anyhow::ensure!(spend.valid_amounts(), "provider spend overflow");
            } else {
                entry.spend = Some(old);
            }
        }
    }
    Ok(store)
}

/// A missing file is an empty ledger. A failed read is unknown, so reports
/// must not substitute an empty store or zero spend for `None`.
pub(crate) fn activity_snapshot_or_warn() -> Option<ProviderActivityStore> {
    match activity_snapshot() {
        Ok(store) => Some(store),
        Err(error) => {
            crate::logging::warn(&format!("Could not read provider activity: {error}"));
            None
        }
    }
}

pub fn last_used_unix_secs(source_key: &str) -> Option<u64> {
    activity_snapshot_or_warn()?
        .entries
        .get(canonical_source_key(source_key))?
        .last_used_unix_secs
}

/// Spend snapshot with day/month buckets rolled to the current date.
pub fn spend_snapshot(source_key: &str) -> Option<ProviderSpend> {
    activity_snapshot_or_warn()?
        .entries
        .remove(canonical_source_key(source_key))?
        .spend
}

/// All ledger entries (source key -> activity), with spend buckets rolled.
pub fn all_entries() -> Vec<(String, ProviderActivityEntry)> {
    let Some(store) = activity_snapshot_or_warn() else {
        return Vec::new();
    };
    let mut entries: Vec<_> = store.entries.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

/// Human-facing display name for a ledger source key, e.g.
/// `openai-compatible:deepseek` -> `DeepSeek (API key)`,
/// `claude:oauth:claude-1` -> `Anthropic (Claude) [claude-1]`.
pub fn display_name_for_source_key(source_key: &str) -> String {
    if let Some(profile_id) = source_key.strip_prefix("openai-compatible:") {
        let name = crate::provider_catalog::openai_compatible_profile_by_id(profile_id)
            .map(|profile| profile.display_name.to_string())
            .unwrap_or_else(|| profile_id.to_string());
        return format!("{} (API key)", name);
    }
    if let Some(label) = source_key.strip_prefix("claude:oauth:") {
        return format!("Anthropic (Claude) [{}]", label);
    }
    if let Some(label) = source_key.strip_prefix("openai:oauth:") {
        return format!("OpenAI (ChatGPT) [{}]", label);
    }
    match source_key {
        "claude:api-key" => "Anthropic API key".to_string(),
        "openai:api-key" => "OpenAI API key".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "jcode" => "Jcode subscription".to_string(),
        "copilot" => "GitHub Copilot".to_string(),
        "gemini" => "Google Gemini".to_string(),
        "cursor" => "Cursor".to_string(),
        "bedrock" => "AWS Bedrock".to_string(),
        "antigravity" => "Antigravity".to_string(),
        "azure-openai" => "Azure OpenAI".to_string(),
        other => {
            // Slug -> Title Case fallback.
            other
                .split('-')
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().to_string() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
    }
}

/// Human-readable relative age such as `just now`, `5m ago`, `3h ago`, `2d ago`.
pub fn format_relative_age(unix_secs: u64) -> String {
    let secs = now_unix_secs().saturating_sub(unix_secs);
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        let hours = secs / 3_600;
        let minutes = (secs % 3_600) / 60;
        if minutes > 0 {
            format!("{}h {}m ago", hours, minutes)
        } else {
            format!("{}h ago", hours)
        }
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Map a human-facing provider label (e.g. `"DeepSeek"`, `"OpenRouter"`,
/// `"NVIDIA NIM"`) plus the optional `JCODE_RUNTIME_PROVIDER` key onto a
/// ledger source key. Used by spend recorders that only know display names.
pub fn source_key_for_provider_label(label: &str, runtime_provider: Option<&str>) -> String {
    let label = label.trim();
    // An explicit login must never fall through to the API-key branches.
    // The account label itself is case-sensitive.
    if label.starts_with("claude:oauth:") || label.starts_with("openai:oauth:") {
        return label.to_owned();
    }
    let normalized = label.to_ascii_lowercase();
    let runtime = runtime_provider
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());

    // A label that is already a ledger source key names its own profile:
    // `openai-compatible:<id>` is the identity the ledger keys on, and the
    // display-name lookups below cannot recover it (the profile's display name
    // is e.g. `DeepSeek`, and the multiplexing OpenRouter slot reports the
    // transport name for every direct profile). Without this, such a label
    // falls through to the `contains("openai")` branch and is billed to
    // `openai:api-key`.
    if let Some(profile_id) = normalized.strip_prefix("openai-compatible:") {
        let profile_id = profile_id.trim();
        if !profile_id.is_empty() {
            return profile_source_key(profile_id);
        }
    }

    // OpenRouter first: the catalog also carries an `openrouter` compatible
    // profile, but the ledger treats the public aggregator as its own bucket.
    if normalized.contains("openrouter") {
        // The OpenRouter slot multiplexes direct profiles; prefer the runtime
        // provider key when it names one.
        if let Some(runtime) = runtime.as_deref() {
            if let Some(id) = runtime.strip_prefix("openai-compatible:")
                && !id.is_empty()
            {
                return profile_source_key(id);
            }
            if native_profile_source_key(runtime).is_none()
                && crate::provider_catalog::openai_compatible_profile_by_id(runtime).is_some()
            {
                return profile_source_key(runtime);
            }
        }
        return "openrouter".to_string();
    }

    // Direct OpenAI-compatible profiles, matched by id or display name.
    for profile in crate::provider_catalog::openai_compatible_profiles() {
        if normalized == profile.id || normalized == profile.display_name.to_ascii_lowercase() {
            return profile_source_key(profile.id);
        }
    }

    if normalized.contains("azure") {
        return "azure-openai".to_string();
    }
    if normalized.contains("bedrock") {
        return "bedrock".to_string();
    }
    if normalized == "openai compatible" {
        return profile_source_key(crate::provider_catalog::OPENAI_COMPAT_PROFILE.id);
    }
    if normalized.contains("anthropic") || normalized.contains("claude") {
        return "claude:api-key".to_string();
    }
    if normalized.contains("openai") {
        return "openai:api-key".to_string();
    }
    if normalized.contains("copilot") {
        return "copilot".to_string();
    }
    if normalized.contains("gemini") {
        return "gemini".to_string();
    }
    if normalized.contains("cursor") {
        return "cursor".to_string();
    }

    // Fallback: slug of the display name so unknown providers still bucket
    // consistently.
    let slug: String = normalized
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        "unknown".to_string()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::lock_test_env;
    use jcode_env::EnvVarGuard;

    #[test]
    fn record_use_and_spend_roundtrip_under_jcode_home() {
        let _env_lock = lock_test_env();
        let temp = tempfile::tempdir().expect("tempdir");
        let _home = EnvVarGuard::set("JCODE_HOME", temp.path().as_os_str());

        record_use("claude:oauth:claude-1");
        record_spend("claude:api-key", 0.25);
        record_spend("claude:api-key", 0.50);
        record_unpriced_spend("claude:api-key");

        let used = last_used_unix_secs("claude:oauth:claude-1").expect("last used recorded");
        assert!(now_unix_secs().saturating_sub(used) < 5);

        let spend = spend_snapshot("claude:api-key").expect("spend recorded");
        assert!((spend.day_usd - 0.75).abs() < 1e-9);
        assert!((spend.all_time_usd - 0.75).abs() < 1e-9);
        assert_eq!(spend.day_date, Local::now().date_naive().to_string());
        assert_eq!(spend.month, Local::now().format("%Y-%m").to_string());
        assert_eq!(spend.day_unpriced_requests, 1);
        assert_eq!(spend.month_unpriced_requests, 1);
        assert_eq!(spend.all_time_unpriced_requests, 1);
        // Spend also bumps recency.
        assert!(last_used_unix_secs("claude:api-key").is_some());

        // Even an immediate switch to another home cannot reuse the snapshot.
        {
            let other = tempfile::tempdir().unwrap();
            let _home = EnvVarGuard::set("JCODE_HOME", other.path());
            assert!(last_used_unix_secs("claude:api-key").is_none());
            assert!(spend_snapshot("claude:api-key").is_none());
            assert!(all_entries().is_empty());
            record_spend("claude:api-key", 1.0);
        }
        let spend = spend_snapshot("claude:api-key").expect("spend reloaded from disk");
        assert!((spend.all_time_usd - 0.75).abs() < 1e-9);
    }

    #[test]
    fn record_spend_ignores_invalid_amounts() {
        let _env_lock = lock_test_env();
        let temp = tempfile::tempdir().expect("tempdir");
        let _home = EnvVarGuard::set("JCODE_HOME", temp.path().as_os_str());

        record_spend("openai:api-key", 0.0);
        record_spend("openai:api-key", -1.0);
        record_spend("openai:api-key", f64::NAN);
        record_spend("openai:api-key", f64::INFINITY);
        record_unpriced_spend(" ");
        for key in ["openai:oauth:Work", "claude:oauth:Work"] {
            assert_eq!(source_key_for_provider_label(key, None), key);
            record_spend(key, 1.00);
            record_unpriced_spend(key);
        }
        assert!(all_entries().is_empty());
        record_spend("openai:api-key", 1e308);
        record_spend("openai:api-key", 1e308);
        assert_eq!(
            spend_snapshot("openai:api-key").unwrap().all_time_usd,
            1e308
        );
    }

    #[test]
    fn rollover_resets_only_the_elapsed_local_windows() {
        let mut spend = ProviderSpend {
            day_date: "2026-12-30".into(),
            month: "2026-12".into(),
            day_usd: 1.0,
            month_usd: 2.0,
            all_time_usd: 3.0,
            day_unpriced_requests: 1,
            month_unpriced_requests: 2,
            all_time_unpriced_requests: 3,
        };
        roll_spend(&mut spend, NaiveDate::from_ymd_opt(2026, 12, 31).unwrap());
        assert_eq!((spend.day_usd, spend.day_unpriced_requests), (0.0, 0));
        assert_eq!((spend.month_usd, spend.month_unpriced_requests), (2.0, 2));
        roll_spend(&mut spend, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert_eq!(spend.day_date, "2027-01-01");
        assert_eq!(spend.month, "2027-01");
        assert_eq!((spend.month_usd, spend.month_unpriced_requests), (0.0, 0));
        assert_eq!(
            (spend.all_time_usd, spend.all_time_unpriced_requests),
            (3.0, 3)
        );
    }

    #[test]
    fn bad_ledgers_are_not_replaced_and_legacy_backup_recovers_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider_activity.json");
        let backup = path.with_extension("bak");
        for corrupt in [
            "not JSON",
            "{}",
            r#"{"entries":{"test":{"spend":{"all_time_usd":-2}}}}"#,
        ] {
            fs::write(&path, corrupt).unwrap();
            assert!(update_store(&path, |_| true).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), corrupt);
        }
        fs::write(&backup, "bad backup").unwrap();
        assert!(update_store(&path, |_| true).is_err());
        fs::write(
            &backup,
            r#"{"entries":{"test":{"spend":{"all_time_usd":2}}}}"#,
        )
        .unwrap();
        let stored = load_store(&path, false).unwrap();
        let spend = stored.entries["test"].spend.as_ref().unwrap();
        assert_eq!(
            (spend.all_time_usd, spend.all_time_unpriced_requests),
            (2.0, 0)
        );
        assert!(fs::read_to_string(&path).unwrap().contains("-2"));
        update_store(&path, |_| true).unwrap();
        assert!(parse_store(&fs::read(backup).unwrap()).is_ok());
        assert_eq!(
            parse_store(&fs::read(&path).unwrap())
                .unwrap()
                .entries
                .len(),
            1
        );
    }

    #[test]
    fn activity_writer_child() {
        let Ok(worker) = jcode_env::var("JCODE_ACTIVITY_TEST_WRITER") else {
            return;
        };
        let _env_lock = lock_test_env();
        let _home = EnvVarGuard::set(
            "JCODE_HOME",
            jcode_env::var_os("JCODE_ACTIVITY_TEST_HOME").unwrap(),
        );
        for _ in 0..8 {
            record_use(&worker);
            record_spend("openai:api-key", 0.25);
            record_unpriced_spend("openai:api-key");
        }
    }

    #[test]
    fn concurrent_processes_preserve_spend_and_recency_and_are_visible_immediately() {
        let _env_lock = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _home = EnvVarGuard::set("JCODE_HOME", dir.path());
        record_spend("openai:api-key", 1.0);
        assert_eq!(spend_snapshot("openai:api-key").unwrap().all_time_usd, 1.0);
        let exe = std::env::current_exe().unwrap();
        let children: Vec<_> = (0..4)
            .map(|index| {
                jcode_env::command(&exe)
                    .args(["--exact", "provider_activity::tests::activity_writer_child"])
                    .env("JCODE_ACTIVITY_TEST_HOME", dir.path())
                    .env("JCODE_ACTIVITY_TEST_WRITER", format!("worker-{index}"))
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let spend = spend_snapshot("openai:api-key").unwrap();
        assert_eq!(spend.all_time_usd, 1.0 + 32.0 * 0.25);
        assert_eq!(spend.all_time_unpriced_requests, 32);
        assert_eq!(all_entries().len(), 5);
        assert!(
            all_entries()
                .iter()
                .all(|(_, entry)| entry.last_used_unix_secs.is_some())
        );
    }

    #[test]
    fn source_key_mapping_covers_known_providers() {
        assert_eq!(
            source_key_for_provider_label("DeepSeek", None),
            "openai-compatible:deepseek"
        );
        assert_eq!(
            source_key_for_provider_label("Moonshot AI", None),
            "openai-compatible:moonshotai"
        );
        assert_eq!(
            source_key_for_provider_label("OpenRouter", None),
            "openrouter"
        );
        assert_eq!(
            source_key_for_provider_label("OpenRouter", Some("deepseek")),
            "openai-compatible:deepseek"
        );
        assert_eq!(
            source_key_for_provider_label("Anthropic", None),
            "claude:api-key"
        );
        assert_eq!(
            source_key_for_provider_label("OpenAI", None),
            "openai:api-key"
        );
        assert_eq!(
            source_key_for_provider_label("Some Custom Endpoint", None),
            "some-custom-endpoint"
        );
    }

    #[test]
    fn native_api_probe_aliases_do_not_turn_into_compatible_charges() {
        for name in [
            "OpenAI",
            "OpenAI API",
            "OpenAI API key",
            "openai-api",
            "openai-compatible:openai-api",
        ] {
            assert_eq!(source_key_for_provider_label(name, None), "openai:api-key");
        }
        for name in [
            "Claude",
            "Anthropic",
            "Anthropic/Claude",
            "Anthropic API",
            "anthropic-api",
            "openai-compatible:anthropic-api",
        ] {
            assert_eq!(source_key_for_provider_label(name, None), "claude:api-key");
        }
        for (name, key) in [
            ("openai-compatible:openrouter", "openrouter"),
            ("Gemini API", "openai-compatible:gemini-api"),
            ("OpenAI Compatible", "openai-compatible:openai-compatible"),
            (
                "openai-compatible:my-openai-proxy",
                "openai-compatible:my-openai-proxy",
            ),
            (
                "openai-compatible:claude-via-proxy",
                "openai-compatible:claude-via-proxy",
            ),
            ("Azure OpenAI", "azure-openai"),
        ] {
            assert_eq!(source_key_for_provider_label(name, None), key);
        }
        assert_eq!(
            source_key_for_provider_label("OpenRouter", Some("openai-compatible:custom")),
            "openai-compatible:custom"
        );
    }

    #[test]
    fn legacy_native_aliases_are_rolled_then_combined_in_the_read_only_view() {
        let _lock = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _home = EnvVarGuard::set("JCODE_HOME", dir.path());
        let path = ledger_path().unwrap();
        fs::write(&path, r#"{"entries":{
            "openai-compatible:openai-api":{"last_used_unix_secs":1,"spend":{
              "day_date":"1999-12-01","day_usd":1,"month":"1999-12","month_usd":2,"all_time_usd":3}},
            "openai-compatible:custom":{"spend":{"all_time_usd":12}}
        }}"#).unwrap();
        record_spend("openai:api-key", 0.5);
        record_unpriced_spend("openai-compatible:openai-api");
        let saved = fs::read(&path).unwrap();
        assert_eq!(all_entries().len(), 2);
        for name in ["openai:api-key", "openai-compatible:openai-api"] {
            let spend = spend_snapshot(name).unwrap();
            assert_eq!(
                (spend.day_usd, spend.month_usd, spend.all_time_usd),
                (0.5, 0.5, 3.5)
            );
            assert_eq!(spend.all_time_unpriced_requests, 1);
            assert!(last_used_unix_secs(name).unwrap() > 1);
        }
        assert_eq!(
            spend_snapshot("openai-compatible:custom")
                .unwrap()
                .all_time_usd,
            12.0
        );
        assert_eq!(fs::read(path).unwrap(), saved);
    }

    /// A label can already *be* a ledger source key: the `History` payload
    /// reports the session's provider key, which for a direct profile is
    /// `openai-compatible:<id>`. That key must survive the mapping; otherwise
    /// it falls through to `contains("openai")` and the spend is attributed to
    /// `openai:api-key` instead of the profile that served the request (#1286).
    #[test]
    fn source_key_mapping_keeps_an_already_prefixed_profile_key() {
        assert_eq!(
            source_key_for_provider_label("openai-compatible:deepseek", None),
            "openai-compatible:deepseek"
        );
        assert_eq!(
            source_key_for_provider_label("OpenAI-Compatible:NVIDIA-NIM", None),
            "openai-compatible:nvidia-nim"
        );
        // An empty profile id is not a profile key; it keeps the old fallback.
        assert_eq!(
            source_key_for_provider_label("openai-compatible:", None),
            "openai:api-key"
        );
    }

    #[test]
    fn relative_age_formatting() {
        let now = now_unix_secs();
        assert_eq!(format_relative_age(now), "just now");
        assert_eq!(format_relative_age(now - 120), "2m ago");
        assert_eq!(format_relative_age(now - 3_600), "1h ago");
        assert_eq!(format_relative_age(now - 2 * 86_400), "2d ago");
    }
}
