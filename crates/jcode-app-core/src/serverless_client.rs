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

// Missing optional configuration is normal. Never log malformed environment values.
fn optional_serverless_env(key: &str) -> Option<String> {
    match jcode_env::var(key) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            crate::logging::warn(&format!("Ignoring non-Unicode {key}"));
            None
        }
    }
}

/// Pin a replacement client to the current runtime instead of reapplying the
/// user's startup default. In particular, `--no-serverless` is not persisted
/// in the environment, so merely inheriting it loses the opt-out on reload.
pub fn reexec_runtime_arg() -> &'static str {
    runtime_arg_for(optional_serverless_env(SERVERLESS_RUNTIME_ENV).as_deref())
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
    let provider = inference::bootstrap_provider(&norm, &creds);
    // Worker-backed inference never uploads credentials, even on renewal.
    if provider == "worker" {
        conversation::require_context_support(gateway_url, false, false, true).await?;
        let ex = exchange_grant(gateway_url, &account_token, provider, HashMap::new()).await?;
        install_grant(gateway_url, &ex, &[]);
        return Ok(ex);
    }
    jcode_serverless::gateway::validate_byok_snapshot(&creds)?;
    let routing = routing_manifest::collect(&creds, &vault_keys, &api_slots);
    let fingerprint =
        routing_manifest::fingerprint(gateway_url, &account_token, provider, &creds, &routing)?;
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
    install_grant(gateway_url, &ex, &vault_keys);
    Ok(ex)
}

fn install_grant(gateway_url: &str, ex: &GrantExchange, vault_keys: &[String]) {
    crate::env::set_var(SERVERLESS_URL_ENV, gateway_url);
    crate::env::set_var(SERVERLESS_GRANT_ENV, &ex.grant);
    crate::env::set_var(SERVERLESS_PROVIDER_ENV, &ex.provider);
    crate::env::set_var(SERVERLESS_TENANT_ENV, &ex.tenant_id);
    crate::env::set_var(
        SERVERLESS_STORED_PROVIDERS_ENV,
        ex.stored_providers.join(","),
    );
    crate::env::set_var(SERVERLESS_VAULT_KEYS_ENV, vault_keys.join(","));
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
    match crate::storage::jcode_dir() {
        Ok(dir) => Some(dir.join("cloud").join("serverless-grant.json")),
        Err(_) => {
            crate::logging::warn("Serverless grant cache directory unavailable");
            None
        }
    }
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
    let bytes = match std::fs::read(grant_cache_path()?) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            crate::logging::warn("Could not read serverless grant cache");
            return None;
        }
    };
    let Ok(cached) = serde_json::from_slice(&bytes) else {
        crate::logging::warn("Invalid serverless grant cache; requesting a fresh grant");
        return None;
    };
    cached_grant_if_fresh(cached, fingerprint, now)
}

fn store_cached_grant(fingerprint: &str, ex: &GrantExchange, now: u64) {
    let Some(path) = grant_cache_path() else {
        return;
    };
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
#[path = "grant_cache_tests.rs"]
mod grant_cache_tests;

mod exec_worker;
mod inference;
pub(crate) use inference::bound_inference_provider;

/// Provider backed by the remote multi-tenant `ServerlessGateway` so the full
/// local Jcode TUI can run turns seamlessly over HTTPS using `X-Jcode-Tenant-Grant`.
pub struct ServerlessGatewayProvider {
    inference: Option<std::sync::Arc<dyn crate::provider::Provider>>,
    gateway_url: String,
    grant: String,
    grant_lifecycle: Option<credential_lifecycle::GrantLifecycle>,
    /// The upstream model and credential route are one atomic session-local selection.
    selection: std::sync::Mutex<exact_route::Selection>,
    execution: exec_worker::ExecutionWorker,
    /// Vault account key the gateway reported for the latest turn.
    served_account: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// The agent's soft interrupt queue, drained into the running remote turn.
    interrupts: std::sync::Mutex<Option<jcode_agent_runtime::SoftInterruptQueue>>,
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
            inference: None,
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
            interrupts: Default::default(),
            execution: exec_worker::ExecutionWorker::new(
                std::env::current_dir().context("cannot determine execution workspace")?,
            ),
        })
    }

    /// Return the uploaded provider keys for this session from the environment.
    /// Each entry is a pool key like `claude`, `claude:label`, `openai`,
    /// `openai:label`, `anthropic-api`, `openai-api`, `openrouter`, `gemini`.
    fn vault_provider_keys() -> Vec<String> {
        optional_serverless_env(SERVERLESS_VAULT_KEYS_ENV)
            .as_deref()
            .unwrap_or("")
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
    /// A login added or replaced a local account: push the new snapshot to the
    /// cloud vault now so the next turn does not hit a stale vault.
    fn on_auth_changed(&self) {
        if let Some(local) = &self.inference {
            return local.on_auth_changed();
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let gateway_url = self.gateway_url.clone();
        let provider = self
            .selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .provider
            .clone();
        handle.spawn(async move {
            if let Err(error) = reupload_local_vault(&gateway_url, &provider).await {
                crate::logging::warn(&format!(
                    "serverless: vault re-upload after login failed: {error:#}"
                ));
            }
        });
    }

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
        context.submitting_client_env = Some(self.execution.client_env.to_string());
        context.worker_owns_loop = self.inference.as_ref().is_some_and(|p| p.owns_agent_loop());
        context.route = match &self.inference {
            Some(local) => Some(jcode_serverless::gateway::TurnRoute {
                model: local.model(),
                api_method: local.active_route_api_method(),
            }),
            None => selection.route,
        };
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
        let binding = self
            .inference
            .as_ref()
            .map(|local| inference::Binding::new(&sid, local));
        context.inference_binding = binding.as_ref().map(|b| b.0.clone());
        // The gateway replies once the whole turn finishes. Stream live token
        // counters polled from the gateway meanwhile, then the final reply.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<StreamEvent>>();
        let gateway_url = self.gateway_url.clone();
        let served_account_slot = std::sync::Arc::clone(&self.served_account);
        let interleaves = self
            .interrupts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .map(InterleaveForwarder::new);
        tokio::spawn(async move {
            let _binding = binding;
            let interleaves_fwd = interleaves.clone();
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
            let forward_tx = tx.clone();
            let streamed = std::sync::Arc::new(std::sync::Mutex::new(LiveRelay::default()));
            let streamed_fwd = std::sync::Arc::clone(&streamed);
            let forward = tokio::spawn(async move {
                while let Some(p) = progress_rx.recv().await {
                    let p: jcode_serverless::gateway::LiveTurnProgress = p;
                    let events = streamed_fwd
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .advance(&p);
                    for event in events {
                        if let (Some(fwd), StreamEvent::SoftInterruptRelayed { content, .. }) =
                            (&interleaves_fwd, &event)
                        {
                            fwd.confirm(content);
                        }
                        if forward_tx.send(Ok(event)).is_err() {
                            return;
                        }
                    }
                    if p.input_tokens.is_none() && p.output_tokens.is_none() {
                        continue;
                    }
                    let event = StreamEvent::TokenUsage {
                        input_tokens: p.input_tokens,
                        output_tokens: p.output_tokens,
                        cache_read_input_tokens: None,
                        cache_creation_input_tokens: None,
                    };
                    if forward_tx.send(Ok(event)).is_err() {
                        return;
                    }
                }
            });
            let outcome = async {
                let first = send_turn_detailed(
                    &gateway_url,
                    &sid,
                    &grant,
                    &selection.provider,
                    &prompt,
                    Some(context.clone()),
                    Some(&progress_tx),
                    interleaves.as_ref(),
                )
                .await;
                match first {
                    // Another client of the same account replaced the tenant's vault
                    // snapshot. Re-upload this machine's current accounts once and retry,
                    // instead of asking the user to restart `jcode --serverless`.
                    Err(error) if is_missing_vault_account(&error) => {
                        crate::logging::warn(
                            "serverless: selected account missing from vault; re-uploading local accounts",
                        );
                        reupload_local_vault(&gateway_url, &selection.provider)
                            .await
                            .map_err(|reupload| {
                                if reupload.to_string() == NO_LOCAL_PROVIDER_ACCOUNT {
                                    return reupload;
                                }
                                error.context(format!(
                                    "automatic vault re-upload failed: {reupload:#}"
                                ))
                            })?;
                        send_turn_detailed(
                            &gateway_url,
                            &sid,
                            &grant,
                            &selection.provider,
                            &prompt,
                            Some(context),
                            Some(&progress_tx),
                            interleaves.as_ref(),
                        )
                        .await
                    }
                    other => other,
                }
            };
            // Dropping the stream (Stop, shutdown) abandons the request, as
            // dropping the old awaited future did.
            let outcome = tokio::select! {
                outcome = outcome => outcome,
                _ = tx.closed() => {
                    forward.abort();
                    if let Some(fwd) = &interleaves {
                        fwd.restore_unconfirmed();
                    }
                    return;
                }
            };
            drop(progress_tx);
            let _ = forward.await;
            // Interleaves the remote loop never reached go back to the local
            // queue and run as the next turn, as before forwarding existed.
            if let Some(fwd) = &interleaves {
                fwd.restore_unconfirmed();
            }
            match outcome {
                Ok((reply, served_account)) => {
                    *served_account_slot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = served_account;
                    let rest = streamed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .final_rest(reply);
                    if !rest.is_empty() {
                        let _ = tx.send(Ok(StreamEvent::TextDelta(rest)));
                    }
                    let _ = tx.send(Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }));
                }
                Err(error) => {
                    let _ = tx.send(Err(error));
                }
            }
        });
        Ok(Box::pin(
            tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
        ))
    }

    fn set_session_id(&self, session_id: &str) {
        if let Some(local) = &self.inference {
            local.set_session_id(session_id);
        }
        self.execution.set_session_id(session_id);
    }

    fn set_soft_interrupt_queue(&self, queue: jcode_agent_runtime::SoftInterruptQueue) {
        *self.interrupts.lock().unwrap_or_else(|e| e.into_inner()) = Some(queue);
    }

    fn set_working_dir(&self, dir: &std::path::Path) {
        if let Some(local) = &self.inference {
            local.set_working_dir(dir);
        }
        self.execution.set_working_dir(dir);
    }

    fn owns_agent_loop(&self) -> bool {
        true
    }

    fn relays_remote_agent_activity(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "serverless"
    }

    fn model(&self) -> String {
        if let Some(local) = &self.inference {
            return local.model();
        }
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
        if let Some(local) = &self.inference {
            return local.set_model(model);
        }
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
        if let Some(local) = &self.inference {
            return local.oauth_account_label();
        }
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .account_label()
    }

    fn serving_account_key(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.serving_account_key();
        }
        self.served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The cloud may fail over to another vault account, so report the one
    /// that actually served the last turn rather than the local active login.
    fn serving_oauth_account_label(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.serving_oauth_account_label();
        }
        let served = self.serving_account_key();
        match served.as_deref().and_then(served_oauth_label) {
            Some(label) => Some(label),
            None if served.is_some() => None,
            None => self.oauth_account_label(),
        }
    }

    fn active_route_api_method(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.active_route_api_method();
        }
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .route
            .as_ref()
            .and_then(|route| route.api_method.clone())
    }

    fn reasoning_effort(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.reasoning_effort();
        }
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reasoning_effort
            .clone()
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        if let Some(local) = &self.inference {
            return local.set_reasoning_effort(effort);
        }
        let normalized = effort.trim().to_ascii_lowercase();
        let mut selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        let levels = selection.available_efforts();
        anyhow::ensure!(
            levels.contains(&normalized.as_str()),
            "Invalid reasoning effort '{effort}'. Available: {}",
            levels.join(", ")
        );
        selection.reasoning_effort = Some(normalized);
        Ok(())
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        if let Some(local) = &self.inference {
            return local.available_efforts();
        }
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available_efforts()
    }

    fn active_explicit_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        if let Some(local) = &self.inference {
            return local.active_explicit_credential();
        }
        self.selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .explicit_credential()
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        if let Some(local) = &self.inference {
            return local.active_resolved_credential();
        }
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
        if let Some(local) = &self.inference {
            return local.available_models_display();
        }
        let mut seen = std::collections::HashSet::new();
        self.model_routes()
            .into_iter()
            .map(|route| route.model)
            .filter(|model| seen.insert(model.clone()))
            .collect()
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        if let Some(local) = &self.inference {
            return local.model_routes();
        }
        routing_catalog::routes(&Self::vault_provider_keys())
    }

    async fn prefetch_models(&self) -> Result<()> {
        if let Some(local) = &self.inference {
            return local.prefetch_models().await;
        }
        routing_catalog::refresh(&Self::vault_provider_keys(), false).await
    }

    async fn refresh_model_catalog(&self) -> Result<crate::provider::ModelCatalogRefreshSummary> {
        if let Some(local) = &self.inference {
            return local.refresh_model_catalog().await;
        }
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
            inference: self.inference.as_ref().map(|p| p.fork()),
            grant_lifecycle: self.grant_lifecycle.clone(),
            selection: std::sync::Mutex::new(
                self.selection
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            served_account: Default::default(),
            interrupts: Default::default(),
            execution: self.execution.fork(),
        })
    }
}

/// Turns gateway live progress into local stream events, rendering the remote
/// agent loop (text, reasoning, tool calls, tool results) like a local turn.
#[derive(Default)]
struct LiveRelay {
    /// Text forwarded from the legacy `text` field, before any event arrived.
    legacy_text: String,
    /// Live events already handled.
    events_seen: usize,
    /// Text received through events, including text already shown via `legacy_text`.
    event_text_len: usize,
    /// Assistant text shown since the last tool call. The gateway's final
    /// reply is the last assistant message, so it must extend this segment.
    segment: String,
    /// Whether any text was shown at all.
    shown_any: bool,
}

impl LiveRelay {
    fn advance(
        &mut self,
        p: &jcode_serverless::gateway::LiveTurnProgress,
    ) -> Vec<crate::message::StreamEvent> {
        use crate::message::StreamEvent;
        use jcode_serverless::gateway::LiveTurnEvent as L;
        let mut out = Vec::new();
        if self.events_seen == 0 && p.events.is_empty() {
            // Older gateway: only cumulative text is available.
            if p.text.len() > self.legacy_text.len()
                && p.text.starts_with(self.legacy_text.as_str())
                && p.text.is_char_boundary(self.legacy_text.len())
            {
                let delta = p.text[self.legacy_text.len()..].to_string();
                self.legacy_text.push_str(&delta);
                self.push_text(delta, &mut out);
            }
            return out;
        }
        for event in p.events.iter().skip(self.events_seen) {
            self.events_seen += 1;
            match event.clone() {
                L::Text { text } => {
                    // Drop the part already shown through the legacy field.
                    let start = self.event_text_len;
                    self.event_text_len += text.len();
                    let skip = self.legacy_text.len().saturating_sub(start).min(text.len());
                    if let Some(delta) = text.get(skip..)
                        && !delta.is_empty()
                    {
                        self.push_text(delta.to_string(), &mut out);
                    }
                }
                L::Reasoning { text } => out.push(StreamEvent::ThinkingDelta(text)),
                L::ReasoningDone { duration_secs } => out.push(StreamEvent::ThinkingDone {
                    duration_secs: duration_secs.unwrap_or_default(),
                }),
                L::ToolStart { id, name } => {
                    self.segment.clear();
                    out.push(StreamEvent::ToolUseStart { id, name });
                }
                L::ToolInput {
                    id: Some(id),
                    delta,
                } => out.push(StreamEvent::ToolInputDeltaFor { id, delta }),
                L::ToolInput { id: None, delta } => out.push(StreamEvent::ToolInputDelta(delta)),
                L::ToolExec { id } => out.push(StreamEvent::ToolUseEndFor { id }),
                L::ToolDone {
                    id,
                    output,
                    is_error,
                } => out.push(StreamEvent::ToolResult {
                    tool_use_id: id,
                    content: output,
                    is_error,
                }),
                L::Interleaved {
                    content,
                    client_ids,
                } => {
                    self.segment.clear();
                    out.push(StreamEvent::SoftInterruptRelayed {
                        content,
                        client_ids,
                    });
                }
            }
        }
        out
    }

    fn push_text(&mut self, delta: String, out: &mut Vec<crate::message::StreamEvent>) {
        self.segment.push_str(&delta);
        self.shown_any = true;
        out.push(crate::message::StreamEvent::TextDelta(delta));
    }

    /// The part of the final reply not yet shown live.
    fn final_rest(&mut self, reply: String) -> String {
        if !self.shown_any {
            return reply;
        }
        if let Some(rest) = reply.strip_prefix(self.segment.as_str()) {
            return rest.to_string();
        }
        if self.segment.trim() == reply.trim() {
            return String::new();
        }
        // The final reply diverged from the live text (e.g. a retry); append
        // it rather than lose content.
        format!("\n\n{reply}")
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
#[path = "account_slot_tests.rs"]
mod account_slot_tests;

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
    jcode_serverless::gateway::validate_byok_snapshot(&credentials)?;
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

/// Per-process count of hosted turns in flight, keyed by session.
mod in_flight {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    fn map() -> &'static Mutex<HashMap<String, usize>> {
        static MAP: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
        MAP.get_or_init(Default::default)
    }

    pub(super) struct Guard(String);
    impl Drop for Guard {
        fn drop(&mut self) {
            let mut map = map().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(count) = map.get_mut(&self.0) {
                *count -= 1;
                if *count == 0 {
                    map.remove(&self.0);
                }
            }
        }
    }

    /// Returns the guard and whether this is the only in-flight turn.
    pub(super) fn enter(session_id: &str) -> (Guard, bool) {
        let mut map = map().lock().unwrap_or_else(|e| e.into_inner());
        let count = map.entry(session_id.to_string()).or_default();
        *count += 1;
        (Guard(session_id.to_string()), *count == 1)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn only_sole_in_flight_turn_may_supersede() {
            let (first, sole) = super::enter("in-flight-test");
            assert!(sole);
            let (_second, sole) = super::enter("in-flight-test");
            assert!(!sole);
            drop(first);
            drop(_second);
            assert!(super::enter("in-flight-test").1);
        }
    }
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
    send_turn_detailed(
        gateway_url,
        session_id,
        grant,
        provider,
        prompt,
        context,
        None,
        None,
    )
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

// Only explicit plan titles belong in turn metadata. Picker titles can fall
// back to a lane name or other session content.
fn turn_plan_title(session_id: &str) -> Option<String> {
    // Session IDs can be supplied by the CLI and the todo store uses them as
    // filenames. Only look up IDs accepted by the gateway.
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    bounded_plan_title(crate::todo::load_plan(session_id).ok()?.title.as_deref())
}

fn bounded_plan_title(title: Option<&str>) -> Option<String> {
    let title = title?.trim();
    (!title.is_empty()).then(|| title[..title.floor_char_boundary(256)].to_owned())
}

const MISSING_VAULT_ACCOUNT: &str = "The selected account is missing from the cloud vault.";

/// Shown when a turn needs a provider credential but this machine has none.
/// Serverless turns run on the user's own Claude/ChatGPT login, so the only
/// fix is to sign in; "missing from the cloud vault" alone sent new users in
/// circles (some typed `jcode login` as a prompt).
const NO_LOCAL_PROVIDER_ACCOUNT: &str = "No AI provider account is signed in on this machine. Jcode serverless runs turns with your own Claude, ChatGPT, or API-key login: run `/login` (or `jcode login` in a terminal), then send your message again.";

fn is_missing_vault_account(error: &anyhow::Error) -> bool {
    error.to_string().starts_with(MISSING_VAULT_ACCOUNT)
}

/// Upload this machine's current signed-in accounts as the tenant's vault
/// snapshot, the same exchange `jcode --serverless` performs at launch.
async fn reupload_local_vault(gateway_url: &str, provider: &str) -> Result<()> {
    let account_token = crate::subscription_catalog::configured_api_key()
        .context("Local account sign-in required to re-upload credentials")?;
    refresh_local_oauth_accounts().await;
    let (creds, vault_keys, api_slots) = collect_local_byok_upload();
    anyhow::ensure!(!creds.is_empty(), "{NO_LOCAL_PROVIDER_ACCOUNT}");
    let routing = routing_manifest::collect(&creds, &vault_keys, &api_slots);
    exchange_grant_with_routing(gateway_url, &account_token, provider, creds, Some(routing))
        .await?;
    Ok(())
}

/// Like [`send_turn_with_context`], also returning the vault account key the
/// gateway reports as having served the turn.
#[allow(clippy::too_many_arguments)]
async fn send_turn_detailed(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    provider: &str,
    prompt: &str,
    context: Option<jcode_serverless::gateway::TurnContext>,
    progress: Option<
        &tokio::sync::mpsc::UnboundedSender<jcode_serverless::gateway::LiveTurnProgress>,
    >,
    interleaves: Option<&InterleaveForwarder>,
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
            provider == "worker",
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
    // If this process has no other turn in flight for the session, any turn
    // the gateway still runs for it is orphaned (our server reloaded while it
    // ran and nobody awaits it), so let the gateway supersede it instead of
    // rejecting the resumed turn with 409.
    let (_in_flight, supersede_stale) = in_flight::enter(session_id);
    let request = client
        .post(&url)
        .header(jcode_serverless::gateway::TURN_ID_HEADER, &turn_id)
        .header(
            jcode_serverless::gateway::SUPERSEDE_STALE_TURN_HEADER,
            if supersede_stale { "1" } else { "0" },
        )
        .header("x-jcode-client-os", std::env::consts::OS)
        .header("x-jcode-client-version", client_version_header())
        .header(jcode_serverless::gateway::STREAM_TURN_HEADER, "1")
        .header(GRANT_HEADER, grant)
        .json(&jcode_serverless::gateway::TurnRequest {
            prompt: prompt.to_string(),
            plan_title: turn_plan_title(session_id),
            provider: provider.to_string(),
            context,
        })
        .send();
    // Forward interleaves for the whole turn. With SSE the request future
    // resolves as soon as headers arrive, so the forwarder must outlive it and
    // keep running while the event stream is read.
    let forward = async {
        match interleaves {
            Some(fwd) => {
                fwd.run(&client, gateway_url, session_id, grant, &turn_id)
                    .await
            }
            None => std::future::pending().await,
        }
    };
    tokio::pin!(forward);
    let mut forward_done = false;
    let resp = match progress {
        Some(progress) => {
            let poll =
                poll_turn_progress(&client, gateway_url, session_id, grant, &turn_id, progress);
            tokio::pin!(request);
            tokio::pin!(poll);
            tokio::select! {
                resp = &mut request => resp,
                _ = &mut poll => request.await,
                _ = &mut forward => {
                    forward_done = true;
                    tokio::select! {
                        resp = &mut request => resp,
                        _ = &mut poll => request.await,
                    }
                }
            }
        }
        None => request.await,
    }
    .map_err(|error| {
        if error.is_connect() {
            anyhow::Error::new(error).context(format!("failed to connect to {url}"))
        } else {
            anyhow::Error::new(error)
                .context("hosted turn outcome unknown: lost submission response")
        }
    })?;
    let streamed = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));
    if streamed {
        let read = read_turn_events(resp, progress);
        tokio::pin!(read);
        let (status, body) = if forward_done {
            read.await?
        } else {
            tokio::select! {
                out = &mut read => out?,
                _ = &mut forward => read.await?,
            }
        };
        return turn_outcome(status, body);
    }
    let status = resp.status();
    let body = if status.is_success() {
        resp.text()
            .await
            .context("hosted turn outcome unknown: unreadable turn response")?
    } else {
        resp.text()
            .await
            .unwrap_or_else(|error| format!("<could not read error response: {error}>"))
    };
    turn_outcome(status, body)
}

/// Read a streaming turn response: forward live progress, then return the
/// terminal event's status and body, identical to a non-streaming reply.
async fn read_turn_events(
    resp: reqwest::Response,
    progress: Option<
        &tokio::sync::mpsc::UnboundedSender<jcode_serverless::gateway::LiveTurnProgress>,
    >,
) -> Result<(reqwest::StatusCode, String)> {
    use futures::StreamExt;
    let mut body = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut live = jcode_serverless::gateway::LiveTurnProgress::default();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.context("hosted turn outcome unknown: turn stream interrupted")?;
        buf.extend_from_slice(&chunk);
        while let Some(end) = buf.windows(2).position(|w| w == b"\n\n") {
            let frame: Vec<u8> = buf.drain(..end + 2).collect();
            let frame = String::from_utf8_lossy(&frame);
            for line in frame.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<serde_json::Value>(data.trim_start()) else {
                    continue;
                };
                match event["type"].as_str() {
                    Some("progress") => {
                        if let Some(text) = event["text"].as_str() {
                            live.text.push_str(text);
                        }
                        if let Some(events) = event.get("events") {
                            // Skip unknown kinds from newer gateways, keep the rest.
                            for item in events.as_array().into_iter().flatten() {
                                if let Ok(item) = serde_json::from_value(item.clone()) {
                                    live.events.push(item);
                                }
                            }
                        }
                        if let Some(n) = event["input_tokens"].as_u64() {
                            live.input_tokens = Some(n);
                        }
                        if let Some(n) = event["output_tokens"].as_u64() {
                            live.output_tokens = Some(n);
                        }
                        live.seq += 1;
                        if let Some(progress) = progress {
                            let _ = progress.send(live.clone());
                        }
                    }
                    Some("end") => {
                        let status = event["status"]
                            .as_str()
                            .and_then(|s| s.split_whitespace().next())
                            .and_then(|code| code.parse::<u16>().ok())
                            .and_then(|code| reqwest::StatusCode::from_u16(code).ok())
                            .unwrap_or(reqwest::StatusCode::BAD_GATEWAY);
                        let body = event["body"].as_str().unwrap_or_default().to_string();
                        return Ok((status, body));
                    }
                    _ => {}
                }
            }
        }
    }
    anyhow::bail!("hosted turn outcome unknown: turn stream ended without a result")
}

/// Interpret a finished turn's HTTP status and body.
fn turn_outcome(status: reqwest::StatusCode, body: String) -> Result<(String, Option<String>)> {
    if !status.is_success() {
        if let Some(prompt) = routing_consent::from_response(&body) {
            anyhow::bail!("{}", prompt.to_error_message());
        }
        if body.trim() == "turn execution or persistence failed: exact route account unavailable" {
            anyhow::bail!(
                "The selected serverless account is unavailable. Check its quota and vault connection in /account, or select another uploaded account in /model."
            );
        }
        let status = effective_turn_failure_status(status, &body);
        let missing_account = status == reqwest::StatusCode::CONFLICT
            && body.trim()
                == "turn execution or persistence failed: selected serverless account is not in the uploaded vault";
        let notice = usage_notice::from_response(status, &body);
        if missing_account || notice.is_some() {
            // A valid grant does not guarantee the tenant still has the same
            // vault inventory. Force the next launch to exchange local routes.
            if let Some(path) = grant_cache_path()
                && let Err(error) = std::fs::remove_file(path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::logging::warn(&format!(
                    "could not invalidate serverless grant cache: {error}"
                ));
            }
        }
        if missing_account {
            anyhow::bail!(
                "{MISSING_VAULT_ACCOUNT} Check that the intended account is signed in locally (`/login`). Jcode re-uploads local credentials automatically once per failed turn."
            );
        }
        if let Some(notice) = notice {
            anyhow::bail!("{notice}");
        }
        anyhow::bail!("turn failed ({status}): {}", body.trim());
    }
    let val: serde_json::Value = serde_json::from_str(&body)
        .context("hosted turn outcome unknown: unreadable turn response")?;
    Ok((
        val["response"].as_str().unwrap_or("").to_string(),
        val["served_account"].as_str().map(str::to_string),
    ))
}

/// Forwards user messages queued locally during a remote turn to the gateway,
/// which injects them at the remote agent's next safe point. Messages the
/// remote loop never confirms are restored to the local queue at turn end.
#[derive(Clone)]
struct InterleaveForwarder {
    queue: jcode_agent_runtime::SoftInterruptQueue,
    sent: std::sync::Arc<std::sync::Mutex<Vec<jcode_agent_runtime::SoftInterruptMessage>>>,
}

impl InterleaveForwarder {
    fn new(queue: jcode_agent_runtime::SoftInterruptQueue) -> Self {
        Self {
            queue,
            sent: Default::default(),
        }
    }

    fn take_user_messages(&self) -> Vec<jcode_agent_runtime::SoftInterruptMessage> {
        use jcode_agent_runtime::SoftInterruptSource as S;
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let (user, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|m| m.source == S::User);
        *queue = rest;
        user
    }

    fn requeue(&self, messages: Vec<jcode_agent_runtime::SoftInterruptMessage>) {
        if messages.is_empty() {
            return;
        }
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let rest = std::mem::take(&mut *queue);
        queue.extend(messages);
        queue.extend(rest);
    }

    /// Mark a forwarded message as injected by the remote loop.
    fn confirm(&self, content: &str) {
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        // The remote agent may merge several queued messages into one
        // injection, so confirm every forwarded message it contains.
        sent.retain(|m| !content.contains(m.content.as_str()));
    }

    fn restore_unconfirmed(&self) {
        let pending = std::mem::take(&mut *self.sent.lock().unwrap_or_else(|e| e.into_inner()));
        self.requeue(pending);
    }

    /// Forward queued messages until the gateway refuses one (turn finished
    /// or a gateway without interleave support), then return.
    async fn run(
        &self,
        client: &reqwest::Client,
        gateway_url: &str,
        session_id: &str,
        grant: &str,
        turn_id: &str,
    ) {
        let url = format!(
            "{}/v1/sessions/{session_id}/turns/{turn_id}/interleave",
            gateway_url.trim_end_matches('/')
        );
        let mut interval = tokio::time::interval(Duration::from_millis(150));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let mut pending = self.take_user_messages().into_iter();
            while let Some(message) = pending.next() {
                let response = client
                    .post(&url)
                    .header(GRANT_HEADER, grant)
                    .timeout(Duration::from_secs(10))
                    .json(&jcode_serverless::gateway::InterleaveRequest {
                        content: message.content.clone(),
                        images: message.images.clone(),
                        client_id: message.client_id.clone(),
                    })
                    .send()
                    .await;
                let accepted = matches!(&response, Ok(r) if r.status().is_success());
                if !accepted {
                    crate::logging::info(&format!(
                        "SERVERLESS_INTERLEAVE_REJECTED status={:?}; falling back to next turn",
                        response.as_ref().map(|r| r.status()).ok()
                    ));
                    let mut back = vec![message];
                    back.extend(pending);
                    self.requeue(back);
                    return;
                }
                crate::logging::info(&format!(
                    "SERVERLESS_INTERLEAVE_FORWARDED content_bytes={}",
                    message.content.len()
                ));
                self.sent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(message);
            }
        }
    }
}

/// Poll live token counters while the turn POST is open. Runs until the
/// caller drops it. Older gateways without the endpoint are polled quietly.
async fn poll_turn_progress(
    client: &reqwest::Client,
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    turn_id: &str,
    progress: &tokio::sync::mpsc::UnboundedSender<jcode_serverless::gateway::LiveTurnProgress>,
) {
    let url = format!(
        "{}/v1/sessions/{session_id}/turns/{turn_id}/progress",
        gateway_url.trim_end_matches('/')
    );
    let mut last_seq = 0;
    let mut misses = 0u32;
    let mut interval = tokio::time::interval(Duration::from_millis(150));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let response = client
            .get(&url)
            .header(GRANT_HEADER, grant)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        let snapshot = match response {
            Ok(r) if r.status().is_success() => r
                .json::<jcode_serverless::gateway::LiveTurnProgress>()
                .await
                .ok(),
            _ => None,
        };
        match snapshot {
            Some(snapshot) => {
                misses = 0;
                if snapshot.seq != last_seq {
                    last_seq = snapshot.seq;
                    if progress.send(snapshot).is_err() {
                        return;
                    }
                }
            }
            // The turn may not be registered yet, or the gateway predates the
            // endpoint. Back off instead of hammering an old gateway.
            None => {
                misses += 1;
                if misses > 10 {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }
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
    if let Some(raw) = upstream.split_whitespace().next()
        && let Ok(number) = raw.parse::<u16>()
        && let Ok(code) = reqwest::StatusCode::from_u16(number)
        && code.is_client_error()
    {
        code
    } else {
        status
    }
}

#[path = "serverless_client/interactive.rs"]
mod interactive;
pub use interactive::run_interactive_session;

#[cfg(test)]
#[path = "serverless_client_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "served_account_tests.rs"]
mod served_account_tests;

/// Version header with build provenance and the auto-update flag, computed once.
pub(crate) fn client_version_header() -> &'static str {
    static VALUE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VALUE.get_or_init(|| {
        jcode_build_meta::semver_with_provenance_flags(crate::update::should_auto_update())
    })
}
