use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, RwLock};

#[path = "copilot_endpoints.rs"]
mod endpoints;
pub use endpoints::CopilotEndpoints;
use endpoints::PUBLIC_GITHUB_HOST;

/// Cached GitHub token resolved from file or subprocess sources, with the
/// time it was cached. Env vars are intentionally NOT served from this cache:
/// they are cheap to read and must take effect immediately when they change.
/// The TTL bounds how long a deleted/changed credential file keeps working.
static GITHUB_TOKEN_CACHE: LazyLock<RwLock<Option<CachedGithubToken>>> =
    LazyLock::new(|| RwLock::new(None));
const GITHUB_TOKEN_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const FAILED_VALIDATION_AUTO_USE_TTL_MS: i64 = 24 * 60 * 60 * 1000;

struct CachedGithubToken {
    host: String,
    scope: CredentialCacheScope,
    token: String,
    cached_at: std::time::Instant,
}

#[derive(Clone, PartialEq, Eq)]
struct CredentialCacheScope {
    paths: Vec<PathBuf>,
    sources: Vec<String>,
    source_paths: Vec<String>,
    allow_gh_cli: bool,
}

impl CredentialCacheScope {
    fn load() -> Result<Self> {
        let auth = crate::config::Config::load_strict()?.auth;
        Ok(Self {
            paths: vec![
                crate::storage::jcode_dir()?,
                copilot_cli_dir(),
                legacy_copilot_config_dir(),
                crate::auth::external::ExternalAuthSource::OpenCode.path()?,
                crate::auth::external::ExternalAuthSource::Pi.path()?,
            ],
            sources: auth.trusted_external_sources,
            source_paths: auth.trusted_external_source_paths,
            allow_gh_cli: allow_gh_cli_fallback(),
        })
    }
    fn permits(&self, source: &str, path: &Path) -> bool {
        let Ok(entry) = crate::config::Config::trusted_external_auth_path_entry(source, path)
        else {
            return false;
        };
        self.source_paths
            .iter()
            .any(|value| value.trim().eq_ignore_ascii_case(&entry))
    }
}

fn cached_github_token(host: &str, scope: &CredentialCacheScope) -> Option<String> {
    GITHUB_TOKEN_CACHE.read().ok().and_then(|value| {
        value.as_ref().and_then(|cached| {
            (cached.host == host
                && cached.scope == *scope
                && cached.cached_at.elapsed() < GITHUB_TOKEN_CACHE_TTL)
                .then(|| cached.token.clone())
        })
    })
}

fn cache_github_token(host: &str, scope: &CredentialCacheScope, token: &str) {
    if let Ok(mut cache) = GITHUB_TOKEN_CACHE.write() {
        *cache = Some(CachedGithubToken {
            host: host.to_string(),
            scope: scope.clone(),
            token: token.to_string(),
            cached_at: std::time::Instant::now(),
        });
    }
}

pub fn invalidate_github_token_cache() {
    if let Ok(mut cache) = GITHUB_TOKEN_CACHE.write() {
        *cache = None;
    }
}

/// VSCode's OAuth client ID for GitHub Copilot device flow.
/// This is the well-known client ID used by VS Code, OpenCode, and other tools.
pub const GITHUB_COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";

/// GitHub endpoints for Copilot auth
pub const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
pub const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
pub const COPILOT_TOKEN_URL: &str = "https://api.github.com/copilot_internal/v2/token";

/// Copilot API base URL
pub const COPILOT_API_BASE: &str = "https://api.githubcopilot.com";
pub const COPILOT_CONFIG_JSON_SOURCE_ID: &str = "copilot_config_json";
pub const COPILOT_HOSTS_AUTH_SOURCE_ID: &str = "copilot_hosts_json";
pub const COPILOT_APPS_AUTH_SOURCE_ID: &str = "copilot_apps_json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalCopilotAuthSource {
    ConfigJson,
    HostsJson,
    AppsJson,
    OpenCodeAuth,
    PiAuth,
}

impl ExternalCopilotAuthSource {
    pub fn source_id(self) -> &'static str {
        match self {
            Self::ConfigJson => COPILOT_CONFIG_JSON_SOURCE_ID,
            Self::HostsJson => COPILOT_HOSTS_AUTH_SOURCE_ID,
            Self::AppsJson => COPILOT_APPS_AUTH_SOURCE_ID,
            Self::OpenCodeAuth => crate::auth::external::OPENCODE_AUTH_JSON_SOURCE_ID,
            Self::PiAuth => crate::auth::external::PI_AUTH_JSON_SOURCE_ID,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ConfigJson => "GitHub Copilot CLI ~/.copilot/config.json",
            Self::HostsJson => "GitHub Copilot CLI hosts.json",
            Self::AppsJson => "GitHub Copilot apps.json",
            Self::OpenCodeAuth => "OpenCode auth.json",
            Self::PiAuth => "pi auth.json",
        }
    }

    pub fn path(self) -> PathBuf {
        match self {
            Self::ConfigJson => copilot_cli_dir().join("config.json"),
            Self::HostsJson => legacy_copilot_config_dir().join("hosts.json"),
            Self::AppsJson => legacy_copilot_config_dir().join("apps.json"),
            Self::OpenCodeAuth => crate::auth::external::ExternalAuthSource::OpenCode
                .path()
                .unwrap_or_default(),
            Self::PiAuth => crate::auth::external::ExternalAuthSource::Pi
                .path()
                .unwrap_or_default(),
        }
    }
}

/// Required headers for Copilot API requests
pub const EDITOR_VERSION: &str = "jcode/1.0";
pub const EDITOR_PLUGIN_VERSION: &str = "jcode/1.0";
pub const COPILOT_INTEGRATION_ID: &str = "vscode-chat";

/// Response from GitHub device code endpoint
#[derive(Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Response from GitHub access token endpoint
#[derive(Debug, Deserialize)]
pub struct AccessTokenResponse {
    pub access_token: Option<String>,
    pub token_type: Option<String>,
    pub scope: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

/// Response from Copilot token exchange endpoint
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CopilotTokenResponse {
    pub token: String,
    pub expires_at: i64,
}

/// Cached Copilot API token with expiry
#[derive(Debug, Clone)]
pub struct CopilotApiToken {
    pub token: String,
    pub expires_at: i64,
}

impl CopilotApiToken {
    pub fn is_expired(&self) -> bool {
        let now = chrono::Utc::now().timestamp();
        // Refresh 60 seconds before actual expiry
        now >= self.expires_at - 60
    }
}

/// Load a GitHub OAuth token from standard Copilot/CLI config locations.
///
/// Checks in order:
/// 1. COPILOT_GITHUB_TOKEN environment variable
/// 2. GH_TOKEN environment variable
/// 3. GITHUB_TOKEN environment variable
/// 4. Jcode-saved grants for the selected host
/// 5. ~/.copilot/config.json (official Copilot CLI plaintext fallback)
/// 6. ~/.config/github-copilot/hosts.json (legacy Copilot CLI)
/// 7. ~/.config/github-copilot/apps.json (legacy VS Code)
/// 8. trusted OpenCode/pi auth.json OAuth entries
/// 9. optional `gh auth token` fallback when JCODE_COPILOT_ALLOW_GH_AUTH_TOKEN=1
pub fn load_github_token() -> Result<String> {
    load_github_token_with_endpoints(&CopilotEndpoints::load()?)
}

pub fn load_github_token_with_endpoints(endpoints: &CopilotEndpoints) -> Result<String> {
    load_github_token_inner(endpoints, true)
}

fn load_github_token_inner(
    endpoints: &CopilotEndpoints,
    should_allow_gh_cli: bool,
) -> Result<String> {
    // Env vars first: cheap to read and they must win immediately when the
    // user changes them, so they are never served from (or shadowed by) the
    // file-source cache below.
    for env_key in ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(token) = std::env::var(env_key)
            && !token.trim().is_empty()
        {
            return Ok(token.trim().to_string());
        }
    }

    let scope = CredentialCacheScope::load()?;
    if let Some(token) = cached_github_token(&endpoints.host, &scope) {
        return Ok(token);
    }

    let hosts_path = ExternalCopilotAuthSource::HostsJson.path();
    // An explicit Jcode login wins over older, separately approved imports.
    if scope.permits(COPILOT_HOSTS_AUTH_SOURCE_ID, &hosts_path)
        && let Ok(token) = load_token_from_json_for_host(&hosts_path, &endpoints.host, true)
    {
        cache_github_token(&endpoints.host, &scope, &token);
        return Ok(token);
    }

    let config_path = ExternalCopilotAuthSource::ConfigJson.path();
    if scope.permits(COPILOT_CONFIG_JSON_SOURCE_ID, &config_path)
        && let Ok(token) = load_token_from_config_json_with_host(&config_path, endpoints)
    {
        cache_github_token(&endpoints.host, &scope, &token);
        return Ok(token);
    }

    if scope.permits(COPILOT_HOSTS_AUTH_SOURCE_ID, &hosts_path)
        && let Ok(token) = load_token_from_json_with_host(&hosts_path, &endpoints.host)
    {
        cache_github_token(&endpoints.host, &scope, &token);
        return Ok(token);
    }

    let apps_path = ExternalCopilotAuthSource::AppsJson.path();
    if scope.permits(COPILOT_APPS_AUTH_SOURCE_ID, &apps_path)
        && let Ok(token) = load_token_from_json_with_host(&apps_path, &endpoints.host)
    {
        cache_github_token(&endpoints.host, &scope, &token);
        return Ok(token);
    }

    if !endpoints.is_enterprise()
        && let Some(token) = crate::auth::external::load_copilot_oauth_token()
    {
        cache_github_token(&endpoints.host, &scope, &token);
        return Ok(token);
    }

    if should_allow_gh_cli
        && allow_gh_cli_fallback()
        && let Some(token) = load_token_from_gh_cli(&endpoints.host)
    {
        cache_github_token(&endpoints.host, &scope, &token);
        return Ok(token);
    }

    anyhow::bail!(
        "GitHub Copilot token not found. \
         Set COPILOT_GITHUB_TOKEN/GH_TOKEN/GITHUB_TOKEN, run `jcode login --provider copilot`, \
         or set JCODE_COPILOT_ALLOW_GH_AUTH_TOKEN=1 to explicitly reuse `gh auth token`."
    )
}

fn allow_gh_cli_fallback() -> bool {
    std::env::var("JCODE_COPILOT_ALLOW_GH_AUTH_TOKEN")
        .ok()
        .map(|value| {
            let value = value.trim();
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

fn copilot_env_token_present() -> bool {
    ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .any(|env_key| {
            std::env::var(env_key)
                .ok()
                .map(|token| !token.trim().is_empty())
                .unwrap_or(false)
        })
}

/// Return true when a recent `auth-test` proved the discovered Copilot token is
/// not exchangeable for a Copilot API token.
///
/// Copilot is unusual because a local GitHub OAuth token can exist while the
/// account is not entitled to Copilot, or the token is otherwise rejected by the
/// Copilot token service. Presence-only checks are still useful for explicit
/// diagnostics, but they must not cause startup/default-provider selection to
/// silently choose Copilot as a usable provider after a known token-exchange
/// failure. Environment tokens are treated as an explicit override because they
/// may be a newly supplied credential that is not represented by the saved
/// validation record.
pub fn validation_failure_blocks_auto_use() -> bool {
    if copilot_env_token_present() {
        return false;
    }

    let Some(record) = crate::auth::validation::get("copilot") else {
        return false;
    };
    if record.success {
        return false;
    }

    let age_ms = chrono::Utc::now()
        .timestamp_millis()
        .saturating_sub(record.checked_at_ms);
    if age_ms > FAILED_VALIDATION_AUTO_USE_TTL_MS {
        return false;
    }

    let summary = record.summary.to_ascii_lowercase();
    summary.contains("copilot token exchange failed")
        && (summary.contains("http 401")
            || summary.contains("http 403")
            || summary.contains("feature_flag_blocked")
            || summary.contains("resource not accessible"))
}

/// Check if Copilot credentials are available (without loading the full token)
pub fn has_copilot_credentials() -> bool {
    load_github_token().is_ok()
}

/// Fast local Copilot credential probe for startup-sensitive paths.
///
/// This intentionally avoids the `gh auth token` fallback because spawning the
/// GitHub CLI is too expensive for the fast auth snapshot.
pub fn has_copilot_credentials_fast() -> bool {
    CopilotEndpoints::load()
        .and_then(|endpoints| load_github_token_inner(&endpoints, false))
        .is_ok()
}

pub fn preferred_external_auth_source() -> Option<ExternalCopilotAuthSource> {
    let Ok(endpoints) = CopilotEndpoints::load() else {
        return None;
    };
    let enterprise = endpoints.is_enterprise();
    [
        ExternalCopilotAuthSource::ConfigJson,
        ExternalCopilotAuthSource::HostsJson,
        ExternalCopilotAuthSource::AppsJson,
        ExternalCopilotAuthSource::OpenCodeAuth,
        ExternalCopilotAuthSource::PiAuth,
    ]
    .into_iter()
    .filter(|source| {
        !enterprise
            || !matches!(
                source,
                ExternalCopilotAuthSource::OpenCodeAuth | ExternalCopilotAuthSource::PiAuth
            )
    })
    .find(|source| match source {
        ExternalCopilotAuthSource::OpenCodeAuth => {
            let path = source.path();
            path.exists()
                && !crate::auth::external::source_allowed(
                    crate::auth::external::ExternalAuthSource::OpenCode,
                )
                && crate::auth::external::source_has_copilot_oauth(
                    crate::auth::external::ExternalAuthSource::OpenCode,
                )
        }
        ExternalCopilotAuthSource::PiAuth => {
            let path = source.path();
            path.exists()
                && !crate::auth::external::source_allowed(
                    crate::auth::external::ExternalAuthSource::Pi,
                )
                && crate::auth::external::source_has_copilot_oauth(
                    crate::auth::external::ExternalAuthSource::Pi,
                )
        }
        _ => source.path().exists(),
    })
}

pub fn has_unconsented_external_auth() -> Option<ExternalCopilotAuthSource> {
    let source = preferred_external_auth_source()?;
    let allowed = match source {
        ExternalCopilotAuthSource::OpenCodeAuth => crate::auth::external::source_allowed(
            crate::auth::external::ExternalAuthSource::OpenCode,
        ),
        ExternalCopilotAuthSource::PiAuth => {
            crate::auth::external::source_allowed(crate::auth::external::ExternalAuthSource::Pi)
        }
        _ => crate::config::Config::external_auth_source_allowed_for_path(
            source.source_id(),
            &source.path(),
        ),
    };
    if allowed { None } else { Some(source) }
}

pub fn trust_external_auth_source(source: ExternalCopilotAuthSource) -> Result<()> {
    match source {
        ExternalCopilotAuthSource::OpenCodeAuth => {
            crate::auth::external::trust_external_auth_source(
                crate::auth::external::ExternalAuthSource::OpenCode,
            )?;
        }
        ExternalCopilotAuthSource::PiAuth => {
            crate::auth::external::trust_external_auth_source(
                crate::auth::external::ExternalAuthSource::Pi,
            )?;
        }
        _ => {
            crate::config::Config::allow_external_auth_source_for_path(
                source.source_id(),
                &source.path(),
            )?;
        }
    }
    super::AuthStatus::invalidate_cache();
    Ok(())
}

fn copilot_cli_dir() -> PathBuf {
    if let Ok(path) = std::env::var("JCODE_HOME") {
        return PathBuf::from(path).join("external").join(".copilot");
    }

    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".copilot")
}

fn legacy_copilot_config_dir() -> PathBuf {
    if let Ok(path) = std::env::var("JCODE_HOME") {
        return PathBuf::from(path)
            .join("external")
            .join(".config")
            .join("github-copilot");
    }

    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(xdg).join("github-copilot")
    } else if cfg!(windows) {
        let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_default();
            format!("{}/AppData/Local", home)
        });
        PathBuf::from(local_app_data).join("github-copilot")
    } else {
        let home = std::env::var("HOME").unwrap_or_default();
        PathBuf::from(home).join(".config").join("github-copilot")
    }
}

pub fn saved_hosts_path() -> PathBuf {
    legacy_copilot_config_dir().join("hosts.json")
}

#[cfg(test)]
fn load_token_from_config_json(path: &Path) -> Result<String> {
    load_token_from_config_json_with_host(path, &CopilotEndpoints::from_enterprise_url(None)?)
}

fn load_token_from_config_json_with_host(
    path: &Path,
    endpoints: &CopilotEndpoints,
) -> Result<String> {
    let path = crate::storage::validate_external_auth_file(path)?;
    let data = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let value: Value = serde_json::from_str(&data)
        .with_context(|| format!("Failed to parse {}", path.display()))?;
    let token = find_host_token(&value, &endpoints.host);
    token.ok_or_else(|| anyhow::anyhow!("No GitHub token found in {}", path.display()))
}

fn find_host_token(value: &Value, host: &str) -> Option<String> {
    if let Some(token) = value.as_object().and_then(|entries| {
        entries.iter().find_map(|(raw, entry)| {
            CopilotEndpoints::from_enterprise_url(Some(raw))
                .is_ok_and(|endpoints| endpoints.host == host)
                .then(|| find_token_in_value(entry))
                .flatten()
        })
    }) {
        return Some(token);
    }
    if let Some(auth) = value.get("auth")
        && let Some(token) = find_host_token(auth, host)
    {
        return Some(token);
    }
    if let Some(users) = value.get("logged_in_users").and_then(Value::as_array)
        && let Some(token) = users.iter().find_map(|entry| {
            let entry_host = entry.get("github_host").and_then(Value::as_str);
            // Legacy official CLI entries omit github_host for public GitHub.
            let matches = match entry_host {
                Some(raw) => CopilotEndpoints::from_enterprise_url(Some(raw))
                    .is_ok_and(|endpoints| endpoints.host == host),
                None => host == PUBLIC_GITHUB_HOST,
            };
            matches.then(|| find_token_in_value(entry)).flatten()
        })
    {
        return Some(token);
    }
    let scoped_host = value.get("github_host").and_then(Value::as_str);
    if scoped_host.is_some_and(|raw| {
        CopilotEndpoints::from_enterprise_url(Some(raw))
            .is_ok_and(|endpoints| endpoints.host == host)
    }) || (scoped_host.is_none() && host == PUBLIC_GITHUB_HOST)
    {
        // Only direct legacy token fields are unscoped. Never recursively select
        // another hostname's token from a mixed-host config object.
        for key in ["oauth_token", "token", "github_token", "access_token"] {
            if let Some(token) = value
                .get(key)
                .and_then(Value::as_str)
                .and_then(normalize_candidate_token)
            {
                return Some(token);
            }
        }
    }
    None
}

fn find_token_in_value(value: &Value) -> Option<String> {
    match value {
        Value::String(token) => normalize_candidate_token(token),
        Value::Array(items) => items.iter().find_map(find_token_in_value),
        Value::Object(map) => {
            for key in ["oauth_token", "token", "github_token", "access_token"] {
                if let Some(token) = map.get(key).and_then(find_token_in_value) {
                    return Some(token);
                }
            }
            map.values().find_map(find_token_in_value)
        }
        _ => None,
    }
}

fn normalize_candidate_token(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }

    if token.starts_with("gho_")
        || token.starts_with("ghu_")
        || token.starts_with("github_pat_")
        || token.starts_with("ghs_")
    {
        return Some(token.to_string());
    }

    None
}

fn load_token_from_gh_cli(host: &str) -> Option<String> {
    if !crate::auth::command_exists("gh") {
        return None;
    }

    let output = Command::new("gh")
        .args(["auth", "token", "--hostname", host])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let token = String::from_utf8(output.stdout).ok()?;
    normalize_candidate_token(&token)
}

/// Parse a Copilot config JSON file to extract the oauth_token.
/// Format: { "github.com": { "oauth_token": "gho_xxxx", "user": "..." } }
#[cfg(test)]
fn load_token_from_json(path: &Path) -> Result<String> {
    load_token_from_json_with_host(path, PUBLIC_GITHUB_HOST)
}

fn load_token_from_json_with_host(path: &Path, host: &str) -> Result<String> {
    load_token_from_json_for_host(path, host, false)
}

fn load_token_from_json_for_host(path: &Path, host: &str, saved_only: bool) -> Result<String> {
    let path = crate::storage::validate_external_auth_file(path)?;
    let data = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;

    let config: HashMap<String, HashMap<String, serde_json::Value>> =
        serde_json::from_str(&data)
            .with_context(|| format!("Failed to parse {}", path.display()))?;

    let token = select_preferred_token(&config, host, saved_only)
        .ok_or_else(|| anyhow::anyhow!("No oauth_token found in {}", path.display()))?;

    Ok(token.clone())
}

fn select_preferred_token<'a>(
    config: &'a HashMap<String, HashMap<String, serde_json::Value>>,
    selected_host: &str,
    saved_only: bool,
) -> Option<&'a String> {
    config
        .iter()
        .filter_map(|(host, value)| {
            if saved_only && value.get("jcode_saved").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            let token = match value.get("oauth_token") {
                Some(serde_json::Value::String(token)) if !token.is_empty() => token,
                _ => return None,
            };

            let normalized_host = if selected_host == PUBLIC_GITHUB_HOST {
                normalize_github_host_key(host)?
            } else {
                let key = host.trim().strip_prefix("https://").unwrap_or(host.trim());
                let key = key.trim_end_matches('/');
                let key = key
                    .strip_suffix(&format!(":{GITHUB_COPILOT_CLIENT_ID}"))
                    .unwrap_or(key);
                if !key.eq_ignore_ascii_case(selected_host) {
                    return None;
                }
                selected_host.to_string()
            };
            let raw_host = host.trim().to_ascii_lowercase();
            Some((
                if selected_host == PUBLIC_GITHUB_HOST {
                    github_host_priority(&raw_host, &normalized_host)
                } else {
                    u8::from(host.trim() != selected_host)
                },
                normalized_host,
                raw_host,
                token,
            ))
        })
        .min_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        })
        .map(|(_, _, _, token)| token)
}

fn github_host_priority(raw_host: &str, normalized_host: &str) -> u8 {
    if raw_host == "github.com" {
        0
    } else if normalized_host == "github.com" {
        1
    } else if raw_host == "api.github.com" {
        2
    } else if normalized_host == "api.github.com" {
        3
    } else {
        4
    }
}

fn normalize_github_host_key(host: &str) -> Option<String> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }

    let host = host
        .strip_prefix("https://")
        .or_else(|| host.strip_prefix("http://"))
        .unwrap_or(host)
        .trim_end_matches('/');
    let host = host.split('/').next().unwrap_or_default().trim();
    // GitHub's `apps.json` keys carry a client-id suffix
    // (`github.com:Iv1.b507a08c87ecfe98`), so the host must also be split on
    // ':' or valid credentials are silently discarded (issue #641).
    // `split` always yields at least one element, so this cannot lose the host.
    let host = host.split(':').next().unwrap_or(host).trim();
    let host = host.to_ascii_lowercase();

    if host == "github.com" || host == "api.github.com" || host.ends_with(".github.com") {
        Some(host)
    } else {
        None
    }
}

#[path = "copilot_login.rs"]
mod login;
pub use login::CopilotLogin;

/// Save a token for the configured host, preserving credentials for other hosts.
pub fn save_github_token(token: &str, username: &str) -> Result<()> {
    CopilotLogin::begin(None)?.finish(token, username)
}

/// Copilot account type - determines API base URL and available models
#[derive(Debug, Clone, PartialEq)]
pub enum CopilotAccountType {
    Individual,
    Business,
    Enterprise,
    Unknown,
}

impl std::fmt::Display for CopilotAccountType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CopilotAccountType::Individual => write!(f, "individual"),
            CopilotAccountType::Business => write!(f, "business"),
            CopilotAccountType::Enterprise => write!(f, "enterprise"),
            CopilotAccountType::Unknown => write!(f, "unknown"),
        }
    }
}

/// Information about the user's Copilot subscription
#[derive(Debug, Clone)]
pub struct CopilotSubscriptionInfo {
    pub account_type: CopilotAccountType,
    pub available_models: Vec<CopilotModelInfo>,
}

/// Model info from the Copilot /models endpoint
#[derive(Debug, Clone, Deserialize)]
pub struct CopilotModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub model_picker_enabled: bool,
    #[serde(default)]
    pub capabilities: Option<CopilotModelCapabilities>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CopilotModelCapabilities {
    #[serde(default)]
    pub limits: Option<CopilotModelLimits>,
    #[serde(default)]
    pub supports: Option<CopilotModelSupports>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CopilotModelSupports {
    /// Advertised reasoning effort levels, e.g. `["low","medium","high"]`.
    #[serde(default)]
    pub reasoning_effort: Option<Value>,
}

impl CopilotModelInfo {
    /// Reasoning effort levels advertised in the catalog, lowercased.
    /// Empty when the model does not advertise any.
    pub fn reasoning_efforts(&self) -> Vec<String> {
        let Some(Value::Array(levels)) = self
            .capabilities
            .as_ref()
            .and_then(|c| c.supports.as_ref())
            .and_then(|s| s.reasoning_effort.as_ref())
        else {
            return Vec::new();
        };
        levels
            .iter()
            .filter_map(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CopilotModelLimits {
    #[serde(default)]
    pub max_context_window_tokens: Option<usize>,
    #[serde(default)]
    pub max_output_tokens: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<CopilotModelInfo>,
}

/// Determine the best default model from the live Copilot catalog.
///
/// Uses the same flagship-first ranking and new-release auto-promotion as every
/// other provider's post-login selection, so the newest Claude/GPT flagship the
/// account can access wins (e.g. `claude-opus-5.5` over `claude-opus-4.6`) without
/// a code change per release. Picker-enabled models are preferred when the
/// catalog marks any, since the rest are often embeddings or internal ids.
/// Returns the Copilot catalog id (dot-separated), which is what the Copilot API
/// accepts. Falls back to Sonnet when nothing in the catalog is recognized.
pub fn choose_default_model(available_models: &[CopilotModelInfo]) -> String {
    let picker_enabled = available_models.iter().any(|m| m.model_picker_enabled);
    let candidates: Vec<&str> = available_models
        .iter()
        .filter(|m| !picker_enabled || m.model_picker_enabled)
        .map(|m| m.id.as_str())
        .collect();

    // Copilot ids are dot-separated (`claude-opus-4.6`); the shared ranking is
    // keyed on canonical hyphenated ids (`claude-opus-4-6`). Rank canonical
    // forms, then map the winner back to the original Copilot id.
    let canonical_of = |id: &str| -> String {
        jcode_provider_core::normalize_copilot_model_name(id)
            .map(str::to_string)
            .unwrap_or_else(|| {
                if id.starts_with("claude-") {
                    id.replace('.', "-")
                } else {
                    id.to_string()
                }
            })
    };
    let routes: Vec<crate::provider::ModelRoute> = candidates
        .iter()
        .filter(|id| id.starts_with("claude-") || id.starts_with("gpt-"))
        .map(|id| crate::provider::ModelRoute {
            model: canonical_of(id),
            provider: "Copilot".to_string(),
            api_method: "copilot".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        })
        .collect();
    let activation = crate::auth::lifecycle::AuthActivationResult {
        provider_id: Some("copilot".to_string()),
        ..Default::default()
    };
    if let Some(best) =
        crate::auth::lifecycle::provider_model_to_select_after_auth(&activation, None, &routes)
        && let Some(original) = candidates.iter().find(|id| canonical_of(id) == best)
    {
        return (*original).to_string();
    }

    let model_ids: Vec<&str> = available_models.iter().map(|m| m.id.as_str()).collect();
    if model_ids.contains(&"claude-sonnet-4.6") {
        "claude-sonnet-4.6".to_string()
    } else {
        candidates
            .first()
            .copied()
            .unwrap_or("claude-sonnet-4")
            .to_string()
    }
}

#[path = "copilot_protocol.rs"]
mod protocol;
pub use protocol::{
    exchange_github_token, exchange_github_token_with_endpoints, fetch_available_models,
    fetch_available_models_with_endpoints, fetch_github_username,
    fetch_github_username_with_endpoints, initiate_device_flow,
    initiate_device_flow_with_endpoints, poll_for_access_token,
    poll_for_access_token_with_endpoints, verify_copilot_credentials_live,
    verify_copilot_credentials_live_default,
};
#[cfg(test)]
pub(crate) use protocol::{token_exchange_backoff_ms, token_exchange_retryable_status};

#[cfg(test)]
#[path = "copilot_auth_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "copilot_enterprise_tests.rs"]
mod enterprise_tests;
