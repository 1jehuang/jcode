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
use jcode_provider_core::{ExecutionEnvironment, SessionApiCost};
use jcode_serverless::auth_proxy::GRANT_HEADER;
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

mod cancellation;
pub mod client_view;
pub(crate) mod continuity;
pub use continuity::notice::known_reopen_status;
pub use continuity::{
    UNKNOWN_TOOL_OUTCOME, UNVERIFIED, pending_turn_id, unknown_turn_code, unknown_turn_warning,
    verified_history_refresh,
};
pub mod conversation;
mod credential_lifecycle;
pub mod daemon_pool;
use credential_lifecycle::reupload_local_vault;
pub use credential_lifecycle::{exchange_grant, exchange_grant_with_routing};
mod exact_route;
mod in_flight;
pub use in_flight::{HOSTED_BUSY, HostedTurnKey};
mod mobile_relay;
pub use mobile_relay::bootstrap_mobile_relay;
pub(crate) use mobile_relay::execution as mobile_execution;
pub(crate) use mobile_relay::mobile_models;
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
    daemon_pool::SOCKET_ENV,
    daemon_pool::PROVIDER_ENV,
    SERVERLESS_GRANT_ENV,
    SERVERLESS_PROVIDER_ENV,
    SERVERLESS_TENANT_ENV,
    SERVERLESS_STORED_PROVIDERS_ENV,
    SERVERLESS_VAULT_KEYS_ENV,
    mobile_relay::READ_ONLY,
    "JCODE_MOBILE_EXECUTION",
    "JCODE_MOBILE_GRANT_B64",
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
    crate::env::remove_var(mobile_relay::READ_ONLY);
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
        conversation::require_context_support(gateway_url, None, true).await?;
        let ex = exchange_grant(gateway_url, &account_token, provider, HashMap::new()).await?;
        install_grant(gateway_url, &ex, &[]);
        return Ok(ex);
    }
    // An empty *routed* snapshot is a logout in AuthProxy. A launch without
    // credentials must not revoke other sessions' logins for this tenant.
    anyhow::ensure!(!creds.is_empty(), "{NO_LOCAL_PROVIDER_ACCOUNT}");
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
mod handoff;
mod preflight;
mod prewarm;
use handoff::{NativeTurn, TurnOutcome};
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
    execution: std::sync::Arc<exec_worker::ExecutionWorker>,
    /// Display-only identity of the latest inference. Never used to select a route.
    serving: std::sync::Arc<std::sync::Mutex<live_relay::ServingState>>,
    /// The agent's soft interrupt queue, drained into the running remote turn.
    interrupts: std::sync::Mutex<Option<jcode_agent_runtime::SoftInterruptQueue>>,
}

pub async fn claim_feedback_invitation(session: &str) -> Result<bool> {
    anyhow::ensure!(
        crate::telemetry::is_enabled() && jcode_serverless::gateway::valid_session_id(session),
        "Invalid feedback request"
    );
    let url = optional_serverless_env(SERVERLESS_URL_ENV).context("Missing gateway URL")?;
    let provider = jcode_env::var(SERVERLESS_PROVIDER_ENV)?;
    let lifecycle = credential_lifecycle::GrantLifecycle::new(
        url.clone(),
        jcode_env::var(SERVERLESS_GRANT_ENV)?,
        provider.clone(),
        jcode_env::var(SERVERLESS_TENANT_ENV)?,
    );
    let request = build_client(&url, None)?
        .post(format!(
            "{}/v1/feedback/invite/{session}",
            url.trim_end_matches('/')
        ))
        .timeout(Duration::from_secs(10))
        .header(GRANT_HEADER, lifecycle.grant(&provider).await?);
    Ok(request.send().await?.error_for_status()?.json().await?)
}

impl ServerlessGatewayProvider {
    /// Return the uploaded provider keys for this session from the environment.
    /// Each entry is a pool key like `claude`, `claude:label`, `openai`,
    /// `openai:label`, `anthropic-api`, `openai-api`, `openrouter`, `gemini`.
    pub(crate) fn vault_provider_keys() -> Vec<String> {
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
    async fn prewarm(&self, _: &[crate::message::ToolDefinition], _: &str) {
        self.execution.warmup.subscribe(
            &self.gateway_url,
            self.grant_lifecycle.as_ref(),
            &self.lock_selection().provider,
        );
    }

    fn supports_video_input(&self) -> bool {
        if let Some(local) = &self.inference {
            return local.supports_video_input();
        }
        let selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        selection.provider == "openai"
            && selection
                .route
                .as_ref()
                .is_none_or(|route| crate::message::video::astra(&route.model))
    }

    /// A login added or replaced a local account: push the new snapshot to the
    /// cloud vault now so the next turn does not hit a stale vault.
    fn on_auth_changed(&self) {
        self.execution.clear_display();
        if mobile_relay::read_only() {
            return;
        }
        if let Some(local) = &self.inference {
            return local.on_auth_changed();
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let gateway_url = self.gateway_url.clone();
        let provider = self.lock_selection().provider.clone();
        handle.spawn(async move {
            if let Err(error) = reupload_local_vault(&gateway_url, &provider, None).await {
                crate::logging::warn(&format!(
                    "serverless: vault re-upload after login failed: {error:#}"
                ));
            }
        });
    }

    async fn complete(
        &self,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        _system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        use crate::message::StreamEvent;
        let (prompt, mut context) = conversation::prepare_turn(messages, _system)?;
        if let Some(local) = &self.inference {
            context.route = Some(inference::worker_turn_route(local.as_ref())?);
        }
        // Bind the stream to the selected route before any await. A later call
        // or route switch can invalidate it even during grant/worker setup.
        use live_relay::RelayItem;
        let (tx, rx) = tokio::sync::mpsc::channel::<RelayItem>(128);
        let (mut selection, stream, worker) = {
            let mut selected = self.lock_selection();
            if let Some(local) = &self.inference {
                let (stream, models, measured) = live_relay::worker_stream(self, rx);
                (selected.clone(), stream, Some((local, models, measured)))
            } else {
                // Commit the automatic model before taking the turn snapshot.
                // A turn-local promotion would revert on the next message.
                if std::mem::take(&mut selected.initial_model_pending)
                    && resume_session_id.is_none()
                    && !messages
                        .iter()
                        .any(|m| m.role == crate::message::Role::Assistant)
                {
                    routing_catalog::reconcile_first_turn(
                        &mut selected,
                        conversation::has_video(&context),
                    );
                }
                let stream = live_relay::serving_stream(self, &selected.provider, rx);
                (selected.clone(), stream, None)
            }
        };
        context.feedback_enabled = crate::telemetry::is_enabled();
        context.submitting_client_env = Some(self.execution.client_env.to_string());
        context.worker_owns_loop = self.inference.as_ref().is_some_and(|p| p.owns_agent_loop());
        context.worker_handles_tools = self
            .inference
            .as_ref()
            .is_some_and(|p| p.handles_tools_internally());
        context.allow_account_failover = selection.allow_account_failover
            && crate::config::Config::load()
                .provider
                .same_provider_account_failover;
        if self.inference.is_none() && selection.provider == "openai" {
            context.allow_model_fallback = Some(selection.allow_model_fallback);
        }
        context.retry_recoverable_rate_limits = selection.provider == "openai"
            || (selection.provider == "anthropic"
                && crate::config::config()
                    .provider
                    .anthropic_retry_recoverable_rate_limits);
        let grant = self.grant.clone();
        let grant_lifecycle = self.grant_lifecycle.clone();
        // Application affinity is bound by set_session_id. A provider resume token
        // is not a local session id and must never select an execution workspace.
        let execution = self.execution.clone();
        let (sid, generation, observation) = execution.observe_turn();
        let local_input = continuity::Tracking::current();
        // The gateway builds its own definitions. Only forward restrictions and the renderer marker.
        conversation::apply_tool_scope(&mut context, &sid, self.inference.as_deref())?;
        context.supports_inline_html = crate::tool::inline_html::enabled(&sid)
            && tools
                .iter()
                .any(|tool| tool.name == crate::tool::inline_html::NAME);
        let binding = worker.map(|(local, models, measured)| {
            (inference::Binding::new(&sid, local, models), measured)
        });
        context.inference_binding = binding.as_ref().map(|(b, _)| b.0.clone());
        // Stream turn events, with progress snapshots only for legacy gateways.
        let gateway_url = self.gateway_url.clone();
        let interleaves = self
            .interrupts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .map(InterleaveForwarder::new);
        tokio::spawn(async move {
            let _heartbeat = mobile_relay::heartbeat();
            let interleaves_fwd = interleaves.clone();
            let (progress_tx, mut progress_rx) = live_relay::progress_channel();
            let forward_tx = tx.clone();
            let streamed = std::sync::Arc::new(std::sync::Mutex::new(LiveRelay::default()));
            let streamed_fwd = std::sync::Arc::clone(&streamed);
            let local_session = sid.clone();
            let forward = tokio::spawn(async move {
                while let Some(p) = progress_rx.recv().await {
                    observation.progress(&p);
                    if matches!(p, Progress::Handoff)
                        && forward_tx.send(RelayItem::Reset).await.is_err()
                    {
                        return observation;
                    }
                    let events = streamed_fwd
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .progress(p, &local_session);
                    for mut event in events {
                        if let (
                            Some(fwd),
                            StreamEvent::SoftInterruptRelayed {
                                content,
                                display_role,
                                client_ids,
                                local_attachments,
                            },
                        ) = (&interleaves_fwd, &mut event)
                        {
                            local_attachments.0 =
                                fwd.confirm(content, display_role.as_deref(), client_ids);
                        }
                        if forward_tx.send(RelayItem::Event(Ok(event))).await.is_err() {
                            return observation;
                        }
                    }
                }
                observation
            });
            let outcome = async {
                if context.inference_binding.is_none() {
                    routing_catalog::repair_openai_default(&mut selection);
                    if context.allow_account_failover
                        && !mobile_relay::read_only()
                        && routing_catalog::restrict_model_denials(
                            &mut selection,
                            &Self::vault_provider_keys(),
                        )
                    {
                        context.allow_account_failover = false;
                    }
                    context.route = selection.route.take();
                }
                context.reasoning_effort = selection.reasoning_effort.take();
                let native = NativeTurn {
                    local_input: local_input.as_deref(),
                    execution: &execution,
                    generation,
                    grant_lifecycle: grant_lifecycle.as_ref(),
                    progress: &progress_tx,
                    interleaves: interleaves.as_ref(),
                };
                let first = send_turn_detailed(
                    &gateway_url,
                    &sid,
                    &grant,
                    &selection.provider,
                    &prompt,
                    Some(context.clone()),
                    Some(&native),
                )
                .await;
                match first {
                    // Another client of the same account replaced the tenant's vault
                    // snapshot. Re-upload this machine's current accounts once and retry,
                    // instead of asking the user to restart `jcode --serverless`.
                    Err(error)
                        if context.inference_binding.is_none()
                            && !mobile_relay::read_only()
                            && is_missing_vault_account(&error) =>
                    {
                        let _ = tx.send(RelayItem::Event(Ok(StreamEvent::StatusDetail {
                            detail:
                                "Message received. Checking the selected account before retrying…"
                                    .into(),
                        }))).await;
                        crate::logging::warn(
                            "serverless: selected account missing from vault; checking local accounts",
                        );
                        reupload_local_vault(&gateway_url, &selection.provider, Some((&context, &grant)))
                            .await
                            .map_err(|reupload| {
                                if reupload.to_string() == NO_LOCAL_PROVIDER_ACCOUNT || is_missing_vault_account(&reupload) {
                                    return reupload;
                                }
                                reupload.context(format!("{MISSING_VAULT_ACCOUNT} Automatic account sync failed. Check /login before sending again."))
                            })?;
                        let _ = tx
                            .send(RelayItem::Event(Ok(StreamEvent::StatusDetail {
                                detail: "Account synced. Retrying your message once…".into(),
                            })))
                            .await;
                        send_turn_detailed(
                            &gateway_url,
                            &sid,
                            &grant,
                            &selection.provider,
                            &prompt,
                            Some(context),
                            Some(&native),
                        )
                        .await
                    }
                    other => other,
                }
            };
            // Dropping the stream (Stop, shutdown) abandons the request, as
            // dropping the old awaited future did.
            let outcome = tokio::select! {
                biased;
                _ = tx.closed() => {
                    forward.abort();
                    return;
                }
                outcome = outcome => outcome,
            };
            drop(progress_tx);
            match forward.await {
                Ok(observation) => {
                    if let Ok(result) = &outcome {
                        observation.finish(result.session_api_cost);
                    }
                }
                // Never log the panic payload: the task handles private turn text.
                Err(_) => crate::logging::warn("Hosted turn progress task ended unexpectedly"),
            }
            // A terminal reply may overtake an injection event after stream
            // loss. Only the coordinator's explicit refusal can put a sent
            // interrupt back in the cancellable queue. The TUI holds the rest.
            match outcome {
                Ok(result) => {
                    if execution.generation() == generation {
                        execution.warmup.replenish(
                            &gateway_url,
                            grant_lifecycle.as_ref(),
                            &selection.provider,
                        );
                    }
                    live_relay::finish(&tx, result, &selection.provider, &streamed, binding).await;
                }
                Err(error) => {
                    if tx.send(RelayItem::Event(Err(error))).await.is_err() {
                        crate::logging::debug("Hosted turn stopped before error delivery");
                    }
                }
            }
        });
        Ok(stream)
    }

    fn set_session_id(&self, session_id: &str) {
        if let Some(local) = &self.inference {
            local.set_session_id(session_id);
        }
        // /clear and restore can reuse the provider. Preserve the user's
        // selected route but never carry a different session's receipt.
        if self.execution.set_session_id(session_id) {
            self.lock_serving().reset();
        }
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

    fn take_relayed_tool_images(
        &self,
        call: &crate::message::ToolCall,
        receipt: &str,
    ) -> Vec<crate::tool::ToolImage> {
        self.execution.take_images(call, receipt)
    }

    fn name(&self) -> &str {
        "serverless"
    }

    fn execution_machine(&self) -> Option<String> {
        self.execution.machine()
    }

    fn execution_environments(&self, session_id: &str) -> Option<Vec<ExecutionEnvironment>> {
        self.execution.environments(session_id)
    }

    fn session_api_cost(&self, session_id: &str) -> Option<SessionApiCost> {
        // Delegated inference has local receipt evidence, never a gateway bill.
        if self.inference.is_some() {
            return None;
        }
        self.execution.session_api_cost(session_id)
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
        let selection = self.lock_selection();
        selection
            .route
            .as_ref()
            .map(|route| route.model.clone())
            .unwrap_or_else(|| format!("{} ({host})", selection.provider))
    }

    fn serving_model(&self) -> Option<String> {
        // A bound provider may also be serving other sessions or swarm forks.
        // Only this call's consumed observation can identify its response.
        self.lock_serving().model.clone()
    }

    fn serving_auth_method(&self) -> Option<jcode_provider_core::ServingAuth> {
        self.lock_serving().auth_method
    }

    fn serving_provider(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return Some(local.display_name());
        }
        let selected = self.lock_selection();
        matches!(selected.provider.as_str(), "openai" | "anthropic")
            .then(|| selected.provider.clone())
    }

    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        if let Some(local) = &self.inference {
            local.set_model(model)?;
            self.lock_serving().reset();
            return Ok(());
        }
        let mut selection = self.lock_selection();
        let next = selection.select(model, &self.gateway_url)?;
        if selection.provider != next.provider
            || selection.route != next.route
            || selection.allow_account_failover != next.allow_account_failover
            || selection.allow_model_fallback != next.allow_model_fallback
        {
            self.lock_serving().reset();
        }
        *selection = next;
        Ok(())
    }

    fn set_onboarding_route(&self, selection: &crate::provider::RouteSelection) -> Result<()> {
        if let Some(local) = &self.inference {
            // Routing through set_model would pin the login-time default before
            // the worker has finished discovering models for this account.
            local.set_onboarding_route(selection)?;
            self.lock_serving().reset();
        } else {
            self.set_route_selection(selection)?;
            self.lock_selection().enable_model_fallback_for(
                &selection.model,
                Some(&selection.api_method),
                true,
            );
        }
        Ok(())
    }

    fn oauth_account_label(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.oauth_account_label();
        }
        self.lock_selection().account_label()
    }

    fn serving_account_key(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.serving_account_key();
        }
        self.lock_serving().account.clone()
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
            None if served.is_some() || self.lock_serving().started => None,
            None => self.oauth_account_label(),
        }
    }

    fn active_route_api_method(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.active_route_api_method();
        }
        self.lock_selection()
            .route
            .as_ref()
            .and_then(|route| route.api_method.clone())
    }

    fn automatic_account_failover(&self) -> bool {
        self.inference.is_none() && self.lock_selection().allow_account_failover
    }

    fn automatic_model_fallback(&self) -> bool {
        if let Some(local) = &self.inference {
            return local.automatic_model_fallback();
        }
        self.lock_selection().allow_model_fallback
    }

    fn set_automatic_model_fallback_for(&self, model: &str, method: Option<&str>) {
        if let Some(local) = &self.inference {
            return local.set_automatic_model_fallback_for(model, method);
        }
        self.lock_selection()
            .enable_model_fallback_for(model, method, false);
    }

    fn set_account_failover_for(&self, model: &str, method: &str, enabled: bool) -> bool {
        if self.inference.is_some() {
            return false;
        }
        let mut selected = self.lock_selection();
        if !selected.route.as_ref().is_some_and(|route| {
            route.model == model && route.api_method.as_deref() == Some(method)
        }) {
            return false;
        }
        selected.allow_account_failover = enabled;
        true
    }

    fn reasoning_effort(&self) -> Option<String> {
        if let Some(local) = &self.inference {
            return local.reasoning_effort();
        }
        self.lock_selection().effective_effort()
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        if let Some(local) = &self.inference {
            return local.set_reasoning_effort(effort);
        }
        let normalized = effort.trim().to_ascii_lowercase();
        let mut selection = self.lock_selection();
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
        self.lock_selection().available_efforts()
    }

    fn active_explicit_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        if let Some(local) = &self.inference {
            return local.active_explicit_credential();
        }
        self.lock_selection().explicit_credential()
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
            None if self.lock_serving().started => None,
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
        if mobile_relay::read_only() {
            return mobile_relay::routes();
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
        self.fork_relay(false)
    }

    fn fork_for_new_session(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
        self.fork_relay(daemon_pool::selected(&crate::server::socket_path()))
    }
}

impl ServerlessGatewayProvider {
    fn fork_relay(&self, fresh: bool) -> std::sync::Arc<Self> {
        // A long-lived relay outlives changes to account availability and
        // configured defaults. Only a new session should reselect. Resumes,
        // active turns and helper forks must keep their exact account pin.
        let selection = if fresh
            && self.inference.is_none()
            && let Some(provider) = optional_serverless_env(SERVERLESS_PROVIDER_ENV)
        {
            routing_catalog::initial_selection(&provider, &Self::vault_provider_keys())
        } else {
            self.lock_selection().clone()
        };
        std::sync::Arc::new(Self {
            gateway_url: self.gateway_url.clone(),
            grant: self.grant.clone(),
            inference: self.inference.as_ref().map(|p| {
                if fresh {
                    p.fork_for_new_session()
                } else {
                    p.fork()
                }
            }),
            grant_lifecycle: self.grant_lifecycle.clone(),
            selection: std::sync::Mutex::new(selection),
            serving: Default::default(),
            interrupts: Default::default(),
            execution: self.execution.fork(),
        })
    }
}

mod live_relay;
use live_relay::{LiveRelay, Progress, ProgressOffset, ProgressSender, served_oauth_label};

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
    } else {
        // Never redirect a grant or replay a turn POST behind the caller's back.
        builder = builder
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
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
    // Keep the active login as the failover source even when it is exhausted.
    // Only routing can check consent before choosing a healthier sibling.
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
    // The bare `openai` account key selects ChatGPT OAuth in the vault.
    // The generic Codex loader can also return a metered platform key.
    if !creds.contains_key("openai")
        && let Ok(c) = crate::auth::codex::load_oauth_credentials()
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
        ("openrouter", "OPENROUTER_API_KEY", "openrouter.env"),
        ("gemini", "GEMINI_API_KEY", "gemini.env"),
    ]
    .into_iter()
    .filter_map(|(provider, env_key, file)| {
        crate::provider_catalog::load_api_key_from_env_or_config(env_key, file)
            .map(|key| (provider.to_string(), key))
    })
    // Resolve a single OpenAI key from the environment, /login, or a
    // consented Codex auth.json, always through the metered slot path.
    .chain(
        crate::auth::codex::load_api_key_credentials()
            .ok()
            .map(|c| ("openai".to_string(), c.access_token)),
    )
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

/// Put the active login first if present, preserving saved order for all others.
fn insert_account_slots(
    creds: &mut HashMap<String, String>,
    keys: &mut HashMap<String, String>,
    provider: &str,
    pool_provider: &str,
    active: Option<String>,
    mut accounts: Vec<(String, String)>,
) {
    accounts.sort_by_key(|(label, _)| active.as_ref() != Some(label));
    for (label, secret) in accounts {
        let pool_key = crate::auth::account_pool::account_key(pool_provider, Some(&label));
        append_slot(creds, keys, provider, secret, pool_key);
    }
}

#[cfg(test)]
#[path = "account_slot_tests.rs"]
mod account_slot_tests;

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
    // Only the native provider owns a live, session-bound inference worker.
    anyhow::ensure!(
        !provider.trim().eq_ignore_ascii_case("worker"),
        jcode_provider_core::failover::MISSING_PROVIDER
    );
    send_turn_detailed(
        gateway_url,
        session_id,
        grant,
        provider,
        prompt,
        context,
        None,
    )
    .await
    .map(|result| result.response)
}

// Only explicit plan titles belong in turn metadata. Picker titles can fall
// back to a lane name or other session content.
fn turn_plan_title(session_id: &str) -> Option<String> {
    // Session IDs can be supplied by the CLI and the todo store uses them as
    // filenames. Only look up IDs accepted by the gateway.
    if !jcode_serverless::gateway::valid_session_id(session_id) {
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

/// Like [`send_turn_with_context`], also returning the gateway's display-only
/// serving account and model, when available.
async fn send_turn_detailed(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    provider: &str,
    prompt: &str,
    context: Option<jcode_serverless::gateway::TurnContext>,
    native: Option<&NativeTurn<'_>>,
) -> Result<handoff::FinishedTurn> {
    let request = jcode_serverless::gateway::TurnRequest {
        prompt: prompt.to_string(),
        plan_title: turn_plan_title(session_id),
        provider: provider.to_string(),
        context,
    };
    handoff::submit(gateway_url, session_id, grant, request, native).await
}

/// Read a streaming turn response: forward live progress, then return the
/// terminal event's status and body, identical to a non-streaming reply.
async fn read_turn_events(
    body: impl futures::io::AsyncRead + Unpin,
    progress: Option<&ProgressSender>,
    observed: &mut bool,
    offset: &mut ProgressOffset,
    sync_vault: impl std::future::Future<Output = ()>,
    can_lookup: bool,
) -> Result<(reqwest::StatusCode, String)> {
    use futures::io::{AsyncBufReadExt, BufReader};

    #[derive(serde::Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Event {
        Progress {
            text: Option<String>,
            served_account: Option<String>,
            served_model: Option<String>,
            execution_machine: Option<String>,
            #[serde(
                default,
                deserialize_with = "jcode_provider_core::deserialize_execution_environments"
            )]
            execution_environments: Option<Vec<ExecutionEnvironment>>,
            #[serde(
                default,
                deserialize_with = "jcode_provider_core::deserialize_session_api_cost"
            )]
            session_api_cost: Option<SessionApiCost>,
            #[serde(default)]
            seq: u64,
            #[serde(default)]
            vault_sync_requested: bool,
            #[serde(default)]
            silent_video_preview: bool,
            #[serde(default)]
            committed: bool,
            #[serde(default)]
            events: Vec<serde_json::Value>,
            worker_live:
                Option<std::collections::BTreeMap<String, crate::protocol::SwarmLiveStatus>>,
            input_tokens: Option<u64>,
            output_tokens: Option<u64>,
        },
        End {
            status: String,
            body: String,
        },
        #[serde(other)]
        Unknown,
    }

    // One data line per gateway frame. Wait for a complete blank-line
    // delimiter (LF or CRLF) before trusting an end event or handoff token.
    let mut reader = BufReader::new(body);
    let mut buffer = String::new();
    let mut pending = None;
    let mut sync_vault = Some(sync_vault);
    loop {
        buffer.clear();
        // The gateway sends a heartbeat every 15s even during long tools.
        // A lost route can leave TCP open without delivering EOF or an error.
        let read = reader.read_line(&mut buffer);
        if can_lookup {
            tokio::time::timeout(Duration::from_secs(60), read)
                .await
                .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        } else {
            read.await
        }
        .context("hosted turn outcome unknown: turn stream interrupted")?;
        // A close-delimited response can end mid-JSON without an I/O error.
        // Never parse a partial last line as an event or a terminal delimiter.
        let Some(line) = buffer.strip_suffix('\n') else {
            break;
        };
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(data) = line.strip_prefix("data:") {
            anyhow::ensure!(
                pending.is_none(),
                "hosted turn outcome unknown: ambiguous turn event"
            );
            pending = Some(
                serde_json::from_str::<Event>(data)
                    .context("hosted turn outcome unknown: malformed turn event")?,
            );
        }
        if !line.is_empty() {
            continue;
        }
        match pending.take() {
            Some(Event::Progress {
                text,
                served_account,
                served_model,
                execution_machine,
                execution_environments,
                session_api_cost,
                seq,
                vault_sync_requested,
                silent_video_preview,
                committed,
                events,
                worker_live,
                input_tokens,
                output_tokens,
            }) => {
                // Keep counters for the work/replay fence, never settlement.
                // A sparse delta may already describe the next request.
                let mut frame = jcode_serverless::gateway::LiveTurnProgress {
                    served_account,
                    served_model,
                    execution_machine,
                    execution_environments,
                    session_api_cost,
                    seq,
                    committed,
                    silent_video_preview,
                    input_tokens,
                    output_tokens,
                    ..Default::default()
                };
                let workers_changed = worker_live.is_some();
                if let Some(workers) = worker_live {
                    frame.worker_live = workers;
                }
                if let Some(text) = text {
                    frame.text = text;
                }
                // A new or malformed display event may represent work the
                // client cannot render. It is not permission to resubmit.
                for item in events {
                    match serde_json::from_value(item) {
                        Ok(event) => frame.events.push(event),
                        Err(_) => {
                            offset.skip_event();
                            *observed = true;
                        }
                    }
                }
                *observed = *observed || frame.observed_work();
                // Count only fully delimited frames, even for a caller that
                // consumes the stream without a display subscriber.
                let delta = offset.delta(frame, workers_changed);
                if let Some(progress) = progress {
                    let _ = progress.send(delta).await;
                }
                // Only the live, fully delimited SSE frame can request sync.
                // Receipts, polled progress, end events and tool text cannot.
                if vault_sync_requested
                    && *observed
                    && let Some(sync) = sync_vault.take()
                {
                    sync.await;
                }
            }
            Some(Event::End { status, body }) => {
                let code = status
                    .split_once(' ')
                    .map_or(status.as_str(), |(code, _)| code);
                let code = reqwest::StatusCode::from_bytes(code.as_bytes())
                    .context("hosted turn outcome unknown: malformed turn status")?;
                anyhow::ensure!(
                    (status == code.as_str() || status == code.to_string())
                        && !body.trim().is_empty(),
                    "hosted turn outcome unknown: malformed terminal event"
                );
                return Ok((code, body));
            }
            Some(Event::Unknown) => *observed = true,
            None => {}
        }
    }
    Err(io::Error::from(io::ErrorKind::UnexpectedEof))
        .context("hosted turn outcome unknown: turn stream ended without a result")
}

/// Interpret a finished turn's HTTP status and body.
fn turn_outcome(status: reqwest::StatusCode, body: String) -> Result<TurnOutcome> {
    if !status.is_success() {
        // Do not let a nested usage notice, consent payload or legacy BYOK
        // status turn a terminal receipt into a retry or a vault mutation.
        if crate::network_retry::hosted_turn_stop(&body).is_some() {
            anyhow::bail!("turn failed ({status}): {}", body.trim());
        }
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
                "{MISSING_VAULT_ACCOUNT} Check /login or select an available account with /model before sending again."
            );
        }
        if let Some(notice) = notice {
            anyhow::bail!("{notice}");
        }
        // An intermediary 5xx or a failure to save a completed response is
        // not a pre-connect failure. Never start another whole turn for it.
        if status.is_server_error()
            && (status != reqwest::StatusCode::BAD_GATEWAY
                || !body
                    .trim()
                    .starts_with("turn execution or persistence failed: "))
        {
            anyhow::bail!(
                "hosted turn outcome unknown: turn failed ({status}): {}",
                body.trim()
            );
        }
        anyhow::bail!("turn failed ({status}): {}", body.trim());
    }
    TurnOutcome::parse(status, &body)
}

/// Forwards user messages queued locally during a remote turn to the gateway,
/// which injects them at the remote agent's next safe point. Messages the
/// remote loop may have accepted must never appear unsent to cancel-by-id.
#[derive(Clone)]
struct InterleaveForwarder {
    queue: jcode_agent_runtime::SoftInterruptQueue,
    sent: Arc<std::sync::Mutex<Vec<Arc<jcode_agent_runtime::SoftInterruptMessage>>>>,
}

impl InterleaveForwarder {
    fn new(queue: jcode_agent_runtime::SoftInterruptQueue) -> Self {
        Self {
            queue,
            sent: Default::default(),
        }
    }

    fn take_user_message(&self) -> Option<jcode_agent_runtime::SoftInterruptMessage> {
        use jcode_agent_runtime::SoftInterruptSource as S;
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let index = queue
            .iter()
            .position(|m| matches!(m.source, S::User | S::JarvisUser))?;
        Some(queue.remove(index))
    }

    /// Move originals from the confirmed input to its local history event.
    /// Gateway progress carries only the receipt, never the media bytes.
    fn confirm(
        &self,
        content: &str,
        display_role: Option<&str>,
        client_ids: &[String],
    ) -> Vec<(String, String)> {
        use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptSource as S};
        let source =
            match crate::agent::Agent::relayed_display_role(content, display_role, client_ids) {
                None => S::User,
                Some(crate::session::StoredDisplayRole::JarvisUser) => S::JarvisUser,
                Some(_) => return Vec::new(),
            };
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        let same_source = |m: &SoftInterruptMessage| display_role.is_none() || m.source == source;
        let legacy = display_role.is_none() && client_ids.is_empty();
        // The remote loop joins adjacent captions with a blank line. Match the
        // entire group before draining: a prefix (even an empty caption) could
        // belong to another queued photo with no id of its own.
        let group = (0..sent.len()).find_map(|start| {
            let mut remaining = content;
            let mut ids = client_ids;
            for (index, m) in sent.iter().enumerate().skip(start) {
                if !same_source(m) {
                    return None;
                }
                if !legacy && let Some(id) = &m.client_id {
                    ids = ids.strip_prefix(std::slice::from_ref(id))?;
                }
                let suffix = remaining.strip_prefix(&m.content)?;
                if suffix.is_empty() {
                    return ids.is_empty().then_some(start..index + 1);
                }
                remaining = suffix.strip_prefix("\n\n")?;
            }
            None
        });
        if let Some(group) = group {
            return sent
                .drain(group)
                .flat_map(|m| Arc::unwrap_or_clone(m).images)
                .collect();
        }
        // If the gateway also injected input from elsewhere, only explicit
        // caller ids can safely identify our contribution to the receipt.
        let mut ids: std::collections::HashSet<_> = client_ids.iter().collect();
        sent.extract_if(.., |m| {
            same_source(m) && m.client_id.as_ref().is_some_and(|id| ids.remove(id))
        })
        .flat_map(|m| Arc::unwrap_or_clone(m).images)
        .collect()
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
        loop {
            // Subscribe before inspecting the queue. This also drains input
            // queued before the turn started or while it was handing off.
            let arrived = crate::wait_registry::user_input_arrived(session_id);
            while let Some(message) = self.take_user_message() {
                let request = client
                    .post(&url)
                    .header(GRANT_HEADER, grant)
                    .timeout(Duration::from_secs(10))
                    .json(&jcode_serverless::gateway::InterleaveRequest {
                        content: message.content.clone(),
                        display_role: Some(
                            if message.source
                                == jcode_agent_runtime::SoftInterruptSource::JarvisUser
                            {
                                "jarvis_user".into()
                            } else {
                                "user".into()
                            },
                        ),
                        images: message.images.clone(),
                        client_id: message.client_id.clone(),
                    });
                // A handoff may drop this future during send. Track the message
                // before awaiting, leaving later messages in the local queue.
                let content_bytes = message.content.len();
                let message = Arc::new(message);
                let sent = Arc::downgrade(&message);
                self.sent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(message);
                let Ok(response) = request.send().await else {
                    crate::logging::info("Hosted interleave delivery unconfirmed");
                    return;
                };
                if !response.status().is_success() {
                    // A 5xx, interrupted request or unrelated 409 can follow
                    // injection. Only restore the exact refused entry, never
                    // another pending input with identical text or images.
                    const REFUSED: &[u8] = b"turn not running";
                    if response.status() == reqwest::StatusCode::CONFLICT
                        && response.url().as_str() == url
                        && response.content_length() == Some(REFUSED.len() as u64)
                        && response.bytes().await.is_ok_and(|b| b.as_ref() == REFUSED)
                    {
                        let refused = self
                            .sent
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .pop_if(|m| std::sync::Weak::ptr_eq(&sent, &Arc::downgrade(m)));
                        if let Some(message) = refused {
                            self.queue
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(0, Arc::unwrap_or_clone(message));
                        }
                    }
                    return;
                }
                crate::logging::info(&format!(
                    "SERVERLESS_INTERLEAVE_FORWARDED content_bytes={content_bytes}"
                ));
            }
            arrived.await;
        }
    }
}

/// Compatibility for gateways that do not advertise streaming responses.
async fn poll_turn_progress(
    client: &reqwest::Client,
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    turn_id: &str,
    progress: &ProgressSender,
    observed: &mut bool,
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
            .header(jcode_serverless::gateway::SERVING_MODEL_HEADER, "1")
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
                *observed = *observed || snapshot.observed_work();
                misses = 0;
                if snapshot.seq > last_seq {
                    last_seq = snapshot.seq;
                    if progress.send(Progress::Snapshot(snapshot)).await.is_err() {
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
    if let Some(code) = jcode_provider_core::transport::native_http_status(detail)
        && let Ok(code) = reqwest::StatusCode::from_u16(code)
        && code.is_client_error()
    {
        return code;
    }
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
