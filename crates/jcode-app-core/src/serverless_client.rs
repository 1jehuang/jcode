//! SSH-free HTTPS client for connecting any Jcode account user to the shared
//! multi-tenant `ServerlessGateway` (`jcode --serverless`).
//!
//! Flow:
//! 1. Load the user's Jcode account token (`jcode-subscription.env` / `JCODE_API_KEY`).
//! 2. Collect the user's own local BYOK provider credentials (never platform inference).
//! 3. Call `POST /v1/auth/exchange` to verify the Jcode account, import BYOK
//!    credentials into the out-of-process `AuthProxy` vault, and receive a 1-hour
//!    signed `X-Jcode-Tenant-Grant`.
//! 4. Send turns to `POST /v1/sessions/<id>/turn` authenticated with that grant.

use anyhow::{Context, Result};
use jcode_serverless::auth_proxy::GRANT_HEADER;
use std::collections::HashMap;
use std::io::{self, Write};
use std::time::Duration;

mod cancellation;
pub mod conversation;
mod credential_lifecycle;
mod exact_route;
mod routing_capability;
mod routing_catalog;
mod routing_consent;
mod routing_manifest;
mod usage_notice;

pub const DEFAULT_SERVERLESS_URL: &str = "https://runtime.jcode.sh";
pub const SERVERLESS_URL_ENV: &str = "JCODE_SERVERLESS_URL";

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GrantExchange {
    pub tenant_id: String,
    pub provider: String,
    pub grant: String,
    pub expires_in: u64,
    #[serde(default)]
    pub imported_providers: usize,
    #[serde(default)]
    pub stored_providers: Vec<String>,
}

pub const SERVERLESS_GRANT_ENV: &str = "JCODE_SERVERLESS_GRANT";
pub const SERVERLESS_PROVIDER_ENV: &str = "JCODE_SERVERLESS_PROVIDER";
pub const SERVERLESS_TENANT_ENV: &str = "JCODE_SERVERLESS_TENANT";
pub const SERVERLESS_STORED_PROVIDERS_ENV: &str = "JCODE_SERVERLESS_STORED_PROVIDERS";
/// Comma list of account-pool keys uploaded to the runtime vault, in slot
/// order: `claude:<label>` / `openai:<label>` for OAuth accounts,
/// `anthropic-api` / `openai-api` for API keys, else the bare provider name.
pub const SERVERLESS_VAULT_KEYS_ENV: &str = "JCODE_SERVERLESS_VAULT_KEYS";
/// Marks the running process as serverless-backed. `Session::create` reads it
/// to label new sessions, so it decides serverless-ness for whichever process
/// *creates* the session — the daemon, not the client that asked for it.
pub const SERVERLESS_RUNTIME_ENV: &str = "JCODE_SERVERLESS_RUNTIME";

/// Pin a replacement client to the current runtime instead of reapplying the
/// user's startup default. In particular, `--no-serverless` is not persisted
/// in the environment, so merely inheriting it loses the opt-out on reload.
pub fn reexec_runtime_arg() -> &'static str {
    runtime_arg_for(jcode_env::var(SERVERLESS_RUNTIME_ENV).ok().as_deref())
}

fn runtime_arg_for(runtime: Option<&str>) -> &'static str {
    crate::session_policy::reexec_runtime_arg(runtime.is_some_and(|value| !value.trim().is_empty()))
}

/// Every environment variable that makes a process serverless-backed.
///
/// These are process-global and inherited by children, so they have to be
/// cleared deliberately: a client that opts out, and the shared daemon it may
/// spawn, must not pick up serverless state from whatever launched them.
pub const SERVERLESS_SESSION_ENV: &[&str] = &[
    SERVERLESS_RUNTIME_ENV,
    SERVERLESS_GRANT_ENV,
    SERVERLESS_PROVIDER_ENV,
    SERVERLESS_TENANT_ENV,
    SERVERLESS_STORED_PROVIDERS_ENV,
    SERVERLESS_VAULT_KEYS_ENV,
    SERVERLESS_URL_ENV,
];

/// Drop inherited serverless state from this process, so sessions it creates
/// (and children it spawns) are plain local sessions.
pub fn clear_serverless_env() {
    for key in SERVERLESS_SESSION_ENV {
        crate::env::remove_var(key);
    }
}

/// Exchange the user's Jcode account token + local BYOK auths and populate the
/// process environment so the full Jcode TUI launches directly against the
/// serverless runtime.
pub async fn bootstrap_serverless_tui_env(
    gateway_url: &str,
    provider_arg: &str,
) -> Result<GrantExchange> {
    let account_token = crate::subscription_catalog::configured_api_key().ok_or_else(|| {
        anyhow::anyhow!(
            "No Jcode account token found. Sign in with `jcode login jcode` (or set JCODE_API_KEY) first."
        )
    })?;
    refresh_local_oauth_accounts().await;
    let (creds, vault_keys, api_slots) = collect_local_byok_upload();
    let norm = provider_arg.trim().to_ascii_lowercase();
    let provider = match norm.as_str() {
        "" | "auto" | "claude" | "anthropic" | "anthropic-api" => {
            if creds.contains_key("anthropic") || !creds.contains_key("openai") {
                "anthropic"
            } else {
                "openai"
            }
        }
        "openai" | "openai-api" => "openai",
        other => other,
    };
    let routing = routing_manifest::collect(&creds, &vault_keys, &api_slots);
    let fingerprint =
        routing_manifest::fingerprint(gateway_url, &account_token, provider, &creds, &routing);
    let ex = match load_cached_grant(&fingerprint, now_unix_s()) {
        Some(ex) => {
            // A downgrade or load-balanced legacy gateway must not revive an
            // otherwise fresh grant with unsafe account-routing semantics.
            routing_capability::require_routing_capability(
                &build_http_client(gateway_url)?,
                gateway_url,
            )
            .await?;
            ex
        }
        None => {
            let ex = exchange_grant_with_routing(
                gateway_url,
                &account_token,
                provider,
                creds,
                Some(routing),
            )
            .await?;
            store_cached_grant(&fingerprint, &ex, now_unix_s());
            ex
        }
    };
    crate::env::set_var(SERVERLESS_URL_ENV, gateway_url);
    crate::env::set_var(SERVERLESS_GRANT_ENV, &ex.grant);
    crate::env::set_var(SERVERLESS_PROVIDER_ENV, &ex.provider);
    crate::env::set_var(SERVERLESS_TENANT_ENV, &ex.tenant_id);
    crate::env::set_var(
        SERVERLESS_STORED_PROVIDERS_ENV,
        ex.stored_providers.join(","),
    );
    crate::env::set_var(SERVERLESS_VAULT_KEYS_ENV, vault_keys.join(","));
    Ok(ex)
}

/// Reuse a cached grant only while it has at least this long left, so a
/// session never starts on a grant about to expire.
const GRANT_CACHE_MIN_REMAINING_S: u64 = 15 * 60;

#[derive(serde::Deserialize, serde::Serialize)]
struct CachedGrant {
    fingerprint: String,
    expires_at: u64,
    exchange: GrantExchange,
}

fn now_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn grant_cache_path() -> Option<std::path::PathBuf> {
    crate::storage::jcode_dir()
        .ok()
        .map(|d| d.join("cloud").join("serverless-grant.json"))
}

/// Hash of everything the exchange depends on. Any change (other gateway,
/// account, provider, or a refreshed BYOK credential that must be re-imported
/// into the vault) misses the cache and forces a fresh exchange.
fn grant_cache_fingerprint(
    gateway_url: &str,
    account_token: &str,
    provider: &str,
    creds: &HashMap<String, String>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for part in [gateway_url.trim_end_matches('/'), account_token, provider] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    let mut keys: Vec<_> = creds.keys().collect();
    keys.sort();
    for k in keys {
        h.update(k.as_bytes());
        h.update([0]);
        h.update(creds[k].as_bytes());
        h.update([0]);
    }
    format!("{:x}", h.finalize())
}

fn cached_grant_if_fresh(
    cached: CachedGrant,
    fingerprint: &str,
    now: u64,
) -> Option<GrantExchange> {
    (cached.fingerprint == fingerprint
        && cached.expires_at > now.saturating_add(GRANT_CACHE_MIN_REMAINING_S))
    .then_some(cached.exchange)
}

fn load_cached_grant(fingerprint: &str, now: u64) -> Option<GrantExchange> {
    let bytes = std::fs::read(grant_cache_path()?).ok()?;
    let cached: CachedGrant = serde_json::from_slice(&bytes).ok()?;
    cached_grant_if_fresh(cached, fingerprint, now)
}

fn store_cached_grant(fingerprint: &str, ex: &GrantExchange, now: u64) {
    let Some(path) = grant_cache_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let cached = CachedGrant {
        fingerprint: fingerprint.to_string(),
        expires_at: now.saturating_add(ex.expires_in),
        exchange: ex.clone(),
    };
    if let Err(e) = crate::storage::write_json_secret(&path, &cached) {
        crate::logging::warn(&format!("could not cache serverless grant: {e}"));
    }
}

#[cfg(test)]
mod grant_cache_tests {
    use super::*;

    fn ex(expires_in: u64) -> GrantExchange {
        GrantExchange {
            tenant_id: "t".into(),
            provider: "anthropic".into(),
            grant: "g".into(),
            expires_in,
            imported_providers: 0,
            stored_providers: vec![],
        }
    }

    #[test]
    fn fresh_matching_grant_is_reused() {
        let c = CachedGrant {
            fingerprint: "f".into(),
            expires_at: 1000 + 3600,
            exchange: ex(3600),
        };
        assert!(cached_grant_if_fresh(c, "f", 1000).is_some());
    }

    #[test]
    fn nearly_expired_or_mismatched_grant_is_refetched() {
        let near = CachedGrant {
            fingerprint: "f".into(),
            expires_at: 1000 + 60,
            exchange: ex(3600),
        };
        assert!(cached_grant_if_fresh(near, "f", 1000).is_none());
        let other = CachedGrant {
            fingerprint: "f".into(),
            expires_at: 1000 + 3600,
            exchange: ex(3600),
        };
        assert!(cached_grant_if_fresh(other, "g", 1000).is_none());
    }

    #[test]
    fn fingerprint_changes_when_a_credential_rotates() {
        let mut creds = HashMap::new();
        creds.insert("anthropic".to_string(), "a".to_string());
        let before = grant_cache_fingerprint("https://x", "tok", "anthropic", &creds);
        creds.insert("anthropic".to_string(), "b".to_string());
        assert_ne!(
            before,
            grant_cache_fingerprint("https://x", "tok", "anthropic", &creds)
        );
        assert_eq!(
            grant_cache_fingerprint("https://x/", "tok", "anthropic", &creds),
            grant_cache_fingerprint("https://x", "tok", "anthropic", &creds)
        );
    }
}

mod exec_worker;

/// Provider backed by the remote multi-tenant `ServerlessGateway` so the full
/// local Jcode TUI can run turns seamlessly over HTTPS using `X-Jcode-Tenant-Grant`.
pub struct ServerlessGatewayProvider {
    gateway_url: String,
    grant: String,
    grant_lifecycle: Option<credential_lifecycle::GrantLifecycle>,
    /// The upstream model and credential route are one atomic session-local selection.
    selection: std::sync::Mutex<exact_route::Selection>,
    execution: exec_worker::ExecutionWorker,
    /// Vault account key the gateway reported for the latest turn.
    served_account: std::sync::Mutex<Option<String>>,
}

impl ServerlessGatewayProvider {
    pub fn from_env() -> Result<Self> {
        let gateway_url = jcode_env::var(SERVERLESS_URL_ENV)
            .unwrap_or_else(|_| DEFAULT_SERVERLESS_URL.to_string());
        let grant =
            jcode_env::var(SERVERLESS_GRANT_ENV).context("JCODE_SERVERLESS_GRANT is not set")?;
        let provider_name =
            jcode_env::var(SERVERLESS_PROVIDER_ENV).unwrap_or_else(|_| "anthropic".to_string());
        Ok(Self {
            grant_lifecycle: Some(credential_lifecycle::GrantLifecycle::new(
                gateway_url.clone(),
                grant.clone(),
                provider_name.clone(),
                jcode_env::var(SERVERLESS_TENANT_ENV)
                    .context("JCODE_SERVERLESS_TENANT is not set")?,
            )),
            gateway_url,
            grant,
            selection: std::sync::Mutex::new(routing_catalog::initial_selection(
                &provider_name,
                &Self::vault_provider_keys(),
            )),
            served_account: Default::default(),
            execution: exec_worker::ExecutionWorker::new(
                std::env::current_dir().context("cannot determine execution workspace")?,
            ),
        })
    }

    /// Return the uploaded provider keys for this session from the environment.
    /// Each entry is a pool key like `claude`, `claude:label`, `openai`,
    /// `openai:label`, `anthropic-api`, `openai-api`, `openrouter`, `gemini`.
    fn vault_provider_keys() -> Vec<String> {
        jcode_env::var(SERVERLESS_VAULT_KEYS_ENV)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Map a vault pool key to the api_method string used in model routes.
    fn pool_key_to_api_method(key: &str) -> String {
        let (base, label) = key
            .split_once(':')
            .map_or((key, None), |(base, label)| (base, Some(label)));
        match base {
            "claude" => label.map_or_else(
                || "claude-oauth".to_string(),
                |label| format!("claude-oauth@{label}"),
            ),
            "anthropic-api" => "anthropic-api-key".to_string(),
            "openai" => label.map_or_else(
                || "openai-oauth".to_string(),
                |label| format!("openai-oauth@{label}"),
            ),
            "openai-api" => "openai-api-key".to_string(),
            "openrouter" => "openrouter".to_string(),
            "gemini" => "gemini".to_string(),
            other => other.to_string(),
        }
    }

    /// A display-friendly label for a vault pool key.
    fn pool_key_display(key: &str) -> String {
        let base = key.split(':').next().unwrap_or(key);
        match base {
            "claude" => {
                if let Some(label) = key.split(':').nth(1) {
                    format!("Claude ({})", label)
                } else {
                    "Claude".to_string()
                }
            }
            "openai" => {
                if let Some(label) = key.split(':').nth(1) {
                    format!("OpenAI ({})", label)
                } else {
                    "OpenAI".to_string()
                }
            }
            "anthropic-api" => "Claude (API key)".to_string(),
            "openai-api" => "OpenAI (API key)".to_string(),
            "openrouter" => "OpenRouter".to_string(),
            "gemini" => "Gemini".to_string(),
            other => other.to_string(),
        }
    }
}

#[async_trait::async_trait]
impl crate::provider::Provider for ServerlessGatewayProvider {
    async fn complete(
        &self,
        messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        use crate::message::StreamEvent;
        let selection = self
            .selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (prompt, mut context) = conversation::prepare_turn(messages, _system)?;
        context.route = selection.route;
        context.allow_account_failover = selection.allow_account_failover;
        context.reasoning_effort = selection.reasoning_effort;
        let grant = match &self.grant_lifecycle {
            Some(lifecycle) => lifecycle.grant().await?,
            None => self.grant.clone(),
        };
        // Application affinity is bound by set_session_id. A provider resume token
        // is not a local session id and must never select an execution workspace.
        let sid = self
            .execution
            .ensure_ready_for_turn(&self.gateway_url, &grant)
            .await?;
        let (reply, served_account) = send_turn_detailed(
            &self.gateway_url,
            &sid,
            &grant,
            &selection.provider,
            &prompt,
            Some(context),
        )
        .await?;
        *self
            .served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = served_account;
        let events: Vec<Result<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta(reply)),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".to_string()),
            }),
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn set_session_id(&self, session_id: &str) {
        self.execution.set_session_id(session_id);
    }

    fn set_working_dir(&self, dir: &std::path::Path) {
        self.execution.set_working_dir(dir);
    }

    fn owns_agent_loop(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "serverless"
    }

    fn model(&self) -> String {
        let host = self
            .gateway_url
            .strip_prefix("https://")
            .or_else(|| self.gateway_url.strip_prefix("http://"))
            .unwrap_or(&self.gateway_url);
        let selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        selection
            .route
            .as_ref()
            .map(|route| route.model.clone())
            .unwrap_or_else(|| format!("{} ({host})", selection.provider))
    }

    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        let mut selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        let next = selection.select(model, &self.gateway_url)?;
        if selection.provider != next.provider
            || selection.route != next.route
            || selection.allow_account_failover != next.allow_account_failover
        {
            *self
                .served_account
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        *selection = next;
        Ok(())
    }

    fn oauth_account_label(&self) -> Option<String> {
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .account_label()
    }

    fn serving_account_key(&self) -> Option<String> {
        self.served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The cloud may fail over to another vault account, so report the one
    /// that actually served the last turn rather than the local active login.
    fn serving_oauth_account_label(&self) -> Option<String> {
        let served = self.serving_account_key();
        match served.as_deref().and_then(served_oauth_label) {
            Some(label) => Some(label),
            None if served.is_some() => None,
            None => self.oauth_account_label(),
        }
    }

    fn active_route_api_method(&self) -> Option<String> {
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .route
            .as_ref()
            .and_then(|route| route.api_method.clone())
    }

    fn reasoning_effort(&self) -> Option<String> {
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reasoning_effort
            .clone()
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        let normalized = effort.trim().to_ascii_lowercase();
        let effort = if normalized == "swarm" {
            "swarm"
        } else {
            jcode_provider_core::canonical_reasoning_effort(&normalized)
                .ok_or_else(|| anyhow::anyhow!("Invalid reasoning effort '{effort}'"))?
        };
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reasoning_effort = Some(effort.to_owned());
        Ok(())
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        let selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        jcode_provider_core::inferred_reasoning_efforts(
            Some(&selection.provider),
            selection.route.as_ref().map(|route| route.model.as_str()),
        )
    }

    fn active_explicit_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .explicit_credential()
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        use jcode_provider_core::ResolvedCredential;
        match self.serving_account_key().as_deref() {
            Some("anthropic-api" | "openai-api") => Some(ResolvedCredential::ApiKey),
            Some(key) if matches!(key.split(':').next(), Some("claude" | "openai")) => {
                Some(ResolvedCredential::Oauth)
            }
            Some(_) => None,
            None => self.active_explicit_credential(),
        }
    }

    fn available_models_display(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        self.model_routes()
            .into_iter()
            .map(|route| route.model)
            .filter(|model| seen.insert(model.clone()))
            .collect()
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        routing_catalog::routes(&Self::vault_provider_keys())
    }

    async fn prefetch_models(&self) -> Result<()> {
        routing_catalog::refresh(&Self::vault_provider_keys(), false).await
    }

    async fn refresh_model_catalog(&self) -> Result<crate::provider::ModelCatalogRefreshSummary> {
        let before_models = self.available_models_display();
        let before_routes = self.model_routes();
        routing_catalog::refresh(&Self::vault_provider_keys(), true).await?;
        Ok(crate::provider::summarize_model_catalog_refresh(
            before_models,
            self.available_models_display(),
            before_routes,
            self.model_routes(),
        ))
    }

    fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
        std::sync::Arc::new(Self {
            gateway_url: self.gateway_url.clone(),
            grant: self.grant.clone(),
            grant_lifecycle: self.grant_lifecycle.clone(),
            selection: std::sync::Mutex::new(
                self.selection
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            served_account: Default::default(),
            execution: self.execution.fork(),
        })
    }
}

fn is_raw_ip_https(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or(host);
    host.parse::<std::net::IpAddr>().is_ok()
}

fn build_http_client(gateway_url: &str) -> Result<reqwest::Client> {
    build_client(gateway_url, Some(Duration::from_secs(120)))
}

fn build_client(gateway_url: &str, deadline: Option<Duration>) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(30));
    if let Some(deadline) = deadline {
        builder = builder.timeout(deadline);
    }
    if is_raw_ip_https(gateway_url) {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder.build().context("failed to build HTTP client")
}

// Refresh before taking the upload snapshot, including inactive saved accounts.
// The high-level OAuth API serializes per account, reloads rotated tokens under
// its lock, guards permanent rejections, and persists successful refreshes.
const CLAUDE_BOOTSTRAP_REFRESH_MARGIN_MS: i64 = 300_000;
const CLAUDE_BOOTSTRAP_REFRESH_TIMEOUT: Duration = Duration::from_secs(20);

fn claude_bootstrap_refresh_needed(expires: i64, refresh: &str, now_ms: i64) -> bool {
    expires <= now_ms.saturating_add(CLAUDE_BOOTSTRAP_REFRESH_MARGIN_MS)
        && !refresh.trim().is_empty()
}

async fn refresh_local_oauth_accounts() {
    futures::join!(
        refresh_local_claude_accounts(),
        refresh_local_openai_accounts()
    );
}

async fn refresh_local_openai_accounts() {
    if provider_hidden("openai", &crate::config::config().provider.hidden_providers) {
        return;
    }
    let Ok(accounts) = crate::auth::codex::list_accounts() else {
        return;
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let candidates = accounts.into_iter().filter(|account| {
        claude_bootstrap_refresh_needed(
            account.expires_at.unwrap_or(0),
            &account.refresh_token,
            now_ms,
        )
    });
    refresh_bootstrap_accounts(
        candidates,
        CLAUDE_BOOTSTRAP_REFRESH_TIMEOUT,
        |account| async move {
            crate::auth::oauth::refresh_openai_tokens_for_account(
                &account.refresh_token,
                &account.label,
            )
            .await
            .map(|_| ())
        },
    )
    .await;
}

async fn refresh_local_claude_accounts() {
    // Hidden credentials must not trigger network activity either.
    if provider_hidden(
        "anthropic",
        &crate::config::config().provider.hidden_providers,
    ) {
        return;
    }
    let Ok(accounts) = crate::auth::claude::list_accounts() else {
        return;
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let candidates = accounts.into_iter().filter(|account| {
        claude_bootstrap_refresh_needed(account.expires, &account.refresh, now_ms)
    });
    refresh_bootstrap_accounts(
        candidates,
        CLAUDE_BOOTSTRAP_REFRESH_TIMEOUT,
        |account| async move {
            crate::auth::oauth::refresh_claude_tokens_for_account(&account.refresh, &account.label)
                .await
                .map(|_| ())
        },
    )
    .await;
}

async fn refresh_bootstrap_accounts<A, F, Fut>(
    accounts: impl IntoIterator<Item = A>,
    timeout: Duration,
    refresh: F,
) where
    F: Fn(A) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    // Independent accounts refresh concurrently, so a slow or broken account
    // cannot consume the startup budget for every other account. Failures never
    // delete credentials: collection reloads all successful and still-live ones.
    // Do not log OAuth errors, which can contain credential-bearing responses.
    use futures::StreamExt;
    futures::stream::iter(accounts)
        .map(|account| tokio::time::timeout(timeout, refresh(account)))
        .buffer_unordered(2)
        .for_each(|_| async {})
        .await;
}

fn oauth_upload_is_live(expires_at: Option<i64>, now_ms: i64) -> bool {
    expires_at.is_none_or(|expires_at| expires_at > now_ms)
}

/// Collect the user's local BYOK provider keys from environment variables and
/// saved local Jcode OAuth/auth files so they can be imported into the
/// out-of-process `AuthProxy` vault for this session. Platform inference is
/// never provided.
pub fn collect_local_byok_credentials() -> HashMap<String, String> {
    collect_local_byok_credentials_with_keys().0
}

/// Like [`collect_local_byok_credentials`], plus the account-pool key of each
/// uploaded slot in slot order (see [`SERVERLESS_VAULT_KEYS_ENV`]).
pub fn collect_local_byok_credentials_with_keys() -> (HashMap<String, String>, Vec<String>) {
    let (credentials, keys, _) = collect_local_byok_upload();
    (credentials, keys)
}

fn collect_local_byok_upload() -> (
    HashMap<String, String>,
    Vec<String>,
    std::collections::HashSet<String>,
) {
    let mut creds = HashMap::new();
    let mut api_slots = std::collections::HashSet::new();
    let mut keys: HashMap<String, String> = HashMap::new();
    // API keys are collected separately and appended after OAuth account
    // slots: an API key must not shadow the user's subscription accounts.
    let api_keys = local_byok_api_keys();
    // Saved multi-account logins: import a non-exhausted account as the
    // primary slot and the rest as `<provider>#N` alternates the runtime
    // rotates through on rate limits. Known-exhausted accounts go last.
    if let Ok(accounts) = crate::auth::claude::list_accounts() {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let usable: Vec<(String, String)> = accounts
            .into_iter()
            .filter(|a| a.expires > now_ms && !a.access.trim().is_empty())
            .map(|a| (a.label, a.access))
            .collect();
        insert_account_slots(
            &mut creds,
            &mut keys,
            "anthropic",
            "claude",
            crate::auth::claude::active_account_label(),
            usable,
            |label| {
                crate::usage::account_known_exhausted(
                    crate::usage::MultiAccountProviderKind::Anthropic,
                    label,
                )
            },
        );
    }
    if let Ok(accounts) = crate::auth::codex::list_accounts() {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let usable: Vec<(String, String)> = accounts
            .into_iter()
            .filter(|a| {
                !a.access_token.trim().is_empty() && oauth_upload_is_live(a.expires_at, now_ms)
            })
            .map(|a| (a.label, a.access_token))
            .collect();
        insert_account_slots(
            &mut creds,
            &mut keys,
            "openai",
            "openai",
            crate::auth::codex::active_account_label(),
            usable,
            |label| {
                crate::usage::account_known_exhausted(
                    crate::usage::MultiAccountProviderKind::OpenAI,
                    label,
                )
            },
        );
    }
    if !creds.contains_key("anthropic")
        && let Ok(c) = crate::auth::claude::load_credentials()
        && c.expires_at > chrono::Utc::now().timestamp_millis()
        && !c.access_token.trim().is_empty()
    {
        creds.insert("anthropic".to_string(), c.access_token);
        keys.insert("anthropic".to_string(), "claude".to_string());
    }
    if !creds.contains_key("openai")
        && let Ok(c) = crate::auth::codex::load_credentials()
        && oauth_upload_is_live(c.expires_at, chrono::Utc::now().timestamp_millis())
        && !c.access_token.trim().is_empty()
    {
        creds.insert("openai".to_string(), c.access_token);
        keys.insert("openai".to_string(), "openai".to_string());
    }
    if !creds.contains_key("gemini")
        && let Ok(t) = crate::auth::gemini::load_tokens()
        && !t.access_token.trim().is_empty()
    {
        creds.insert("gemini".to_string(), t.access_token);
    }
    for (provider, key) in api_keys {
        let pool_key = match provider.as_str() {
            "anthropic" | "openai" => format!("{provider}-api"),
            other => other.to_string(),
        };
        let slot = append_slot(&mut creds, &mut keys, &provider, key, pool_key);
        api_slots.insert(slot);
    }
    // Respect `[provider] hidden_providers`: never ship a hidden provider's
    // credentials to the runtime vault.
    let hidden = &crate::config::config().provider.hidden_providers;
    creds.retain(|slot, _| !provider_hidden(slot, hidden));
    let mut slots: Vec<&String> = creds.keys().collect();
    slots.sort_by_key(|slot| slot_order(slot));
    let ordered = slots
        .into_iter()
        .map(|slot| {
            keys.get(slot)
                .cloned()
                .unwrap_or_else(|| slot.split('#').next().unwrap_or(slot).to_string())
        })
        .collect();
    (creds, ordered, api_slots)
}

/// Use the same saved-key resolver as local providers, not just the process
/// environment. `/login` stores keys in config files without exporting them.
fn local_byok_api_keys() -> Vec<(String, String)> {
    [
        ("anthropic", "ANTHROPIC_API_KEY", "anthropic.env"),
        ("openai", "OPENAI_API_KEY", "openai.env"),
        ("openrouter", "OPENROUTER_API_KEY", "openrouter.env"),
        ("gemini", "GEMINI_API_KEY", "gemini.env"),
    ]
    .into_iter()
    .filter_map(|(provider, env_key, file)| {
        crate::provider_catalog::load_api_key_from_env_or_config(env_key, file)
            .map(|key| (provider.to_string(), key))
    })
    .collect()
}

/// Sort key: provider name, then slot index (primary = 1, `#N` = N).
fn slot_order(slot: &str) -> (String, usize) {
    match slot.split_once('#') {
        Some((base, n)) => (base.to_string(), n.parse().unwrap_or(usize::MAX)),
        None => (slot.to_string(), 1),
    }
}

/// Insert `secret` as the provider's primary slot, or as the next free
/// `<provider>#N` alternate when the primary is taken.
fn append_slot(
    creds: &mut HashMap<String, String>,
    keys: &mut HashMap<String, String>,
    provider: &str,
    secret: String,
    pool_key: String,
) -> String {
    let slot = if !creds.contains_key(provider) {
        provider.to_string()
    } else {
        let mut n = 2;
        while creds.contains_key(&format!("{provider}#{n}")) {
            n += 1;
        }
        format!("{provider}#{n}")
    };
    keys.insert(slot.clone(), pool_key);
    creds.insert(slot.clone(), secret);
    slot
}

fn provider_hidden(slot: &str, hidden: &[String]) -> bool {
    let base = slot.split('#').next().unwrap_or(slot);
    hidden.iter().any(|h| {
        let h = h.trim().to_ascii_lowercase();
        h == base || (h == "claude" && base == "anthropic")
    })
}

/// Order saved accounts (active first unless known exhausted, exhausted
/// last) and insert them as `provider`, `provider#2`, `provider#3`, ...
fn insert_account_slots(
    creds: &mut HashMap<String, String>,
    keys: &mut HashMap<String, String>,
    provider: &str,
    pool_provider: &str,
    active: Option<String>,
    accounts: Vec<(String, String)>,
    exhausted: impl Fn(&str) -> bool,
) {
    let mut ordered: Vec<(bool, bool, String, String)> = accounts
        .into_iter()
        .map(|(label, secret)| {
            let is_active = active.as_deref() == Some(label.as_str());
            (exhausted(&label), !is_active, label, secret)
        })
        .collect();
    // Stable: non-exhausted before exhausted, then active before others.
    ordered.sort_by_key(|(ex, not_active, _, _)| (*ex, *not_active));
    for (_, _, label, secret) in ordered {
        let pool_key = crate::auth::account_pool::account_key(pool_provider, Some(&label));
        append_slot(creds, keys, provider, secret, pool_key);
    }
}

#[cfg(test)]
mod account_slot_tests {
    use super::*;

    #[test]
    fn saved_api_keys_are_imported_and_environment_keeps_precedence() {
        let _lock = crate::storage::lock_test_env();
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (name, value) in &self.0 {
                    match value {
                        Some(value) => crate::env::set_var(name, value),
                        None => crate::env::remove_var(name),
                    }
                }
            }
        }
        let _restore = Restore(
            ["JCODE_HOME", "ANTHROPIC_API_KEY"]
                .into_iter()
                .map(|name| (name, jcode_env::var_os(name)))
                .collect(),
        );
        let home = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", home.path());
        crate::env::remove_var("ANTHROPIC_API_KEY");
        let config = crate::storage::app_config_dir().unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("anthropic.env"),
            "ANTHROPIC_API_KEY=saved-key\n",
        )
        .unwrap();
        let anthropic = || {
            local_byok_api_keys()
                .into_iter()
                .find(|(provider, _)| provider == "anthropic")
                .map(|(_, key)| key)
        };
        assert_eq!(anthropic().as_deref(), Some("saved-key"));
        crate::env::set_var("ANTHROPIC_API_KEY", "environment-key");
        assert_eq!(anthropic().as_deref(), Some("environment-key"));
    }

    #[test]
    fn exhausted_active_account_is_not_primary() {
        let mut creds = HashMap::new();
        let mut keys = HashMap::new();
        insert_account_slots(
            &mut creds,
            &mut keys,
            "anthropic",
            "claude",
            Some("main".into()),
            vec![
                ("main".into(), "A".into()),
                ("spare".into(), "B".into()),
                ("other".into(), "C".into()),
            ],
            |label| label == "main",
        );
        assert_eq!(creds["anthropic"], "B");
        assert_eq!(creds["anthropic#2"], "C");
        assert_eq!(creds["anthropic#3"], "A");
        assert_eq!(keys["anthropic"], "claude:spare");
        assert_eq!(keys["anthropic#3"], "claude:main");
    }

    #[test]
    fn healthy_active_account_stays_primary_and_hidden_filtered() {
        let mut creds = HashMap::new();
        let mut keys = HashMap::new();
        insert_account_slots(
            &mut creds,
            &mut keys,
            "anthropic",
            "claude",
            Some("main".into()),
            vec![("spare".into(), "B".into()), ("main".into(), "A".into())],
            |_| false,
        );
        assert_eq!(creds["anthropic"], "A");
        assert_eq!(creds["anthropic#2"], "B");
        assert!(provider_hidden("anthropic#2", &[" Claude ".into()]));
        assert!(!provider_hidden("openai", &["cursor".into()]));
        append_slot(
            &mut creds,
            &mut keys,
            "anthropic",
            "KEY".into(),
            "anthropic-api".into(),
        );
        assert_eq!(creds["anthropic#3"], "KEY");
        assert_eq!(keys["anthropic#3"], "anthropic-api");
        append_slot(
            &mut creds,
            &mut keys,
            "openai",
            "OKEY".into(),
            "openai-api".into(),
        );
        assert_eq!(creds["openai"], "OKEY");
        assert!(slot_order("anthropic#10") > slot_order("anthropic#3"));
    }
}

/// Exchange a Jcode account token (+ optional BYOK credentials) for a signed
/// `X-Jcode-Tenant-Grant` from `POST /v1/auth/exchange`.
pub async fn exchange_grant(
    gateway_url: &str,
    account_token: &str,
    provider: &str,
    credentials: HashMap<String, String>,
) -> Result<GrantExchange> {
    exchange_grant_with_routing(gateway_url, account_token, provider, credentials, None).await
}

/// Exchange credentials together with a local routing policy snapshot.
pub async fn exchange_grant_with_routing(
    gateway_url: &str,
    account_token: &str,
    provider: &str,
    credentials: HashMap<String, String>,
    routing: Option<jcode_provider_core::VaultRoutingManifest>,
) -> Result<GrantExchange> {
    let client = build_http_client(gateway_url)?;
    if routing.is_some() {
        routing_capability::require_routing_capability(&client, gateway_url).await?;
    }
    let url = format!("{}/v1/auth/exchange", gateway_url.trim_end_matches('/'));
    let mut body = serde_json::json!({
        "account_token": account_token,
        "provider": provider,
        "credentials": credentials,
    });
    // Cosmetic operator metadata, never an authentication or routing input.
    if let Some(email) = crate::provider_catalog::load_env_value_from_env_or_config(
        crate::subscription_catalog::JCODE_ACCOUNT_EMAIL_ENV,
        crate::subscription_catalog::JCODE_ENV_FILE,
    )
    .filter(|email| !email.trim().is_empty())
    {
        body["account_email"] = serde_json::Value::String(email.trim().to_owned());
    }
    if let Some(routing) = routing {
        let oauth_credentials =
            credential_lifecycle::collect_oauth_credentials(&credentials, &routing);
        if !oauth_credentials.is_empty() {
            body["oauth_credentials"] = serde_json::to_value(oauth_credentials)?;
        }
        body["routing"] = serde_json::to_value(routing)?;
    }
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("could not reach serverless gateway at {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp
            .text()
            .await
            .unwrap_or_else(|error| format!("<could not read error response: {error}>"));
        anyhow::bail!("auth exchange failed ({status}): {}", body.trim());
    }
    resp.json::<GrantExchange>()
        .await
        .context("invalid JSON from /v1/auth/exchange")
}

/// Execute a single turn on `POST /v1/sessions/<session_id>/turn`.
pub async fn send_turn(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    provider: &str,
    prompt: &str,
) -> Result<String> {
    send_turn_with_context(gateway_url, session_id, grant, provider, prompt, None).await
}

/// Execute a turn with native history, system override, and current attachments.
pub async fn send_turn_with_context(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    provider: &str,
    prompt: &str,
    context: Option<jcode_serverless::gateway::TurnContext>,
) -> Result<String> {
    send_turn_detailed(gateway_url, session_id, grant, provider, prompt, context)
        .await
        .map(|(reply, _)| reply)
}

/// OAuth label inside a vault account key (`claude:work` -> `work`). API-key
/// and unlabeled slots carry no saved OAuth account.
fn served_oauth_label(account_key: &str) -> Option<String> {
    let (prefix, label) = account_key.split_once(':')?;
    matches!(prefix, "claude" | "openai")
        .then(|| label.trim())
        .filter(|label| !label.is_empty())
        .map(str::to_string)
}

/// Like [`send_turn_with_context`], also returning the vault account key the
/// gateway reports as having served the turn.
async fn send_turn_detailed(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    provider: &str,
    prompt: &str,
    context: Option<jcode_serverless::gateway::TurnContext>,
) -> Result<(String, Option<String>)> {
    if context.is_some() {
        conversation::require_context_support(
            gateway_url,
            context
                .as_ref()
                .is_some_and(|context| context.route.is_some()),
            context.as_ref().is_some_and(|context| {
                context.allow_account_failover || context.reasoning_effort.is_some()
            }),
        )
        .await?;
    }
    // The gateway replies only after the agent finishes, including local tools.
    let client = build_client(gateway_url, None)?;
    let url = format!(
        "{}/v1/sessions/{session_id}/turn",
        gateway_url.trim_end_matches('/')
    );
    let turn_id = uuid::Uuid::new_v4().to_string();
    let _cancel = cancellation::register(&client, gateway_url, session_id, grant, &turn_id);
    anyhow::ensure!(
        !crate::turn_cancel_registry::active_turn_signals(session_id)
            .iter()
            .any(|signal| signal.is_set()),
        "turn cancelled before remote submission"
    );
    let resp = client
        .post(&url)
        .header(jcode_serverless::gateway::TURN_ID_HEADER, &turn_id)
        .header(GRANT_HEADER, grant)
        .json(&jcode_serverless::gateway::TurnRequest {
            prompt: prompt.to_string(),
            provider: provider.to_string(),
            context,
        })
        .send()
        .await
        .map_err(|error| {
            if error.is_connect() {
                anyhow::Error::new(error).context(format!("failed to connect to {url}"))
            } else {
                anyhow::Error::new(error)
                    .context("hosted turn outcome unknown: lost submission response")
            }
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp
            .text()
            .await
            .unwrap_or_else(|error| format!("<could not read error response: {error}>"));
        if let Some(prompt) = routing_consent::from_response(&body) {
            anyhow::bail!("{}", prompt.to_error_message());
        }
        if body.trim() == "turn execution or persistence failed: exact route account unavailable" {
            anyhow::bail!(
                "The selected serverless account is unavailable. Check its quota and vault connection in /account, or select another uploaded account in /model."
            );
        }
        let status = effective_turn_failure_status(status, &body);
        if let Some(notice) = usage_notice::from_response(status, &body) {
            // The next launch must reverify account entitlements after an
            // upgrade instead of reusing a still-fresh free-tier grant.
            if let Some(path) = grant_cache_path() {
                if let Err(error) = std::fs::remove_file(path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        crate::logging::warn(&format!(
                            "could not invalidate serverless grant cache: {error}"
                        ));
                    }
                }
            }
            anyhow::bail!("{notice}");
        }
        anyhow::bail!("turn failed ({status}): {}", body.trim());
    }
    let val: serde_json::Value = resp
        .json()
        .await
        .context("hosted turn outcome unknown: unreadable turn response")?;
    Ok((
        val["response"].as_str().unwrap_or("").to_string(),
        val["served_account"].as_str().map(str::to_string),
    ))
}

/// Older gateways wrapped every execution failure in HTTP 502. Recover the
/// explicit upstream BYOK 4xx status so connection recovery does not mask a
/// rate limit or dead credential while a runtime rollout is still in progress.
/// Do not reinterpret unrelated gateway failures or numbers in provider prose.
fn effective_turn_failure_status(status: reqwest::StatusCode, body: &str) -> reqwest::StatusCode {
    if status != reqwest::StatusCode::BAD_GATEWAY {
        return status;
    }
    let Some(detail) = body
        .trim()
        .strip_prefix("turn execution or persistence failed: ")
    else {
        return status;
    };
    let Some((_, upstream)) = detail.split_once(" BYOK error (") else {
        return status;
    };
    let Some((upstream, _)) = upstream.split_once(')') else {
        return status;
    };
    upstream
        .split_whitespace()
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .and_then(|code| reqwest::StatusCode::from_u16(code).ok())
        .filter(|code| code.is_client_error())
        .unwrap_or(status)
}

/// Run an interactive SSH-free serverless session for any signed-in Jcode
/// account user.
pub async fn run_interactive_session(
    gateway_url: &str,
    provider: &str,
    session_id: Option<String>,
) -> Result<()> {
    let account_token = crate::subscription_catalog::configured_api_key().ok_or_else(|| {
        anyhow::anyhow!(
            "No Jcode account token found. Run `jcode account login` first (free accounts supported)."
        )
    })?;
    refresh_local_oauth_accounts().await;
    let (creds, vault_keys, api_slots) = collect_local_byok_upload();
    let routing = routing_manifest::collect(&creds, &vault_keys, &api_slots);
    let provider = if provider.eq_ignore_ascii_case("auto") || provider.trim().is_empty() {
        "anthropic"
    } else {
        provider
    };

    let exch =
        exchange_grant_with_routing(gateway_url, &account_token, provider, creds, Some(routing))
            .await?;
    let session_id = session_id.unwrap_or_else(|| {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("sess_{ts}")
    });

    // Attach a reverse exec-worker so workspace tools execute on this machine.
    // It registers as a named execution environment (hostname, or
    // JCODE_EXEC_ENV_NAME), next to any others such as jcode-cloud.
    let worker_task = if gateway_url.starts_with("http://") || gateway_url.starts_with("https://") {
        let addr = gateway_url.to_string();
        let sid = session_id.clone();
        let grant = exch.grant.clone();
        let cwd =
            std::env::current_dir().context("could not determine reverse-worker workspace")?;
        Some(tokio::spawn(async move {
            if let Err(error) =
                crate::tool::remote_exec::connect_worker_to_gateway(&addr, &sid, &grant, Some(&cwd))
                    .await
            {
                crate::logging::warn(&format!("Reverse execution worker disconnected: {error}"));
            }
        }))
    } else {
        None
    };

    eprintln!(
        "Connected to Jcode Serverless Runtime ({gateway_url}) as tenant `{}` · session `{session_id}` · provider `{}` (imported {} BYOK key(s))",
        exch.tenant_id, exch.provider, exch.imported_providers
    );
    eprintln!("Type a prompt and press Enter (Ctrl-D or `/quit` to exit).");

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    loop {
        print!("\n> ");
        stdout.flush()?;
        let mut line = String::new();
        if stdin.read_line(&mut line)? == 0 {
            break;
        }
        let prompt = line.trim();
        if prompt.is_empty() {
            continue;
        }
        if prompt == "/quit" || prompt == "/exit" {
            break;
        }
        match send_turn(
            gateway_url,
            &session_id,
            &exch.grant,
            &exch.provider,
            prompt,
        )
        .await
        {
            Ok(reply) => println!("\n{reply}"),
            Err(err) => eprintln!("\nerror: {err}"),
        }
    }

    if let Some(task) = worker_task {
        task.abort();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_serverless::auth_proxy::TenantGrantSigner;
    use jcode_serverless::gateway::{
        AccountVerifier, GatewayHandlers, ServerlessGateway, TurnExecutor, TurnResult,
    };
    use jcode_serverless::{SecretString, TenantId};
    use std::sync::Arc;

    #[test]
    fn claude_bootstrap_refresh_selects_expired_and_near_expiry_accounts() {
        let now = 1_000_000;
        for expires in [0, now - 1, now, now + 299_999, now + 300_000] {
            assert!(claude_bootstrap_refresh_needed(expires, "refresh", now));
        }
        assert!(!claude_bootstrap_refresh_needed(
            now + 300_001,
            "refresh",
            now
        ));
        for refresh in ["", " \t"] {
            assert!(!claude_bootstrap_refresh_needed(now - 1, refresh, now));
        }
    }

    #[tokio::test]
    async fn claude_bootstrap_refresh_isolates_failure_and_bounds_wait() {
        let completed = std::sync::atomic::AtomicUsize::new(0);
        refresh_bootstrap_accounts([0, 1, 2], Duration::from_millis(10), |account| {
            let completed = &completed;
            async move {
                match account {
                    0 => anyhow::bail!("mock rejection"),
                    1 => std::future::pending::<Result<()>>().await,
                    _ => {
                        completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok(())
                    }
                }
            }
        })
        .await;
        assert_eq!(completed.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn expired_oauth_is_not_uploaded_after_refresh_failure() {
        assert!(oauth_upload_is_live(None, 1000));
        assert!(oauth_upload_is_live(Some(1001), 1000));
        assert!(!oauth_upload_is_live(Some(1000), 1000));
        assert!(!oauth_upload_is_live(Some(999), 1000));
    }

    #[tokio::test]
    async fn oauth_bootstrap_refresh_bounds_parallel_network_work() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        refresh_bootstrap_accounts(0..8, Duration::from_secs(1), |_| {
            let (active, peak, completed) = (&active, &peak, &completed);
            async move {
                let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(count, Ordering::SeqCst);
                tokio::task::yield_now().await;
                active.fetch_sub(1, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .await;
        assert_eq!(completed.load(Ordering::SeqCst), 8);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn reexec_runtime_mode_is_explicit_even_when_local() {
        for runtime in [None, Some(""), Some(" \t")] {
            assert_eq!(runtime_arg_for(runtime), "--no-serverless");
        }
        for runtime in [Some("serverless"), Some("runtime.jcode.sh")] {
            assert_eq!(runtime_arg_for(runtime), "--serverless");
        }
    }

    #[test]
    fn legacy_gateway_recovers_only_explicit_upstream_client_status() {
        use reqwest::StatusCode;
        for code in [400, 401, 402, 403, 404, 429] {
            let body = format!(
                "turn execution or persistence failed: Anthropic BYOK error ({code} upstream): rejected"
            );
            assert_eq!(
                effective_turn_failure_status(StatusCode::BAD_GATEWAY, &body).as_u16(),
                code
            );
            // The actual gateway status wins when it is not the legacy 502.
            assert_eq!(
                effective_turn_failure_status(StatusCode::UNAUTHORIZED, &body),
                StatusCode::UNAUTHORIZED
            );
        }
        for body in [
            "turn execution or persistence failed: connection reset at 14290ms",
            "turn execution or persistence failed: Anthropic BYOK error (529 overloaded): retry later",
            "turn execution or persistence failed: Anthropic BYOK error (429 incomplete",
            "turn execution or persistence failed: Anthropic BYOK error (not a status): rejected",
            "unrelated gateway page mentions Anthropic BYOK error (429 throttled)",
        ] {
            assert_eq!(
                effective_turn_failure_status(StatusCode::BAD_GATEWAY, body),
                StatusCode::BAD_GATEWAY,
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn legacy_gateway_rate_limit_is_not_reported_as_connection_failure() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buffer[..n]);
                if let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    if request.len() >= header_end + 4 + length {
                        break;
                    }
                }
            }
            let body = "turn execution or persistence failed: Anthropic BYOK error (429 Too Many Requests): This request would exceed your account's rate limit. Please try again later.";
            socket.write_all(format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).as_bytes()).await.unwrap();
        });
        let error = send_turn(&url, "s-legacy", "test-grant", "anthropic", "hello")
            .await
            .unwrap_err()
            .to_string();
        server.await.unwrap();
        assert!(
            error.starts_with("turn failed (429 Too Many Requests):"),
            "{error}"
        );
        assert!(!error.contains("502 Bad Gateway"), "{error}");
        assert!(error.contains("account's rate limit"));
        assert!(jcode_provider_core::classify_failover_error_message(&error).should_failover());
    }

    #[tokio::test]
    async fn ssh_free_client_exchanges_grant_and_runs_turn() {
        let dir = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("client-test-key"));
        let verifier: AccountVerifier = Arc::new(|tok| {
            Box::pin(async move {
                if tok == "jcode-free-user-token" {
                    TenantId::remote("free-user-42")
                } else {
                    anyhow::bail!("unauthorized")
                }
            })
        });
        let exec: TurnExecutor = Arc::new(|ctx, sid, req| {
            Box::pin(async move {
                Ok(TurnResult {
                    served_account: None,
                    context: None,
                    response: format!(
                        "tenant={} session={} echo={}",
                        ctx.tenant_id.as_key(),
                        sid,
                        req.prompt
                    ),
                })
            })
        });

        let gw = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            GatewayHandlers {
                turn_executor: Some(exec),
                worker_attach: None,
                account_verifier: Some(verifier),
                reload_handler: None,
                admin_token: None,
                max_turns_per_minute: None,
            },
        )
        .await
        .unwrap();

        let url = format!("http://{}", gw.addr());
        let exch = exchange_grant(&url, "jcode-free-user-token", "anthropic", HashMap::new())
            .await
            .unwrap();
        assert_eq!(exch.tenant_id, "free-user-42");

        let reply = send_turn(&url, "s-public", &exch.grant, "anthropic", "hello world")
            .await
            .unwrap();
        assert_eq!(
            reply,
            "tenant=free-user-42 session=s-public echo=hello world"
        );
    }
}

#[cfg(test)]
mod served_account_tests {
    #[test]
    fn served_oauth_label_extracts_only_oauth_labels() {
        assert_eq!(
            super::served_oauth_label("claude:work").as_deref(),
            Some("work")
        );
        assert_eq!(
            super::served_oauth_label("openai:fox").as_deref(),
            Some("fox")
        );
        assert_eq!(super::served_oauth_label("anthropic-api"), None);
        assert_eq!(super::served_oauth_label("claude"), None);
        assert_eq!(super::served_oauth_label("gemini:x"), None);
    }
}
