//! Wires `jcode_serverless::gateway::ServerlessGateway` to the real `Agent`
//! loop and reverse-connected `remote_exec` workers.
//!
//! A local machine behind NAT connects outbound to
//! `POST /v1/sessions/<id>/worker` (`Upgrade: jcode-exec-worker`), and turns
//! sent to `POST /v1/sessions/<id>/turn` run the full `Agent` + `Registry`
//! loop, routing workspace tools (`bash`, `read`, `write`, `edit`,
//! `apply_patch`, `agentgrep`) back over that reverse connection.

use crate::agent::Agent;
use crate::provider::Provider;
use crate::session::Session;
use crate::tool::{Registry, remote_exec};
use anyhow::Result;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::{
    GatewayHandlers, ServerlessGateway, TurnExecutor, TurnRequest, TurnResult, WorkerAttachHandler,
};
use jcode_serverless::{TenantContext, TenantId};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

#[path = "serverless_runtime/conversation.rs"]
mod conversation;
#[path = "serverless_runtime/exact_route.rs"]
mod exact_route;
#[path = "serverless_runtime/native_transport.rs"]
mod native_transport;
#[path = "serverless_runtime/routing.rs"]
mod routing;

/// Missing optional configuration is normal, invalid Unicode is a configuration error.
fn optional_env(key: &str) -> Option<String> {
    match jcode_env::var(key) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            crate::logging::warn(&format!(
                "Invalid serverless configuration {key}: value is not Unicode"
            ));
            None
        }
    }
}

/// Factory that constructs the `Provider` for a given tenant and provider name.
pub type ProviderFactory =
    Arc<dyn Fn(&TenantContext, &str) -> Result<Arc<dyn Provider>> + Send + Sync>;

/// Namespace a session ID by tenant so two tenants using the same session ID
/// never collide in the shared runtime's worker pool.
pub fn scoped_session_id(tenant_id: &TenantId, session_id: &str) -> String {
    format!("{}::{}", tenant_id.as_key(), session_id)
}

/// Verifies a user's Jcode account token against `https://api.jcode.sh/v1/me`
/// (or `JCODE_API_BASE` if configured) and returns their canonical `TenantId`.
/// Any valid Jcode account (including free tier) is accepted; inference uses
/// the user's own BYOK credentials imported into `jcode-auth-proxy`.
pub fn jcode_account_verifier() -> jcode_serverless::gateway::AccountVerifier {
    account_verifier_with_storage(None)
}

fn account_verifier_with_storage(
    storage_root: Option<PathBuf>,
) -> jcode_serverless::gateway::AccountVerifier {
    let client = reqwest::Client::new();
    let api_base = optional_env(crate::subscription_catalog::JCODE_API_BASE_ENV)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::subscription_catalog::DEFAULT_JCODE_API_BASE.to_string());
    Arc::new(move |account_token| {
        let client = client.clone();
        let api_base = api_base.clone();
        let storage_root = storage_root.clone();
        Box::pin(async move {
            let me = crate::subscription_api::fetch_subscription_me_with(
                &client,
                &api_base,
                &account_token,
            )
            .await
            .map_err(|e| anyhow::anyhow!("Jcode account verification failed: {e}"))?;
            let tenant = TenantId::remote(me.account_id)?;
            if let Some(root) = storage_root {
                let store = jcode_serverless::TenantStore::for_tenant(&root, tenant.clone())?;
                let limit = me.serverless.map(|allowance| allowance.limit_seconds);
                tokio::task::spawn_blocking(move || {
                    jcode_serverless::gateway::set_verified_allowance(&store, limit)
                })
                .await??;
            }
            Ok(tenant)
        })
    })
}

/// Host-privileged tools that must never be exposed to multi-tenant serverless sessions.
pub const SERVERLESS_BLOCKED_TOOLS: &[&str] = &["selfdev", "desktop_selfdev", "debug_socket"];

/// Build a `Registry` safe for multi-tenant serverless execution (strips host-privileged
/// tools such as `selfdev`, `desktop_selfdev`, and `debug_socket`).
pub async fn serverless_registry(provider: Arc<dyn Provider>) -> Registry {
    let registry = Registry::new(provider).await;
    for tool in SERVERLESS_BLOCKED_TOOLS {
        registry.unregister(tool).await;
    }
    registry
        .register(
            "env".to_string(),
            Arc::new(crate::tool::env::EnvTool::new()),
        )
        .await;
    registry
}

/// Per-tenant BYOK provider that resolves the caller's own credential from the
/// out-of-process `jcode-auth-proxy` on each turn and calls the upstream model
/// API directly. The shared runtime holds ZERO static provider credentials.
struct ByokTenantProvider {
    proxy_endpoint: String,
    grant: String,
    provider_name: String,
    client: reqwest::Client,
    native_endpoint: Option<String>,
    routing_state: Arc<std::sync::Mutex<routing::RoutingState>>,
    exact_route: std::sync::Mutex<Option<exact_route::ExactRoute>>,
    reasoning_effort: std::sync::RwLock<Option<String>>,
    allow_account_failover: std::sync::atomic::AtomicBool,
    /// Account key of the vault route that served the latest request.
    served_account: Arc<std::sync::Mutex<Option<String>>>,
}

/// Only account-specific quota/auth failures can benefit from rotating the
/// same provider. Context-size and transport errors cannot.
fn byok_error_should_rotate(error: &anyhow::Error) -> bool {
    if native_transport::is_transport_error(error) {
        return false;
    }
    jcode_provider_core::classify_failover_error_message(&format!("{error:#}"))
        .should_mark_provider_unavailable()
}

fn byok_failure_cooldown(error: &anyhow::Error) -> std::time::Duration {
    // Match the local account router's five-minute runtime cooldown unless
    // the provider supplied a more precise reset hint.
    jcode_provider_core::retry_after::retry_after_from_error(error)
        .unwrap_or(std::time::Duration::from_secs(5 * 60))
}

fn require_supported_byok_provider(provider: &str) -> Result<()> {
    anyhow::ensure!(
        matches!(provider, "anthropic" | "openai"),
        "unsupported serverless BYOK provider `{provider}`"
    );
    Ok(())
}

/// Request-local vault snapshot. No refresh token is ever exposed to the
/// shared runtime; OAuth lifecycle and rotation remain in AuthProxy.
struct TenantCredential {
    secret: String,
    oauth: bool,
    account_id: Option<String>,
    slot: String,
    routing_revision: Option<u64>,
}

/// The manifest's stable identity is authoritative, including old OAuth
/// imports that predate expiry/id-token metadata in the vault.
fn account_oauth_mode(provider: &str, account_key: &str) -> Result<bool> {
    if account_key == format!("{provider}-api") {
        return Ok(false);
    }
    let prefix = if provider == "anthropic" {
        "claude"
    } else {
        "openai"
    };
    anyhow::ensure!(
        account_key == prefix || account_key.starts_with(&format!("{prefix}:")),
        "unsupported credential identity in vault routing manifest"
    );
    Ok(true)
}

fn initial_auth_rejection(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}").to_ascii_lowercase();
    // Inspect the native transport's HTTP status prefix, not arbitrary error
    // bodies (a model/request error may itself quote the number 401).
    [
        "openai api error 401 ",
        "openai api error 401:",
        "anthropic api error (401 ",
        "anthropic api error (401)",
    ]
    .iter()
    .any(|prefix| message.contains(prefix))
}

#[derive(serde::Deserialize)]
struct RoutingSnapshot {
    routing: Option<jcode_provider_core::VaultRoutingManifest>,
    routing_revision: u64,
}

#[derive(Debug)]
struct RoutingRevisionChanged;

impl std::fmt::Display for RoutingRevisionChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthProxy routing revision changed, retry the turn with a fresh snapshot")
    }
}

impl std::error::Error for RoutingRevisionChanged {}

impl ByokTenantProvider {
    fn note_served(&self, account_key: &str) {
        *self
            .served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(account_key.to_string());
    }

    fn record_success(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        started: u64,
    ) -> Result<()> {
        self.note_served(&route.account_key);
        let mut state = self.routing_state.lock().unwrap_or_else(|e| e.into_inner());
        state.mark_success(route, started);
        state.persist()
    }

    fn record_failure(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        until: u64,
        observed: u64,
    ) -> Result<()> {
        let mut state = self.routing_state.lock().unwrap_or_else(|e| e.into_inner());
        state.mark_unavailable(route, until, observed);
        state.persist()
    }

    async fn fetch_routing(&self) -> Result<Option<RoutingSnapshot>> {
        let response = self
            .client
            .get(format!(
                "{}/v1/vault/routing",
                self.proxy_endpoint.trim_end_matches('/')
            ))
            .header(jcode_serverless::auth_proxy::GRANT_HEADER, &self.grant)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("auth proxy routing unavailable"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None); // Legacy proxy: primary only, never guess slots.
        }
        if !response.status().is_success() {
            anyhow::bail!("auth proxy routing unavailable ({})", response.status());
        }
        response
            .json()
            .await
            .map(Some)
            .map_err(|_| anyhow::anyhow!("malformed AuthProxy routing response"))
    }

    #[cfg(test)]
    async fn fetch_secret_slot(
        &self,
        slot: &str,
        revision: Option<u64>,
    ) -> Result<TenantCredential> {
        self.fetch_secret_slot_with(slot, revision, None, None)
            .await
    }

    async fn fetch_secret_slot_with(
        &self,
        slot: &str,
        revision: Option<u64>,
        oauth_hint: Option<bool>,
        rejected_secret: Option<&str>,
    ) -> Result<TenantCredential> {
        let url = format!(
            "{}/v1/vault/credential{}",
            self.proxy_endpoint.trim_end_matches('/'),
            if rejected_secret.is_some() {
                "/refresh"
            } else {
                ""
            },
        );
        let request = if let Some(rejected_secret) = rejected_secret {
            self.client
                .post(&url)
                .json(&serde_json::json!({"rejected_secret": rejected_secret}))
        } else {
            self.client.get(&url)
        };
        let resp = request
            .header(jcode_serverless::auth_proxy::GRANT_HEADER, &self.grant)
            .header(jcode_serverless::auth_proxy::PROVIDER_HEADER, slot)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("auth proxy credential unavailable"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            anyhow::bail!("no BYOK credential in AuthProxy for provider `{slot}` ({status})");
        }
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("malformed AuthProxy credential response"))?;
        if revision.is_some_and(|revision| val["routing_revision"].as_u64() != Some(revision)) {
            return Err(RoutingRevisionChanged.into());
        }
        let secret = val["secret"]
            .as_str()
            .filter(|secret| !secret.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("malformed AuthProxy credential response"))?
            .to_owned();
        let jwt_account = (self.provider_name == "openai")
            .then(|| crate::auth::codex::extract_account_id(&secret))
            .flatten();
        let oauth = oauth_hint.unwrap_or_else(|| {
            secret.starts_with("sk-ant-oat")
                || val["expires_at_unix_ms"].as_i64().is_some()
                || val["id_token"].as_str().is_some()
                || jwt_account.is_some()
        });
        anyhow::ensure!(
            self.provider_name != "openai"
                || oauth_hint.is_some()
                || oauth
                || secret.starts_with("sk-"),
            "OpenAI credential authentication type requires vault routing metadata"
        );
        Ok(TenantCredential {
            secret,
            oauth,
            account_id: val["account_id"]
                .as_str()
                .map(str::to_owned)
                .or(jwt_account),
            slot: slot.to_owned(),
            routing_revision: revision,
        })
    }
}

#[async_trait::async_trait]
impl Provider for ByokTenantProvider {
    async fn complete(
        &self,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        require_supported_byok_provider(&self.provider_name)?;
        let exact = self
            .exact_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let model = exact
            .as_ref()
            .map(|route| route.model.clone())
            .unwrap_or_else(|| self.model());
        let snapshot = self.fetch_routing().await?;
        let revision = snapshot.as_ref().map(|snapshot| snapshot.routing_revision);
        let manifest = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.routing.as_ref());
        let automatic_source = if self
            .allow_account_failover
            .load(std::sync::atomic::Ordering::Acquire)
        {
            exact
                .as_ref()
                .map(|exact| {
                    let manifest = manifest.ok_or_else(|| {
                        anyhow::anyhow!("automatic routes require a fresh vault routing manifest")
                    })?;
                    exact
                        .account_with_health(&self.provider_name, manifest, false)
                        .cloned()
                })
                .transpose()?
        } else {
            None
        };
        let automatic_candidates = automatic_source.as_ref().and_then(|source| {
            manifest.and_then(|manifest| {
                self.routing_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .candidates_for_source(
                        manifest,
                        &self.provider_name,
                        &source.account_key,
                        routing::now_unix_ms(),
                    )
                    .map(|routes| routes.into_iter().cloned().collect::<Vec<_>>())
            })
        });
        if let Some(exact) = exact.filter(|_| automatic_candidates.is_none()) {
            let manifest = manifest.ok_or_else(|| {
                anyhow::anyhow!("exact routes require a fresh vault routing manifest")
            })?;
            let route = exact.account(&self.provider_name, manifest)?;
            // Explicit manual accounts need not be pool members, but shared
            // runtime cooldowns still apply to their stable account identity.
            let mut health_route = route.clone();
            health_route.auto_switch = true;
            let request_started_at = routing::now_unix_ms();
            anyhow::ensure!(
                self.routing_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ready(&health_route, request_started_at),
                "selected serverless account is cooling down"
            );
            let secret = self
                .fetch_secret_slot_with(
                    &route.slot,
                    revision,
                    Some(account_oauth_mode(&self.provider_name, &route.account_key)?),
                    None,
                )
                .await?;
            if let Some(oauth) = exact.oauth {
                let actual_oauth = secret.oauth;
                anyhow::ensure!(
                    oauth == actual_oauth,
                    "exact route authentication type unavailable in selected account"
                );
            }
            let result = self
                .complete_with_secret(&secret, &model, messages, tools, system)
                .await;
            match &result {
                Ok(_) => self.record_success(route, request_started_at)?,
                Err(error) if byok_error_should_rotate(error) => {
                    let observed_at = routing::now_unix_ms();
                    let until = observed_at.saturating_add(
                        byok_failure_cooldown(error)
                            .as_millis()
                            .min(u128::from(u64::MAX)) as u64,
                    );
                    self.record_failure(route, until, observed_at)?;
                }
                Err(_) => {}
            }
            return result;
        }
        let candidates = automatic_candidates.or_else(|| {
            manifest.and_then(|manifest| {
                self.routing_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .candidates(manifest, &self.provider_name, routing::now_unix_ms())
                    .map(|routes| routes.into_iter().cloned().collect::<Vec<_>>())
            })
        });
        let Some(mut candidates) = candidates else {
            let primary = manifest
                .filter(|manifest| {
                    manifest.version == jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION
                })
                .map(|manifest| {
                    manifest
                        .routes
                        .iter()
                        .filter(|route| {
                            route.provider == self.provider_name && route.slot == self.provider_name
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            anyhow::ensure!(primary.len() <= 1, "ambiguous primary vault route");
            let primary_key = primary.first().map(|route| route.account_key.clone());
            let oauth_hint = primary
                .first()
                .map(|route| account_oauth_mode(&self.provider_name, &route.account_key))
                .transpose()?;
            let secret = self
                .fetch_secret_slot_with(&self.provider_name, revision, oauth_hint, None)
                .await?;
            let result = self
                .complete_with_secret(&secret, &model, messages, tools, system)
                .await;
            if result.is_ok()
                && let Some(key) = primary_key
            {
                self.note_served(&key);
            }
            return result;
        };
        let mut attempted = std::collections::BTreeSet::new();
        let mut last_error = None;
        while !candidates.is_empty() {
            let route = candidates.remove(0);
            attempted.insert(route.account_key.clone());
            let request_started_at = routing::now_unix_ms();
            if !self
                .routing_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ready(&route, request_started_at)
            {
                continue;
            }
            let secret = match self
                .fetch_secret_slot_with(
                    &route.slot,
                    revision,
                    Some(account_oauth_mode(&self.provider_name, &route.account_key)?),
                    None,
                )
                .await
            {
                Ok(secret) => secret,
                Err(error) if error.is::<RoutingRevisionChanged>() => return Err(error),
                Err(error) => return Err(last_error.unwrap_or(error)),
            };
            match self
                .complete_with_secret(&secret, &model, messages, tools, system)
                .await
            {
                Ok(stream) => {
                    self.record_success(&route, request_started_at)?;
                    return Ok(stream);
                }
                Err(error) if byok_error_should_rotate(&error) => {
                    let delay = byok_failure_cooldown(&error);
                    let observed_at = routing::now_unix_ms();
                    let until = observed_at
                        .saturating_add(delay.as_millis().min(u128::from(u64::MAX)) as u64);
                    let mut state = self.routing_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.mark_unavailable(&route, until, observed_at);
                    state.persist()?;
                    // Shared rank-aware rotation, never numeric slot guessing.
                    if let Some(manifest) = manifest {
                        let mut ordered: Vec<_> = manifest
                            .routes
                            .iter()
                            .filter(|candidate| candidate.provider == self.provider_name)
                            .collect();
                        state.rotate_after(&mut ordered, &route.account_key);
                        let ready = state
                            .candidates_for_source(
                                manifest,
                                &self.provider_name,
                                automatic_source
                                    .as_ref()
                                    .map(|source| source.account_key.as_str())
                                    .unwrap_or_else(|| {
                                        manifest
                                            .routes
                                            .iter()
                                            .find(|route| route.slot == self.provider_name)
                                            .map(|route| route.account_key.as_str())
                                            .unwrap_or("")
                                    }),
                                routing::now_unix_ms(),
                            )
                            .unwrap_or_default();
                        candidates = ordered
                            .into_iter()
                            .filter(|candidate| {
                                !attempted.contains(&candidate.account_key)
                                    && ready
                                        .iter()
                                        .any(|ready| ready.account_key == candidate.account_key)
                            })
                            .cloned()
                            .collect();
                    }
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error
            .unwrap_or_else(|| anyhow::anyhow!("no BYOK pool account currently available")))
    }

    fn name(&self) -> &str {
        &self.provider_name
    }

    fn model(&self) -> String {
        self.exact_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|route| route.model.clone())
            .unwrap_or_else(|| {
                let (key, fallback) = if self.provider_name == "openai" {
                    ("JCODE_SERVERLESS_OPENAI_MODEL", "gpt-4o-mini")
                } else {
                    ("JCODE_SERVERLESS_ANTHROPIC_MODEL", "claude-sonnet-4-6")
                };
                jcode_env::var(key).unwrap_or_else(|_| fallback.to_string())
            })
    }

    fn set_model(&self, model: &str) -> Result<()> {
        let route = exact_route::ExactRoute::parse(&self.provider_name, model, None)?;
        *self.exact_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route);
        Ok(())
    }

    fn set_route_selection(&self, selection: &jcode_provider_core::RouteSelection) -> Result<()> {
        let route = exact_route::ExactRoute::parse(
            &self.provider_name,
            &selection.model,
            Some(&selection.api_method),
        )?;
        *self.exact_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route);
        Ok(())
    }

    fn serving_account_key(&self) -> Option<String> {
        self.served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn oauth_account_label(&self) -> Option<String> {
        self.exact_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|route| route.label.clone())
    }

    fn reasoning_effort(&self) -> Option<String> {
        self.reasoning_effort
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn set_automatic_account_failover(&self, enabled: bool) {
        self.allow_account_failover
            .store(enabled, std::sync::atomic::Ordering::Release);
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        let effort = effort.trim().to_ascii_lowercase();
        let selected = if matches!(effort.as_str(), "" | "auto" | "default") {
            None
        } else {
            let effort = match effort.as_str() {
                "off" | "disabled" => "none",
                effort => effort,
            };
            anyhow::ensure!(
                self.available_efforts().contains(&effort),
                "unsupported tenant reasoning effort for selected model"
            );
            Some(effort.to_owned())
        };
        *self
            .reasoning_effort
            .write()
            .unwrap_or_else(|p| p.into_inner()) = selected;
        Ok(())
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        jcode_provider_core::inferred_reasoning_efforts(
            Some(&self.provider_name),
            Some(&self.model()),
        )
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            proxy_endpoint: self.proxy_endpoint.clone(),
            grant: self.grant.clone(),
            provider_name: self.provider_name.clone(),
            client: self.client.clone(),
            native_endpoint: self.native_endpoint.clone(),
            routing_state: Arc::clone(&self.routing_state),
            served_account: Arc::clone(&self.served_account),
            exact_route: std::sync::Mutex::new(
                self.exact_route
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            reasoning_effort: std::sync::RwLock::new(self.reasoning_effort()),
            allow_account_failover: std::sync::atomic::AtomicBool::new(
                self.allow_account_failover
                    .load(std::sync::atomic::Ordering::Acquire),
            ),
        })
    }
}

impl ByokTenantProvider {
    async fn complete_with_secret(
        &self,
        credential: &TenantCredential,
        model: &str,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
    ) -> Result<crate::provider::EventStream> {
        let initial = self
            .complete_native(credential, model, messages, tools, system)
            .await;
        let error = match initial {
            Err(error) if credential.oauth && initial_auth_rejection(&error) => error,
            result => return result,
        };
        // Native preflight returns errors only before substantive output. Once
        // a stream is returned, neither refresh nor account failover may replay
        // its messages/tools. Refresh tokens remain exclusively in AuthProxy.
        let renewed = match self
            .fetch_secret_slot_with(
                &credential.slot,
                credential.routing_revision,
                Some(true),
                Some(&credential.secret),
            )
            .await
        {
            Ok(renewed) => renewed,
            Err(error) if error.is::<RoutingRevisionChanged>() => return Err(error),
            Err(_) => return Err(error.context("auth proxy OAuth renewal unavailable")),
        };
        if renewed.secret == credential.secret {
            return Err(error.context("auth proxy did not replace rejected credential"));
        }
        let redact_error = |error: anyhow::Error| {
            native_transport::sanitized_error(error, &|message| {
                message.replace(&credential.secret, "[REDACTED]")
            })
        };
        let stream = self
            .complete_native(&renewed, model, messages, tools, system)
            .await
            .map_err(redact_error)?;
        let rejected_secret = credential.secret.clone();
        use futures::StreamExt;
        Ok(Box::pin(stream.map(move |event| match event {
            Err(error) => Err(native_transport::sanitized_error(error, &|message| {
                message.replace(&rejected_secret, "[REDACTED]")
            })),
            Ok(crate::message::StreamEvent::Error {
                message,
                retry_after_secs,
            }) => Ok(crate::message::StreamEvent::Error {
                message: message.replace(&rejected_secret, "[REDACTED]"),
                retry_after_secs,
            }),
            event => event,
        })))
    }

    async fn complete_native(
        &self,
        credential: &TenantCredential,
        model: &str,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
    ) -> Result<crate::provider::EventStream> {
        let provider = native_transport::instantiate(
            &self.provider_name,
            model,
            &credential.secret,
            credential.oauth,
            credential.account_id.clone(),
            self.native_endpoint.clone(),
        )?;
        if let Some(effort) = self.reasoning_effort() {
            provider.set_reasoning_effort(&effort)?;
        }
        native_transport::complete(
            provider,
            messages,
            tools,
            system,
            &credential.secret,
            &self.grant,
        )
        .await
    }
}

/// Default multi-tenant `ProviderFactory` that executes every turn strictly
/// using the tenant's own BYOK credential from `jcode-auth-proxy`.
pub fn byok_provider_factory() -> ProviderFactory {
    let client = reqwest::Client::new();
    // Scoped by authenticated tenant AND proxy endpoint. Never use a vault slot
    // alone as a cross-request key, and never store credentials in this map.
    let routing_states: Arc<
        std::sync::Mutex<
            std::collections::BTreeMap<
                (String, String),
                Arc<std::sync::Mutex<routing::RoutingState>>,
            >,
        >,
    > = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    Arc::new(move |ctx, provider_name| {
        require_supported_byok_provider(provider_name)?;
        let jcode_serverless::CredentialTransport::AuthProxy { endpoint, grant } = &ctx.transport
        else {
            anyhow::bail!("serverless turn missing AuthProxy transport");
        };
        let state_key = (ctx.tenant_id.as_key().to_string(), endpoint.clone());
        let routing_state = {
            let mut states = routing_states.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = states.get(&state_key) {
                Arc::clone(state)
            } else {
                let state = Arc::new(std::sync::Mutex::new(routing::RoutingState::restore(
                    ctx.store.clone(),
                )?));
                states.insert(state_key, Arc::clone(&state));
                state
            }
        };
        Ok(Arc::new(ByokTenantProvider {
            proxy_endpoint: endpoint.clone(),
            grant: grant.expose().to_string(),
            provider_name: provider_name.to_string(),
            client: client.clone(),
            native_endpoint: None,
            routing_state,
            exact_route: std::sync::Mutex::new(None),
            served_account: Arc::default(),
            reasoning_effort: std::sync::RwLock::new(None),
            allow_account_failover: std::sync::atomic::AtomicBool::new(false),
        }))
    })
}

/// Start a `ServerlessGateway` backed by the real `Agent` loop and
/// reverse-connected `remote_exec` workers.
pub async fn start_agent_gateway(
    bind_addr: SocketAddr,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    provider_factory: ProviderFactory,
) -> Result<ServerlessGateway> {
    let worker_attach: WorkerAttachHandler =
        Arc::new(|ctx, session_id, stream, workdir, env_name| {
            Box::pin(async move {
                let scoped = scoped_session_id(&ctx.tenant_id, &session_id);
                let (read_half, write_half) = stream.into_split();
                let disconnected = remote_exec::attach_named_session_worker_stream(
                    scoped,
                    env_name,
                    read_half,
                    write_half,
                    workdir.map(PathBuf::from),
                )
                .await;
                let _ = disconnected.await;
            })
        });

    let turn_executor: TurnExecutor = Arc::new(move |ctx, session_id, req: TurnRequest| {
        let provider_factory = Arc::clone(&provider_factory);
        Box::pin(async move {
            let scoped = scoped_session_id(&ctx.tenant_id, &session_id);
            let provider = provider_factory(&ctx, &req.provider)?;
            if let Some(route) = req
                .context
                .as_ref()
                .and_then(|context| context.route.as_ref())
            {
                let selection = jcode_provider_core::RouteSelection::from_model_route(
                    &jcode_provider_core::ModelRoute {
                        model: route.model.clone(),
                        provider: req.provider.clone(),
                        api_method: route
                            .api_method
                            .clone()
                            .unwrap_or_else(|| "current".to_string()),
                        available: true,
                        detail: String::new(),
                        cheapness: None,
                        usage: None,
                    },
                );
                if route.api_method.is_some() {
                    provider.set_route_selection(&selection)?;
                } else {
                    provider.set_model(&route.model)?;
                }
            }
            provider.set_automatic_account_failover(
                req.context
                    .as_ref()
                    .is_some_and(|context| context.allow_account_failover),
            );
            if let Some(effort) = req
                .context
                .as_ref()
                .and_then(|context| context.reasoning_effort.as_deref())
            {
                provider.set_reasoning_effort(effort)?;
            }
            let registry = serverless_registry(Arc::clone(&provider)).await;
            let mut session = Session::create(None, Some(format!("serverless:{session_id}")));
            session.id = scoped;
            conversation::restore(&ctx, &session_id, &req, &mut session)?;
            session.model = Some(provider.model());
            session.reasoning_effort = provider.reasoning_effort();
            session.provider_key = Some(
                req.context
                    .as_ref()
                    .and_then(|context| context.route.as_ref())
                    .and_then(|route| route.api_method.clone())
                    .unwrap_or_else(|| req.provider.clone()),
            );
            session.route_api_method = req
                .context
                .as_ref()
                .and_then(|context| context.route.as_ref())
                .and_then(|route| route.api_method.clone())
                .or_else(|| {
                    provider.oauth_account_label().map(|label| {
                        format!(
                            "{}-oauth@{label}",
                            if req.provider == "anthropic" {
                                "claude"
                            } else {
                                "openai"
                            }
                        )
                    })
                });
            let served = Arc::clone(&provider);
            let mut agent = Agent::new_with_session(provider, registry, session, None);
            let mut result: TurnResult = conversation::execute(&mut agent).await?;
            result.served_account = served.serving_account_key();
            Ok(result)
        })
    });

    let admin_token = optional_env("JCODE_ADMIN_TOKEN")
        .filter(|s| !s.trim().is_empty())
        .map(jcode_serverless::SecretString::new);

    let reload_handler: Option<jcode_serverless::gateway::ReloadHandler> =
        optional_env("JCODE_RELOAD_CMD")
            .filter(|s| !s.trim().is_empty())
            .map(|cmd| -> jcode_serverless::gateway::ReloadHandler {
                Arc::new(move |req| {
                    let cmd = cmd.clone();
                    Box::pin(async move {
                        let tag = req.release_tag.unwrap_or_else(|| "latest".to_string());
                        let url = req.download_url.as_deref().unwrap_or("");
                        jcode_env::tokio_command("sh")
                            .arg("-c")
                            .arg(&cmd)
                            .env("JCODE_RELEASE_TAG", &tag)
                            .env("JCODE_RELEASE_URL", url)
                            .spawn()?;
                        Ok(format!("spawned reload command for release `{tag}`"))
                    })
                })
            });

    let account_verifier = account_verifier_with_storage(Some(storage_root.clone()));
    ServerlessGateway::start_with_handlers(
        bind_addr,
        storage_root,
        proxy_endpoint,
        signer,
        GatewayHandlers {
            turn_executor: Some(turn_executor),
            worker_attach: Some(worker_attach),
            account_verifier: Some(account_verifier),
            reload_handler,
            admin_token,
            max_turns_per_minute: None,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::EventStream;
    use async_trait::async_trait;
    use futures::stream;
    use jcode_serverless::SecretString;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const PRIMARY_SECRET: &str = "sk-primary-regression-secret";
    const ALTERNATE_SECRET: &str = "sk-alternate-regression-secret";
    const TEST_GRANT: &str = "tenant-grant-regression-secret";

    #[tokio::test]
    async fn verified_account_allowance_syncs_upgrade_and_removes_stale_override() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        crate::env::set_var(
            crate::subscription_catalog::JCODE_API_BASE_ENV,
            format!("http://{}/v1", listener.local_addr().unwrap()),
        );
        let server = tokio::spawn(async move {
            for allowance in [Some(360000_u64), None] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 8192];
                let n = socket.read(&mut request).await.unwrap();
                assert!(
                    std::str::from_utf8(&request[..n])
                        .unwrap()
                        .starts_with("GET /v1/me ")
                );
                let mut body = serde_json::json!({
                    "account_id": "account-test", "email": "test@example.com",
                    "tier": "none", "status": "active"
                });
                if let Some(seconds) = allowance {
                    body["serverless"] = serde_json::json!({"limit_seconds": seconds});
                }
                let body = body.to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        });
        let verifier = account_verifier_with_storage(Some(root.path().to_owned()));
        let tenant = verifier("account-test-token".into()).await.unwrap();
        let store = jcode_serverless::TenantStore::for_tenant(root.path(), tenant).unwrap();
        let path = store
            .root()
            .join("serverless-usage/verified_allowance.json");
        let allowance: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(allowance["limit_seconds"], 360000);
        verifier("account-test-token".into()).await.unwrap();
        assert!(
            !path.exists(),
            "a missing paid entitlement must remove the stale override"
        );
        server.await.unwrap();
    }

    #[test]
    fn byok_cooldown_matches_local_default_and_preserves_precise_retry_hint() {
        assert_eq!(
            byok_failure_cooldown(&anyhow::anyhow!("429 quota exhausted")),
            std::time::Duration::from_secs(300)
        );
        let error = jcode_provider_core::retry_after::error_with_retry_after(
            "429 rate limited".to_string(),
            jcode_provider_core::retry_after::retry_after_body(r#"{"retry_after_seconds":7}"#),
        );
        let delay = byok_failure_cooldown(&error);
        assert!(delay <= std::time::Duration::from_secs(7));
        assert!(delay > std::time::Duration::from_secs(6));
    }

    #[test]
    fn unsupported_provider_never_uses_anthropic_transport() {
        assert!(require_supported_byok_provider("anthropic").is_ok());
        assert!(require_supported_byok_provider("openai").is_ok());
        for provider in ["gemini", "openrouter", "anthropic#2", ""] {
            assert!(require_supported_byok_provider(provider).is_err());
        }
    }

    // One listener serves both protocols. Every expected request is checked in
    // order, and an unexpected request receives no response, failing the bounded
    // client timeout rather than accidentally reaching an external service.
    async fn byok_mock(
        steps: Vec<(&'static str, u16, String)>,
    ) -> (ByokTenantProvider, tokio::task::JoinHandle<()>) {
        crate::provider::external::register_tenant_native_factory(
            crate::provider::external::ANTHROPIC_RUNTIME,
            |spec| {
                Ok(Arc::new(
                    jcode_provider_anthropic_runtime::AnthropicProvider::new_tenant(spec)?,
                ))
            },
        );
        crate::provider::external::register_tenant_native_factory(
            crate::provider::external::OPENAI_RUNTIME,
            |spec| {
                Ok(Arc::new(
                    jcode_provider_openai_runtime::TenantOpenAIProvider::new(spec)?,
                ))
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            for (expected, status, body) in steps {
                let (expected, expected_effort) = expected
                    .split_once("|effort|")
                    .map_or((expected, None), |(header, effort)| (header, Some(effort)));
                let (expected, expected_slot) = expected
                    .split_once("|slot|")
                    .map_or((expected, None), |(header, slot)| (header, Some(slot)));
                let (expected, rejected_secret) = expected
                    .split_once("|rejected|")
                    .map_or((expected, None), |(header, secret)| (header, Some(secret)));
                let (expected, expected_model) = expected
                    .split_once("|model|")
                    .map_or((expected, None), |(header, model)| (header, Some(model)));
                let (mut socket, _) =
                    tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                        .await
                        .expect("expected tenant-native request")
                        .unwrap();
                let mut request = Vec::new();
                loop {
                    let mut chunk = [0u8; 4096];
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert_ne!(n, 0, "request ended before its body");
                    request.extend_from_slice(&chunk[..n]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length: ")
                                    .map(|n| n.parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            assert!(
                                headers.contains(expected),
                                "unexpected request route or credential"
                            );
                            if let Some(expected_model) = expected_model {
                                let body: serde_json::Value =
                                    serde_json::from_slice(&request[end + 4..end + 4 + length])
                                        .unwrap();
                                assert_eq!(body["model"].as_str(), Some(expected_model));
                            }
                            if let Some(expected_effort) = expected_effort {
                                let body: serde_json::Value =
                                    serde_json::from_slice(&request[end + 4..end + 4 + length])
                                        .unwrap();
                                assert_eq!(
                                    body["reasoning"]["effort"].as_str(),
                                    Some(expected_effort)
                                );
                            }
                            if let Some(rejected_secret) = rejected_secret {
                                let body: serde_json::Value =
                                    serde_json::from_slice(&request[end + 4..end + 4 + length])
                                        .unwrap();
                                assert_eq!(body["rejected_secret"], rejected_secret);
                            }
                            if let Some(expected_slot) = expected_slot {
                                assert!(
                                    headers.contains(&format!(
                                        "x-jcode-provider: {expected_slot}\r\n"
                                    ))
                                );
                            }
                            if headers.starts_with("get ")
                                || headers.starts_with("post /v1/vault/credential/refresh ")
                            {
                                assert!(headers.contains(TEST_GRANT));
                            } else {
                                assert!(
                                    headers.starts_with("post /v1/messages ")
                                        || headers.starts_with("post /v1/responses ")
                                );
                                assert!(!headers.contains(TEST_GRANT));
                            }
                            break;
                        }
                    }
                }
                let is_native_success = (200..300).contains(&status)
                    && !expected.starts_with("get ")
                    && !expected.starts_with("post /v1/vault/")
                    && !expected.starts_with("x-jcode-provider:");
                let body = if is_native_success
                    && !body.starts_with("event:")
                    && !body.starts_with("data:")
                {
                    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
                    let mut sse = String::new();
                    for item in response["content"].as_array().into_iter().flatten() {
                        if let Some(text) = item["text"].as_str() {
                            sse.push_str(&format!("event: content_block_delta\ndata: {}\n\n", serde_json::json!({"index":0,"delta":{"type":"text_delta","text":text}})));
                        }
                    }
                    sse.push_str(&format!("event: message_delta\ndata: {}\n\nevent: message_stop\ndata: {{}}\n\n", serde_json::json!({"delta":{"stop_reason":response["stop_reason"].as_str().unwrap_or("end_turn")}})));
                    sse
                } else {
                    body
                };
                let content_type = if is_native_success {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                socket.write_all(format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
                ).as_bytes()).await.unwrap();
            }
        });
        (
            ByokTenantProvider {
                proxy_endpoint: endpoint.clone(),
                grant: TEST_GRANT.to_string(),
                provider_name: "anthropic".to_string(),
                client: reqwest::Client::builder()
                    .no_proxy()
                    .timeout(std::time::Duration::from_secs(3))
                    .build()
                    .unwrap(),
                native_endpoint: Some(format!("{endpoint}/v1/messages")),
                routing_state: Arc::new(std::sync::Mutex::new(routing::RoutingState::default())),
                exact_route: std::sync::Mutex::new(None),
                served_account: Arc::default(),
                reasoning_effort: std::sync::RwLock::new(None),
                allow_account_failover: std::sync::atomic::AtomicBool::new(false),
            },
            task,
        )
    }

    fn credential(secret: &str) -> String {
        serde_json::json!({"secret": secret, "routing_revision": 1}).to_string()
    }

    #[tokio::test]
    async fn byok_vault_snapshot_preserves_oauth_type_and_account_id() {
        let (provider, server) = byok_mock(vec![(
            "x-jcode-provider: openai#2\r\n",
            200,
            serde_json::json!({
                "secret": "tenant-oauth-snapshot", "routing_revision": 1,
                "expires_at_unix_ms": 9999999999999_i64, "account_id": "tenant-oauth-account",
            })
            .to_string(),
        )])
        .await;
        let snapshot = provider
            .fetch_secret_slot("openai#2", Some(1))
            .await
            .unwrap();
        assert!(snapshot.oauth);
        assert_eq!(snapshot.account_id.as_deref(), Some("tenant-oauth-account"));
        assert_eq!(snapshot.secret, "tenant-oauth-snapshot");
        server.await.unwrap();
    }

    async fn openai_mock(
        steps: Vec<(&'static str, u16, String)>,
    ) -> (ByokTenantProvider, tokio::task::JoinHandle<()>) {
        let (mut provider, server) = byok_mock(steps).await;
        provider.provider_name = "openai".into();
        provider.native_endpoint = provider
            .native_endpoint
            .map(|url| url.replace("/messages", "/responses"));
        (provider, server)
    }

    fn openai_routing_response() -> String {
        let mut response: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        for (index, route) in response["routing"]["routes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            route["provider"] = "openai".into();
            route["slot"] = if index == 0 { "openai" } else { "openai#2" }.into();
            route["account_key"] = if index == 0 { "openai:a" } else { "openai:b" }.into();
        }
        response.to_string()
    }

    fn responses_sse(text: &str) -> String {
        format!(
            "data: {}\n\ndata: {}\n\n",
            serde_json::json!({"type":"response.output_text.delta","delta":text}),
            serde_json::json!({"type":"response.completed","response":{"id":"response-test","usage":{"input_tokens":3,"output_tokens":2}}}),
        )
    }

    #[test]
    fn byok_manifest_auth_identity_is_authoritative() {
        assert!(account_oauth_mode("openai", "openai:legacy-account").unwrap());
        assert!(account_oauth_mode("anthropic", "claude:legacy-account").unwrap());
        assert!(!account_oauth_mode("openai", "openai-api").unwrap());
        assert!(!account_oauth_mode("anthropic", "anthropic-api").unwrap());
        assert!(account_oauth_mode("openai", "claude:wrong-provider").is_err());
        assert!(!initial_auth_rejection(&anyhow::anyhow!(
            "provider failed model1401"
        )));
    }

    #[tokio::test]
    async fn byok_openai_legacy_jwt_infers_account_and_opaque_snapshot_fails_closed() {
        use base64::Engine;
        let claims = serde_json::json!({"https://api.openai.com/auth":{"chatgpt_account_id":"tenant-jwt-account"}});
        let jwt = format!(
            "header.{}.signature",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let (provider, server) = openai_mock(vec![
            ("x-jcode-provider: openai\r\n", 200, credential(&jwt)),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential("opaque-ambiguous-token"),
            ),
        ])
        .await;
        let snapshot = provider.fetch_secret_slot("openai", Some(1)).await.unwrap();
        assert!(snapshot.oauth);
        assert_eq!(snapshot.account_id.as_deref(), Some("tenant-jwt-account"));
        let error = provider
            .fetch_secret_slot("openai", Some(1))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("routing metadata"));
        assert!(!error.to_string().contains("opaque-ambiguous-token"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_automatic_source_rotates_but_manual_pin_does_not() {
        use futures::StreamExt;
        for automatic in [false, true] {
            let mut steps = vec![
                ("get /v1/vault/routing ", 200, openai_routing_response()),
                (
                    "x-jcode-provider: openai\r\n",
                    200,
                    credential(PRIMARY_SECRET),
                ),
                (
                    "sk-primary-regression-secret|model|gpt-future-native-2077|effort|high",
                    429,
                    "rate limit exceeded".into(),
                ),
            ];
            if automatic {
                steps.extend([
                    (
                        "x-jcode-provider: openai#2\r\n",
                        200,
                        credential(ALTERNATE_SECRET),
                    ),
                    (
                        "sk-alternate-regression-secret|model|gpt-future-native-2077|effort|high",
                        200,
                        responses_sse("rotated"),
                    ),
                ]);
            }
            let (provider, server) = openai_mock(steps).await;
            provider
                .set_model("openai-oauth@a:gpt-future-native-2077")
                .unwrap();
            provider.set_automatic_account_failover(automatic);
            provider.set_reasoning_effort("high").unwrap();
            let result = provider.complete(&[], &[], "", None).await;
            if automatic {
                let events: Vec<_> = result.unwrap().collect().await;
                assert!(events.iter().any(
                    |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "rotated")
                ));
            } else {
                assert!(result.is_err());
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn byok_openai_exact_legacy_oauth_refreshes_same_slot_once_on_initial_401() {
        use futures::StreamExt;
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            ("x-jcode-provider: openai#2\r\n", 200, credential(PRIMARY_SECRET)),
            ("authorization: bearer sk-primary-regression-secret|model|gpt-future-native-2077", 401, "token expired".into()),
            ("post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|openai#2", 200,
                serde_json::json!({"secret":ALTERNATE_SECRET,"routing_revision":1,"account_id":"renewed-account"}).to_string()),
            ("authorization: bearer sk-alternate-regression-secret|model|gpt-future-native-2077", 200, responses_sse("renewed native response")),
        ]).await;
        provider
            .set_model("openai-oauth@b:gpt-future-native-2077")
            .unwrap();
        let events: Vec<_> = provider
            .complete(&[], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "renewed native response")));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_openai_explicit_api_identity_does_not_refresh_401() {
        let mut routing: serde_json::Value =
            serde_json::from_str(&openai_routing_response()).unwrap();
        routing["routing"]["failover_enabled"] = false.into();
        routing["routing"]["routes"][0]["account_key"] = "openai-api".into();
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, routing.to_string()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                PRIMARY_SECRET,
                401,
                format!("invalid API key {PRIMARY_SECRET} {TEST_GRANT}"),
            ),
        ])
        .await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("401"));
        assert!(!error.to_string().contains("renewal"));
        assert!(!error.to_string().contains(PRIMARY_SECRET));
        assert!(!error.to_string().contains(TEST_GRANT));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_openai_second_401_does_not_refresh_again_or_leak_either_snapshot() {
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            ("x-jcode-provider: openai\r\n", 200, credential(PRIMARY_SECRET)),
            (PRIMARY_SECRET, 401, "token expired".into()),
            ("post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|openai", 200, credential(ALTERNATE_SECRET)),
            (ALTERNATE_SECRET, 401, format!("invalid {PRIMARY_SECRET} {ALTERNATE_SECRET} {TEST_GRANT}")),
        ]).await;
        provider
            .set_model("openai-oauth@a:gpt-future-native-2077")
            .unwrap();
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("401"));
        for secret in [PRIMARY_SECRET, ALTERNATE_SECRET, TEST_GRANT] {
            assert!(!error.to_string().contains(secret));
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_openai_late_auth_error_never_replays_after_text() {
        use futures::StreamExt;
        let body = format!(
            "data: {}\n\ndata: {}\n\n",
            serde_json::json!({"type":"response.output_text.delta","delta":"already emitted"}),
            serde_json::json!({"type":"response.failed","response":{"error":{"message":format!("401 {PRIMARY_SECRET} {TEST_GRANT}")}}}),
        );
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 200, body),
        ])
        .await;
        let events: Vec<_> = provider
            .complete(&[], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().any(
            |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "already emitted")
        ));
        assert!(
            events
                .iter()
                .any(|event| event.is_err() || matches!(event, Ok(StreamEvent::Error { .. })))
        );
        let errors = format!("{events:?}");
        assert!(!errors.contains(PRIMARY_SECRET));
        assert!(!errors.contains(TEST_GRANT));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_openai_native_retry_hint_survives_error_redaction() {
        let mut routing: serde_json::Value =
            serde_json::from_str(&openai_routing_response()).unwrap();
        routing["routing"]["failover_enabled"] = false.into();
        routing["routing"]["routes"][0]["account_key"] = "openai-api".into();
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, routing.to_string()),
            ("x-jcode-provider: openai\r\n", 200, credential(PRIMARY_SECRET)),
            (PRIMARY_SECRET, 429, serde_json::json!({"retry_after_seconds":30,"message":format!("rate limited {PRIMARY_SECRET} {TEST_GRANT}")}).to_string()),
        ]).await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        let delay = jcode_provider_core::retry_after::retry_after_from_error(&error).unwrap();
        assert!(delay > std::time::Duration::from_secs(1));
        assert!(delay <= std::time::Duration::from_secs(30));
        assert!(!format!("{error:#}").contains(PRIMARY_SECRET));
        assert!(!format!("{error:#}").contains(TEST_GRANT));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_anthropic_post_output_error_never_retries_or_rolls_back() {
        use futures::StreamExt;
        let body = format!(
            "event: content_block_delta\ndata: {}\n\nevent: error\ndata: {}\n\n",
            serde_json::json!({"index":0,"delta":{"type":"text_delta","text":"partial output"}}),
            serde_json::json!({"type":"overloaded_error","message":format!("429 overloaded {PRIMARY_SECRET} {TEST_GRANT}")}),
        );
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 200, body),
        ])
        .await;
        let stream = provider.complete(&[], &[], "", None).await.unwrap();
        let events: Vec<_> =
            tokio::time::timeout(std::time::Duration::from_secs(2), stream.collect())
                .await
                .expect("tenant stream must never replay partial output");
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Ok(StreamEvent::TextDelta(_))))
                .count(),
            1
        );
        assert!(events.iter().any(Result::is_err));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(StreamEvent::RetryRollback { .. })))
        );
        let errors = format!("{events:?}");
        assert!(!errors.contains(PRIMARY_SECRET));
        assert!(!errors.contains(TEST_GRANT));
        server.await.unwrap();
    }

    #[test]
    fn byok_rotation_only_handles_account_specific_failures() {
        for message in [
            "429 rate limited",
            "401 unauthorized",
            "usage_limit_reached",
        ] {
            assert!(byok_error_should_rotate(&anyhow::anyhow!(message)));
        }
        for message in [
            "413 context length exceeded",
            "429 context window exceeded",
            "connection reset",
            "timeout",
            "invalid request",
        ] {
            assert!(!byok_error_should_rotate(&anyhow::anyhow!(message)));
        }
        let transport = reqwest::Client::new().get("http://[").build().unwrap_err();
        assert!(!byok_error_should_rotate(&anyhow::Error::new(transport)));
    }

    fn routing_response() -> String {
        serde_json::json!({
            "routing_revision": 1,
            "routing": {
                "version": 1,
                "failover_enabled": true,
                "routes": [
                    {"slot": "anthropic", "account_key": "claude:a", "provider": "anthropic", "priority": 1, "auto_switch": true},
                    {"slot": "anthropic#2", "account_key": "claude:b", "provider": "anthropic", "priority": 1, "auto_switch": true}
                ]
            }
        }).to_string()
    }

    #[tokio::test]
    async fn byok_exact_route_resolves_fresh_manual_slot_without_failover() {
        let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        snapshot["routing"]["failover_enabled"] = false.into();
        snapshot["routing"]["routes"][1]["auto_switch"] = false.into();
        snapshot["routing"]["routes"][1]["slot"] = "anthropic#7".into();
        let secret = "sk-ant-oat-exact-account";
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, snapshot.to_string()),
            ("x-jcode-provider: anthropic#7\r\n", 200, credential(secret)),
            (
                "sk-ant-oat-exact-account|model|claude-future-exact-2077",
                429,
                "rate limited".into(),
            ),
            ("get /v1/vault/routing ", 200, snapshot.to_string()),
        ])
        .await;
        provider
            .set_model("claude-oauth@b:claude-future-exact-2077")
            .unwrap();
        assert_eq!(provider.model(), "claude-future-exact-2077");
        assert_eq!(provider.oauth_account_label().as_deref(), Some("b"));
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("429"));
        let fork = provider.fork();
        let error = fork.complete(&[], &[], "", None).await.err().unwrap();
        assert!(
            error
                .to_string()
                .contains("selected serverless account is cooling down")
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_exact_route_missing_account_and_legacy_proxy_never_fetch_primary() {
        for (status, snapshot) in [(200, routing_response()), (404, "{}".into())] {
            let (provider, server) =
                byok_mock(vec![("get /v1/vault/routing ", status, snapshot)]).await;
            provider
                .set_model("claude-oauth@missing:claude-future-2077")
                .unwrap();
            assert!(provider.complete(&[], &[], "", None).await.is_err());
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn byok_exact_route_forks_own_model_and_account_state() {
        let (provider, server) = byok_mock(vec![]).await;
        provider
            .set_model("claude-oauth@a:claude-original-2077")
            .unwrap();
        let fork = provider.fork();
        fork.set_model("claude-oauth@b:claude-fork-2077").unwrap();
        assert_eq!(provider.model(), "claude-original-2077");
        assert_eq!(provider.oauth_account_label().as_deref(), Some("a"));
        assert_eq!(fork.model(), "claude-fork-2077");
        assert_eq!(fork.oauth_account_label().as_deref(), Some("b"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_429_rotates_to_alternate_and_returns_events() {
        use futures::StreamExt;
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 429, "rate limited".to_string()),
            (
                "x-jcode-provider: anthropic#2\r\n",
                200,
                credential(ALTERNATE_SECRET),
            ),
            (
                ALTERNATE_SECRET,
                200,
                serde_json::json!({
                    "content": [{"type": "text", "text": "alternate succeeded"}],
                    "stop_reason": "end_turn"
                })
                .to_string(),
            ),
        ])
        .await;
        let mut events = provider.complete(&[], &[], "", None).await.unwrap();
        let mut text = String::new();
        let mut ended = false;
        let mut connection = false;
        while let Some(event) = events.next().await {
            match event.unwrap() {
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                StreamEvent::MessageEnd { stop_reason } => {
                    ended = stop_reason.as_deref() == Some("end_turn")
                }
                StreamEvent::ConnectionType { .. } => connection = true,
                _ => {}
            }
        }
        assert_eq!(text, "alternate succeeded");
        assert!(ended);
        assert!(
            connection,
            "native connection metadata must not be discarded"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_nonretryable_error_does_not_rotate_or_leak_secrets() {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                PRIMARY_SECRET,
                400,
                format!("invalid request {PRIMARY_SECRET} {TEST_GRANT}"),
            ),
        ])
        .await;
        let error = match provider.complete(&[], &[], "", None).await {
            Err(error) => format!("{error:#}"),
            Ok(_) => panic!("expected nonretryable upstream error"),
        };
        assert!(error.contains("400"));
        assert!(error.contains("invalid request"));
        assert!(!error.contains(PRIMARY_SECRET));
        assert!(!error.contains(TEST_GRANT));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_missing_alternate_preserves_last_upstream_error_without_secrets() {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                PRIMARY_SECRET,
                429,
                format!("rate limited {PRIMARY_SECRET} {TEST_GRANT}"),
            ),
            (
                "x-jcode-provider: anthropic#2\r\n",
                404,
                format!("missing {ALTERNATE_SECRET} {TEST_GRANT}"),
            ),
        ])
        .await;
        let error = match provider.complete(&[], &[], "", None).await {
            Err(error) => format!("{error:#}"),
            Ok(_) => panic!("expected final upstream error"),
        };
        assert!(error.contains("429"));
        assert!(error.contains("rate limited"));
        for secret in [PRIMARY_SECRET, ALTERNATE_SECRET, TEST_GRANT] {
            assert!(!error.contains(secret));
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_missing_primary_does_not_expose_proxy_body() {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                404,
                format!("{PRIMARY_SECRET} {TEST_GRANT}"),
            ),
        ])
        .await;
        let error = match provider.complete(&[], &[], "", None).await {
            Err(error) => format!("{error:#}"),
            Ok(_) => panic!("expected missing credential"),
        };
        assert!(error.contains("404"));
        assert!(!error.contains(PRIMARY_SECRET));
        assert!(!error.contains(TEST_GRANT));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_legacy_manual_disabled_and_unknown_versions_never_guess_alternates() {
        for policy in [
            "legacy",
            "manual-source",
            "manual-target",
            "disabled",
            "version",
        ] {
            let mut snapshot: serde_json::Value =
                serde_json::from_str(&routing_response()).unwrap();
            match policy {
                "manual-source" => snapshot["routing"]["routes"][0]["auto_switch"] = false.into(),
                "manual-target" => snapshot["routing"]["routes"][1]["auto_switch"] = false.into(),
                "disabled" => snapshot["routing"]["failover_enabled"] = false.into(),
                "version" => snapshot["routing"]["version"] = 99.into(),
                _ => {}
            }
            let (provider, server) = byok_mock(vec![
                (
                    "get /v1/vault/routing ",
                    if policy == "legacy" { 404 } else { 200 },
                    snapshot.to_string(),
                ),
                (
                    "x-jcode-provider: anthropic\r\n",
                    200,
                    credential(PRIMARY_SECRET),
                ),
                (PRIMARY_SECRET, 429, "rate limited".into()),
            ])
            .await;
            let error = provider.complete(&[], &[], "", None).await.err().unwrap();
            assert!(error.to_string().contains("429"), "{policy}: {error}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn byok_revision_mismatch_never_sends_secret_upstream() {
        for credential in [
            serde_json::json!({"secret": PRIMARY_SECRET, "routing_revision": 2}),
            serde_json::json!({"secret": PRIMARY_SECRET}),
        ] {
            let (provider, server) = byok_mock(vec![
                ("get /v1/vault/routing ", 200, routing_response()),
                (
                    "x-jcode-provider: anthropic\r\n",
                    200,
                    credential.to_string(),
                ),
            ])
            .await;
            let error = provider.complete(&[], &[], "", None).await.err().unwrap();
            assert!(error.to_string().contains("revision changed"));
            assert!(!error.to_string().contains(PRIMARY_SECRET));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn byok_alternate_revision_race_stops_before_using_reordered_secret() {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 429, "rate limited".into()),
            (
                "x-jcode-provider: anthropic#2\r\n",
                200,
                serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
            ),
        ])
        .await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.is::<RoutingRevisionChanged>());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_retry_hint_survives_sanitized_upstream_error() {
        let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        snapshot["routing"]["routes"][1]["auto_switch"] = false.into();
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, snapshot.to_string()),
            ("x-jcode-provider: anthropic\r\n", 200, credential(PRIMARY_SECRET)),
            (PRIMARY_SECRET, 429, serde_json::json!({"retry_after_seconds": 30, "message": format!("rate limited {PRIMARY_SECRET}")}).to_string()),
        ]).await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        let delay = jcode_provider_core::retry_after::retry_after_from_error(&error).unwrap();
        assert!(delay > std::time::Duration::from_secs(1));
        assert!(delay <= std::time::Duration::from_secs(30));
        assert!(!error.to_string().contains(PRIMARY_SECRET));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_context_error_never_rotates_even_with_pool_consent() {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 413, "context length exceeded".into()),
        ])
        .await;
        assert!(
            provider
                .complete(&[], &[], "", None)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("413")
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_success_and_cooldown_survive_forks_and_slot_reordering() {
        let mut reordered: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        reordered["routing_revision"] = 2.into();
        reordered["routing"]["routes"][0]["slot"] = "anthropic#2".into();
        reordered["routing"]["routes"][1]["slot"] = "anthropic".into();
        let success = serde_json::json!({"content": [], "stop_reason": "end_turn"}).to_string();
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                PRIMARY_SECRET,
                429,
                r#"{"retry_after_seconds":30,"message":"rate limited"}"#.into(),
            ),
            (
                "x-jcode-provider: anthropic#2\r\n",
                200,
                credential(ALTERNATE_SECRET),
            ),
            (ALTERNATE_SECRET, 200, success.clone()),
            ("get /v1/vault/routing ", 200, reordered.to_string()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
            ),
            (ALTERNATE_SECRET, 200, success),
        ])
        .await;
        drop(provider.complete(&[], &[], "", None).await.unwrap());
        drop(provider.fork().complete(&[], &[], "", None).await.unwrap());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_priority_and_known_exhaustion_precede_manifest_order() {
        let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        snapshot["routing"]["routes"][0]["known_exhausted"] = true.into();
        snapshot["routing"]["routes"][1]["priority"] = 0.into();
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, snapshot.to_string()),
            (
                "x-jcode-provider: anthropic#2\r\n",
                200,
                credential(ALTERNATE_SECRET),
            ),
            (
                ALTERNATE_SECRET,
                200,
                serde_json::json!({"content": [], "stop_reason":"end_turn"}).to_string(),
            ),
        ])
        .await;
        drop(provider.complete(&[], &[], "", None).await.unwrap());
        server.await.unwrap();
    }

    /// Mock provider that on turn 1 invokes `write` to create `marker.txt`,
    /// and on turn 2 echoes the tool result back as the assistant's reply.
    struct WriteToolProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for WriteToolProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<EventStream> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent>> = if step == 0 {
                vec![
                    Ok(StreamEvent::ToolUseStart {
                        id: "call_write_1".to_string(),
                        name: "write".to_string(),
                    }),
                    Ok(StreamEvent::ToolInputDelta(
                        serde_json::json!({
                            "file_path": "marker.txt",
                            "content": "hello from reverse worker"
                        })
                        .to_string(),
                    )),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".to_string()),
                    }),
                ]
            } else {
                let last_text = format!("done after {} messages", messages.len());
                vec![
                    Ok(StreamEvent::TextDelta(last_text)),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }),
                ]
            };
            Ok(Box::pin(stream::iter(events)))
        }

        fn name(&self) -> &str {
            "mock-serverless"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
            })
        }
    }

    #[tokio::test]
    async fn gateway_turn_routes_agent_tools_over_reverse_connected_worker() {
        let storage_dir = tempfile::tempdir().unwrap();
        let local_workspace = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("reverse-worker-e2e-key"));
        let tenant = TenantId::remote("tenant-local").unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        let provider_factory: ProviderFactory = Arc::new(|_ctx, _provider| {
            Ok(Arc::new(WriteToolProvider {
                calls: AtomicUsize::new(0),
            }))
        });

        let gw = start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage_dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            provider_factory,
        )
        .await
        .unwrap();

        // 1. Local machine connects outbound to the remote gateway as the exec-worker.
        let gw_addr = gw.addr().to_string();
        let grant_str = grant.expose().to_string();
        let ws_path = local_workspace.path().to_path_buf();
        let worker_task = tokio::spawn(async move {
            let _ = remote_exec::connect_worker_to_gateway(
                &gw_addr,
                "s-reverse",
                &grant_str,
                Some(&ws_path),
            )
            .await;
        });

        // Wait briefly for the reverse worker handshake to register.
        let scoped = scoped_session_id(&tenant, "s-reverse");
        for _ in 0..50 {
            if remote_exec::has_remote_worker(&scoped) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            remote_exec::has_remote_worker(&scoped),
            "reverse worker did not attach"
        );

        // 2. Send a live turn to /v1/sessions/s-reverse/turn.
        let body = r#"{"prompt":"create marker.txt","provider":"anthropic"}"#;
        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let req = format!(
            "POST /v1/sessions/s-reverse/turn HTTP/1.1\r\nHost: localhost\r\n{}: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            jcode_serverless::auth_proxy::GRANT_HEADER,
            grant.expose(),
            body.len()
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();

        assert!(
            resp.contains("200 OK"),
            "unexpected gateway response: {resp}"
        );
        assert!(
            resp.contains("done after"),
            "expected agent reply in response: {resp}"
        );

        // 3. Verify the tool actually ran on the local machine's workspace!
        let written = std::fs::read_to_string(local_workspace.path().join("marker.txt")).unwrap();
        assert_eq!(written, "hello from reverse worker");

        remote_exec::unregister_session_worker(&scoped).await;
        worker_task.abort();
    }

    #[tokio::test]
    async fn multi_tenant_concurrent_reverse_workers_and_turns_are_strictly_isolated() {
        let storage_dir = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("multi-tenant-e2e-key"));
        let tenant_a = TenantId::remote("tenant-alpha").unwrap();
        let tenant_b = TenantId::remote("tenant-beta").unwrap();
        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);

        struct TenantTaggedWriteProvider {
            tenant: String,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl Provider for TenantTaggedWriteProvider {
            async fn complete(
                &self,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                _system: &str,
                _resume_session_id: Option<&str>,
            ) -> Result<EventStream> {
                let step = self.calls.fetch_add(1, Ordering::SeqCst);
                let events: Vec<Result<StreamEvent>> = if step == 0 {
                    vec![
                        Ok(StreamEvent::ToolUseStart {
                            id: format!("call_{}", self.tenant),
                            name: "write".to_string(),
                        }),
                        Ok(StreamEvent::ToolInputDelta(
                            serde_json::json!({
                                "file_path": "tenant.txt",
                                "content": format!("owned-by-{}", self.tenant)
                            })
                            .to_string(),
                        )),
                        Ok(StreamEvent::ToolUseEnd),
                        Ok(StreamEvent::MessageEnd {
                            stop_reason: Some("tool_use".to_string()),
                        }),
                    ]
                } else {
                    vec![
                        Ok(StreamEvent::TextDelta(format!("ok-{}", self.tenant))),
                        Ok(StreamEvent::MessageEnd {
                            stop_reason: Some("end_turn".to_string()),
                        }),
                    ]
                };
                Ok(Box::pin(stream::iter(events)))
            }

            fn name(&self) -> &str {
                "mock-multi-tenant"
            }

            fn fork(&self) -> Arc<dyn Provider> {
                Arc::new(Self {
                    tenant: self.tenant.clone(),
                    calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
                })
            }
        }

        let provider_factory: ProviderFactory = Arc::new(|ctx, _provider| {
            Ok(Arc::new(TenantTaggedWriteProvider {
                tenant: ctx.tenant_id.as_key().to_string(),
                calls: AtomicUsize::new(0),
            }))
        });

        let gw = start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage_dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            provider_factory,
        )
        .await
        .unwrap();

        // Both tenants attach reverse workers using the SAME session ID `s-shared`.
        let gw_addr = gw.addr().to_string();
        let ga = grant_a.expose().to_string();
        let gb = grant_b.expose().to_string();
        let pa = ws_a.path().to_path_buf();
        let pb = ws_b.path().to_path_buf();
        let wa = tokio::spawn({
            let gw_addr = gw_addr.clone();
            async move {
                let _ =
                    remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &ga, Some(&pa))
                        .await;
            }
        });
        let wb = tokio::spawn(async move {
            let _ =
                remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &gb, Some(&pb)).await;
        });

        let scoped_a = scoped_session_id(&tenant_a, "s-shared");
        let scoped_b = scoped_session_id(&tenant_b, "s-shared");
        for _ in 0..50 {
            if remote_exec::has_remote_worker(&scoped_a)
                && remote_exec::has_remote_worker(&scoped_b)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(remote_exec::has_remote_worker(&scoped_a));
        assert!(remote_exec::has_remote_worker(&scoped_b));

        async fn post_turn(addr: SocketAddr, grant: &str, body: &str) -> String {
            let mut sock = TcpStream::connect(addr).await.unwrap();
            let req = format!(
                "POST /v1/sessions/s-shared/turn HTTP/1.1\r\nHost: localhost\r\n{}: {grant}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                jcode_serverless::auth_proxy::GRANT_HEADER,
                body.len()
            );
            sock.write_all(req.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            let mut resp = String::new();
            sock.read_to_string(&mut resp).await.unwrap();
            resp
        }

        let (resp_a, resp_b) = tokio::join!(
            post_turn(
                gw.addr(),
                grant_a.expose(),
                r#"{"prompt":"write A","provider":"anthropic"}"#,
            ),
            post_turn(
                gw.addr(),
                grant_b.expose(),
                r#"{"prompt":"write B","provider":"anthropic"}"#,
            ),
        );

        assert!(
            resp_a.contains("200 OK") && resp_a.contains("ok-tenant-alpha"),
            "{resp_a}"
        );
        assert!(!resp_a.contains("tenant-beta"), "{resp_a}");
        assert!(
            resp_b.contains("200 OK") && resp_b.contains("ok-tenant-beta"),
            "{resp_b}"
        );
        assert!(!resp_b.contains("tenant-alpha"), "{resp_b}");

        assert_eq!(
            std::fs::read_to_string(ws_a.path().join("tenant.txt")).unwrap(),
            "owned-by-tenant-alpha"
        );
        assert_eq!(
            std::fs::read_to_string(ws_b.path().join("tenant.txt")).unwrap(),
            "owned-by-tenant-beta"
        );

        remote_exec::unregister_session_worker(&scoped_a).await;
        remote_exec::unregister_session_worker(&scoped_b).await;
        wa.abort();
        wb.abort();
    }

    #[tokio::test]
    async fn serverless_gateway_never_exposes_selfdev_tools() {
        let provider: Arc<dyn Provider> = Arc::new(WriteToolProvider {
            calls: AtomicUsize::new(0),
        });
        let registry = serverless_registry(provider).await;
        let names = registry.tool_names().await;
        for blocked in SERVERLESS_BLOCKED_TOOLS {
            assert!(
                !names.iter().any(|n| n == blocked),
                "{blocked} must never be registered in serverless runtime: {names:?}"
            );
        }
    }
}
