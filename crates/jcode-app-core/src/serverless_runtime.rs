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
use anyhow::{Context, Result};
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::{
    GatewayHandlers, ServerlessGateway, TurnExecutor, TurnRequest, TurnResult, VaultRouteError,
    WorkerAttachHandler, account_oauth_mode,
};
use jcode_serverless::{TenantContext, TenantId};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

mod byok_request;
#[path = "serverless_runtime/conversation.rs"]
mod conversation;
#[path = "serverless_runtime/exact_route.rs"]
mod exact_route;

/// Check a prospective repair against the same identity rules as the gateway.
/// Never replace a tenant snapshot with one that cannot serve the requested pin.
pub(crate) fn snapshot_contains_route(
    provider: &str,
    route: &jcode_serverless::gateway::TurnRoute,
    manifest: &jcode_provider_core::VaultRoutingManifest,
) -> bool {
    exact_route::ExactRoute::parse(provider, &route.model, route.api_method.as_deref())
        .and_then(|exact| exact.account(provider, manifest))
        .is_ok()
}

#[path = "serverless_runtime/native_transport.rs"]
mod native_transport;
#[path = "serverless_runtime/routing.rs"]
mod routing;
mod sandbox;
pub(crate) mod swarm;
mod tool_scope;
#[path = "serverless_runtime/turn_usage.rs"]
mod turn_usage;
mod worker_inference;

tokio::task_local! { static TURN_HUB: (Arc<swarm::Hub>,Option<String>); }

/// Only an explicitly negotiated gateway turn may cross an upgrade boundary.
/// No host credentials, transports or active tool futures are serialized.
pub(crate) async fn yield_after_tools(agent: &Agent) -> bool {
    use jcode_serverless::gateway::handoff;
    if !handoff::requested() {
        return false;
    }
    let session = agent.session_for_history();
    let Ok(Some(origin)) =
        TURN_HUB.try_with(|(hub, origin)| origin.clone().filter(|_| hub.can_move(&session.id)))
    else {
        return false;
    };
    if remote_exec::selected_worker_usage(&session.id, Some(&origin))
        .await
        .1
        != Some(true)
        || crate::background::global()
            .has_live_session_tasks(&session.id)
            .await
        || !agent
            .soft_interrupt_queue()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    {
        return false;
    }
    // Use the same typed session format as local reload, including compaction,
    // message IDs, tool results and input turn identity. Round-trip before yielding.
    let Ok(raw) = serde_json::to_string(session) else {
        return false;
    };
    if raw.len() > 64 * 1024 * 1024 || serde_json::from_str::<Session>(&raw).is_err() {
        return false;
    }
    handoff::yield_state(serde_json::Value::String(raw))
}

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
    tenant_id.session_key(session_id)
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
                    jcode_serverless::gateway::set_verified_account(
                        &store,
                        limit,
                        &me.tier,
                        me.status.eq_ignore_ascii_case("active"),
                        me.account_created_at_unix_s,
                    )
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
    tool_scope::registry(provider, None).await
}

/// Per-tenant BYOK provider that resolves the caller's own credential from the
/// out-of-process `jcode-auth-proxy` on each turn and calls the upstream model
/// API directly. The shared runtime holds ZERO static provider credentials.
struct ByokTenantProvider {
    proxy_endpoint: String,
    grant: jcode_serverless::ProxyGrant,
    provider_name: String,
    client: reqwest::Client,
    native_endpoint: Option<String>,
    /// Never shared with other turns or the durable per-tenant health cache.
    fallbacks: native_transport::TurnFallbacks,
    routing_state: Arc<routing::Health>,
    /// Scoped to this request and its forks, never a replacement vault policy.
    turn_quota: std::sync::OnceLock<
        std::collections::BTreeMap<String, jcode_provider_core::QuotaObservation>,
    >,
    vault_sync: jcode_serverless::gateway::LiveVaultSync,
    vault_routes: jcode_serverless::gateway::LiveVaultRoutes,
    exact_route: std::sync::Mutex<Option<exact_route::ExactRoute>>,
    cache_key: std::sync::RwLock<Option<String>>,
    reasoning_effort: std::sync::RwLock<Option<String>>,
    allow_account_failover: std::sync::atomic::AtomicBool,
    retry_recoverable_rate_limits: std::sync::atomic::AtomicBool,
    /// Account key of the vault route that served the latest request.
    served_account: Arc<std::sync::Mutex<Option<String>>>,
}

/// Keep retry eligibility separate from account-wide health. Transport,
/// context size and non-replayable errors never trigger account rotation.
fn byok_failover(error: &anyhow::Error) -> jcode_provider_core::FailoverDecision {
    use jcode_provider_core::FailoverDecision;
    let detail = format!("{error:#}");
    if native_transport::is_transport_error(error)
        || crate::network_retry::hosted_turn_stop(&detail).is_some()
    {
        return FailoverDecision::None;
    }
    if let Some(status) = jcode_provider_core::transport::native_http_status(&detail)
        && !matches!(status, 401 | 402 | 403 | 429)
    {
        return FailoverDecision::None;
    }
    jcode_provider_core::classify_failover_error_message(&detail)
}

fn byok_error_should_rotate(error: &anyhow::Error) -> bool {
    byok_failover(error).should_try_another_account()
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
    /// Exact grant used for this lookup, only for redacting native errors.
    grant: jcode_serverless::SecretString,
    oauth: bool,
    account_id: Option<String>,
    slot: String,
    routing_revision: Option<u64>,
}

fn initial_auth_rejection(error: &anyhow::Error) -> bool {
    let message = error.to_string();
    jcode_provider_core::transport::native_http_status(&message).is_some_and(|status| {
        jcode_provider_core::transport::should_refresh_oauth(status, &message)
    })
}

#[derive(serde::Deserialize)]
struct RoutingSnapshot {
    routing: Option<jcode_provider_core::VaultRoutingManifest>,
    routing_revision: u64,
}

impl ByokTenantProvider {
    fn cache_key(&self) -> Option<String> {
        self.cache_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn note_served(&self, account_key: &str) {
        *self
            .served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(account_key.to_string());
    }

    async fn record_success(&self, route: &jcode_provider_core::VaultAccountRoute, started: u64) {
        self.note_served(&route.account_key);
        // A stream already exists. Failed affinity bookkeeping must not
        // discard it or turn it into a retryable inference error.
        if self
            .routing_state
            .update(|state| state.mark_success(route, started))
            .await
            .is_err()
        {
            crate::logging::warn("Could not save tenant account health after accepted inference");
        }
    }

    async fn record_failure(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        error: &anyhow::Error,
    ) -> Result<routing::RoutingState> {
        let observed = routing::now_unix_ms();
        // Transport retry hints and account-wide plan resets are not
        // interchangeable. Only the provider's structured denial establishes
        // a quota reset, which can be hours or days away.
        let reset = jcode_provider_core::retry_after::quota_reset_unix_ms_from_error(error);
        let until = reset.unwrap_or_else(|| {
            observed.saturating_add(byok_failure_cooldown(error).as_millis() as u64)
        });
        self.routing_state
            .update(|state| {
                if let Some(reset) = reset {
                    state.mark_exhausted(route, reset, observed);
                } else {
                    state.mark_unavailable(route, until, observed);
                }
            })
            .await
    }

    async fn complete_on_snapshot(
        &self,
        snapshot: Option<&RoutingSnapshot>,
        exact: Option<exact_route::ExactRoute>,
        automatic: bool,
        revision_pin: &mut Option<String>,
        request: &mut byok_request::Completion<'_>,
    ) -> Result<crate::provider::EventStream> {
        let allow_model_fallback = exact
            .as_ref()
            .is_none_or(|r| r.allow_model_fallback == Some(true));
        let legacy_default = exact.as_ref().is_some_and(|r| {
            r.allow_model_fallback.is_none()
                && r.oauth == Some(true)
                && r.label.is_some()
                && r.model == byok_request::PRE_POLICY_OPENAI_DEFAULT
        });
        let revision = snapshot.map(|snapshot| snapshot.routing_revision);
        let manifest = snapshot.and_then(|snapshot| snapshot.routing.as_ref());
        // Restoring the agent can set a concrete model even for a blank mobile
        // chat. A model alone pins neither the account nor the login method.
        let can_skip_renewal = automatic
            && revision_pin.is_none()
            && exact
                .as_ref()
                .is_none_or(|r| r.label.is_none() && r.oauth.is_none());
        let automatic_source = if automatic {
            exact
                .as_ref()
                .map(|exact| {
                    let manifest = manifest.ok_or_else(|| {
                        anyhow::anyhow!("automatic routes require a fresh vault routing manifest")
                    })?;
                    exact.account(&self.provider_name, manifest).cloned()
                })
                .transpose()?
        } else {
            None
        };
        let health = self
            .routing_state
            .reconcile(manifest, &self.provider_name)
            .await?;
        let automatic_candidates = automatic_source.as_ref().and_then(|source| {
            manifest.and_then(|manifest| {
                health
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
            // Without a manifest we cannot prove an account is missing. Never
            // ask a relay to repair and repost this turn or guess a primary.
            let manifest = manifest.ok_or(VaultRouteError::ExactManifestMissing)?;
            let route = exact.account(&self.provider_name, manifest)?;
            anyhow::ensure!(
                revision_pin
                    .as_ref()
                    .is_none_or(|key| key == &route.account_key),
                VaultRouteError::RevisionChanged
            );
            *revision_pin = Some(route.account_key.clone());
            return self
                .complete_single_route(route, revision, Some(exact), request)
                .await;
        }
        let candidates = automatic_candidates.or_else(|| {
            manifest.and_then(|manifest| {
                health
                    .candidates(manifest, &self.provider_name, routing::now_unix_ms())
                    .map(|routes| routes.into_iter().cloned().collect::<Vec<_>>())
            })
        });
        let Some(mut candidates) = candidates else {
            let primary = manifest
                .filter(|manifest| {
                    manifest.version == jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION
                })
                .into_iter()
                .flat_map(|manifest| {
                    manifest.routes.iter().filter(|route| {
                        route.provider == self.provider_name && route.slot == self.provider_name
                    })
                })
                .collect::<Vec<_>>();
            anyhow::ensure!(primary.len() <= 1, "ambiguous primary vault route");
            if let Some(route) = primary.first() {
                return self
                    .complete_single_route(route, revision, None, request)
                    .await;
            }
            // Legacy snapshots have no stable identity for health or rotation.
            let secret = {
                let read = self.vault_routes.read().await?;
                let secret = self
                    .fetch_secret_slot_with(&self.provider_name, revision, None, None)
                    .await?;
                read.reserve(None)?;
                secret
            };
            let accepted = self.complete_with_secret(secret, true, request).await?;
            return Ok(turn_usage::observe(request.model, None, accepted));
        };
        // Pool consent depends on the named source or implicit primary,
        // even when a higher-ranked alternate is tried first.
        let source = automatic_source.as_ref().or_else(|| {
            manifest.and_then(|m| {
                m.routes
                    .iter()
                    .find(|route| route.slot == self.provider_name)
            })
        });
        let mut attempted = std::collections::BTreeSet::new();
        let mut last_error = None;
        // A concurrent upload may also reorder the preferred pool or add a
        // metered key. Revalidate consent on the new snapshot, but resume the
        // interrupted credential lookup only for its original identity.
        let resuming = revision_pin.is_some();
        if let Some(key) = revision_pin.as_ref() {
            candidates.retain(|route| &route.account_key == key);
            anyhow::ensure!(!candidates.is_empty(), VaultRouteError::RevisionChanged);
        }
        while !candidates.is_empty() {
            let route = candidates.remove(0);
            attempted.insert(route.account_key.clone());
            let request_started_at = routing::now_unix_ms();
            let health = self.routing_state.read().await?;
            if !health.ready(&route, request_started_at) {
                continue;
            }
            *revision_pin = Some(route.account_key.clone());
            let secret = match self.fetch_route(&route, source, revision).await {
                Ok(secret) => secret,
                // A failed OAuth GET confirmed against this same revision has
                // sent no prompt. Stay in the already authorized, ranked pool.
                // Never infer this from a provider response or retry a turn.
                Err(error)
                    if can_skip_renewal
                        && error.downcast_ref() == Some(&VaultRouteError::RenewalUnavailable) =>
                {
                    last_error.get_or_insert(error);
                    continue;
                }
                Err(error) if error.is::<VaultRouteError>() => return Err(error),
                Err(error) => return Err(last_error.unwrap_or(error)),
            };
            match self
                .complete_with_secret(secret, allow_model_fallback, request)
                .await
            {
                Ok(accepted) => {
                    self.record_success(&route, request_started_at).await;
                    return Ok(turn_usage::observe(request.model, Some(&route), accepted));
                }
                Err(error)
                    if legacy_default
                        && error.is::<jcode_provider_core::models::ChatGptModelUnavailable>()
                        && automatic_source
                            .as_ref()
                            .is_some_and(|r| r.account_key == route.account_key)
                        && !request
                            .messages
                            .iter()
                            .any(|m| m.role == crate::message::Role::Assistant) =>
                {
                    return Err(byok_request::legacy_plan_offer(&route, request.messages));
                }
                Err(error) if byok_error_should_rotate(&error) => {
                    let state = if byok_failover(&error).should_mark_provider_unavailable() {
                        self.record_failure(&route, &error).await?
                    } else {
                        // A model-only denial lives in this request's attempted
                        // set. A sibling model can still use the same login.
                        self.routing_state.read().await?
                    };
                    // A changed manifest may have enrolled new billing identities.
                    // Do not undo the revision pin by rebuilding its pool on error.
                    if resuming {
                        return Err(error);
                    }
                    // Shared rank-aware rotation, never numeric slot guessing.
                    if let Some(manifest) = manifest {
                        let mut ordered: Vec<_> = manifest
                            .routes
                            .iter()
                            .filter(|candidate| candidate.provider == self.provider_name)
                            .collect();
                        state.rotate_after(&mut ordered, &route.account_key);
                        let ready = state.candidates_for_source(
                            manifest,
                            &self.provider_name,
                            source
                                .map(|source| source.account_key.as_str())
                                .unwrap_or(""),
                            routing::now_unix_ms(),
                        );
                        candidates = ordered
                            .into_iter()
                            .filter(|candidate| {
                                !attempted.contains(&candidate.account_key)
                                    && ready
                                        .iter()
                                        .flatten()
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
        Err(last_error.unwrap_or_else(|| VaultRouteError::PoolUnavailable.into()))
    }
}

#[async_trait::async_trait]
impl Provider for ByokTenantProvider {
    fn set_session_id(&self, session_id: &str) {
        use sha2::{Digest, Sha256};

        // Agent supplies the tenant-scoped execution ID. Keep that boundary
        // even for identically named chats, without sending either identifier
        // upstream. Never key affinity by a rotating grant or credential.
        if self.provider_name == "openai" {
            let key = (!session_id.is_empty()).then(|| {
                let hash = Sha256::new()
                    .chain_update(b"jcode/hosted/openai-cache/v1\0")
                    .chain_update(session_id.as_bytes())
                    .finalize();
                format!("{hash:x}")
            });
            *self.cache_key.write().unwrap_or_else(|e| e.into_inner()) = key;
        }
    }

    fn supports_video_input(&self) -> bool {
        self.provider_name == "openai" && crate::message::video::astra(&self.model())
    }

    // The gateway owns the native tool loop and sees its full history. The
    // submitting relay only sees final answers and cannot compact these rounds.
    fn supports_compaction(&self) -> bool {
        true
    }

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
        // A tenant upload replaces the entire manifest. Re-resolve the stable
        // identity, never the old slot. Keep the same inference and its one
        // OAuth renewal budget across revisions, never an exposed stream.
        let model = exact
            .as_ref()
            .map(|route| route.model.clone())
            .unwrap_or_else(|| self.model());
        let mut request = byok_request::Completion {
            model: &model,
            cache_key: self.cache_key(),
            messages,
            tools,
            system,
            rejected: None,
        };
        // Only an explicit login or the unique API-key route survives a new
        // manifest without reselecting the primary. A model alone is not a pin.
        let pinned = exact
            .as_ref()
            .is_some_and(|route| route.label.is_some() || route.oauth == Some(false));
        let mut snapshot = self.fetch_routing().await?;
        let mut revision_pin = None;
        let mut revisions_left = 2;
        let mut waits = [250, 500, 1000, 2000, 4000, 8000].into_iter();
        loop {
            let automatic = self
                .allow_account_failover
                .load(std::sync::atomic::Ordering::Acquire);
            let error = match self
                .complete_on_snapshot(
                    snapshot.as_ref(),
                    exact.clone(),
                    automatic,
                    &mut revision_pin,
                    &mut request,
                )
                .await
            {
                // A draft retry re-enters complete with a fresh attempted set.
                // Pool ranks can change or the first login may have rejected
                // this model. Preserve the diagnostic, not retry permission.
                Ok(stream) if self.provider_name == "openai" && (automatic || !pinned) => {
                    use futures::TryStreamExt;
                    use jcode_provider_core::transport::TenantOpenAIHttpsEof;
                    return Ok(Box::pin(stream.map_err(|error| {
                        if error.is::<TenantOpenAIHttpsEof>() && error.chain().len() == 1 {
                            anyhow::Error::msg(error.to_string())
                        } else {
                            error
                        }
                    })));
                }
                Ok(stream) => return Ok(stream),
                Err(error) => error,
            };
            // A bare model or auth-mode request can bind a different primary
            // (even a metered API key) on the new revision. Do not retarget it.
            if !exact.as_ref().is_some_and(|r| r.label.is_some()) {
                return Err(error);
            }
            let wait_for_sync = match error.downcast_ref::<VaultRouteError>() {
                Some(VaultRouteError::RevisionChanged) if revisions_left > 0 => {
                    revisions_left -= 1;
                    false
                }
                // A rejected login is not a missing-account preflight. Do not
                // request a relay upload or return the repostable Missing error.
                Some(VaultRouteError::Missing | VaultRouteError::RenewalUnavailable)
                    if request.rejected.is_some() =>
                {
                    return Err(VaultRouteError::RenewalUnavailable.into());
                }
                Some(VaultRouteError::RenewalUnavailable) => {
                    // The selected login still exists, so the ordinary missing-
                    // account 409/repost is inappropriate. Keep this turn and
                    // the interrupted account pin while the relay syncs once.
                    if !revision_pin
                        .as_deref()
                        .is_some_and(|key| self.vault_sync.request_renewal(key))
                    {
                        return Err(error);
                    }
                    true
                }
                Some(VaultRouteError::Missing) => {
                    // A new turn can still use the relay's ordinary 409 repair.
                    // A later round, including the first after a handoff, must
                    // stay on this agent. Older clients can also benefit from
                    // another session finishing its concurrent sync.
                    if !self.vault_sync.request() && self.serving_account_key().is_none() {
                        return Err(error);
                    }
                    true
                }
                _ => return Err(error),
            };
            // Poll metadata only. An unchanged snapshot must not trigger
            // another credential refresh or an upstream inference attempt.
            loop {
                if wait_for_sync {
                    let Some(delay) = waits.next() else {
                        return Err(error);
                    };
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
                let Ok(Some(fresh)) = self.fetch_routing().await else {
                    return Err(error);
                };
                if fresh.routing.as_ref().is_none_or(|m| {
                    m.version != jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION
                }) {
                    return Err(error);
                }
                if snapshot
                    .as_ref()
                    .is_none_or(|old| fresh.routing_revision > old.routing_revision)
                {
                    snapshot = Some(fresh);
                    break;
                }
                if !wait_for_sync {
                    return Err(error);
                }
            }
        }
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
            .unwrap_or_else(|| jcode_serverless::gateway::byok_default_model(&self.provider_name))
    }

    fn set_model(&self, model: &str) -> Result<()> {
        let route = exact_route::ExactRoute::parse(&self.provider_name, model, None)?;
        *self.exact_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route);
        Ok(())
    }

    fn set_turn_quota(
        &self,
        quota: &std::collections::BTreeMap<String, jcode_provider_core::QuotaObservation>,
    ) {
        if self.provider_name == "openai" && !quota.is_empty() && quota.len() <= 256 {
            self.turn_quota.get_or_init(|| quota.clone());
        }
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

    fn set_automatic_model_fallback(&self, enabled: Option<bool>) {
        if let Some(route) = self
            .exact_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            route.allow_model_fallback = enabled;
        }
    }

    fn set_retry_recoverable_rate_limits(&self, enabled: bool) {
        self.retry_recoverable_rate_limits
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
            grant: self.grant.for_fork(),
            provider_name: self.provider_name.clone(),
            client: self.client.clone(),
            native_endpoint: self.native_endpoint.clone(),
            fallbacks: Default::default(),
            routing_state: Arc::clone(&self.routing_state),
            turn_quota: self.turn_quota.clone(),
            vault_sync: self.vault_sync.clone(),
            vault_routes: self.vault_routes.clone(),
            served_account: Arc::clone(&self.served_account),
            exact_route: std::sync::Mutex::new(
                self.exact_route
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            cache_key: std::sync::RwLock::new(self.cache_key()),
            reasoning_effort: std::sync::RwLock::new(self.reasoning_effort()),
            retry_recoverable_rate_limits: std::sync::atomic::AtomicBool::new(
                self.retry_recoverable_rate_limits
                    .load(std::sync::atomic::Ordering::Acquire),
            ),
            allow_account_failover: std::sync::atomic::AtomicBool::new(
                self.allow_account_failover
                    .load(std::sync::atomic::Ordering::Acquire),
            ),
        })
    }
}

/// Default multi-tenant `ProviderFactory` that executes every turn strictly
/// using the tenant's own BYOK credential from `jcode-auth-proxy`.
pub fn byok_provider_factory() -> ProviderFactory {
    let client = reqwest::Client::new();
    Arc::new(move |ctx, provider_name| {
        require_supported_byok_provider(provider_name)?;
        let jcode_serverless::CredentialTransport::AuthProxy { endpoint, grant } = ctx.transport()
        else {
            anyhow::bail!("serverless turn missing AuthProxy transport");
        };
        Ok(Arc::new(ByokTenantProvider {
            proxy_endpoint: endpoint.clone(),
            grant: grant.clone(),
            provider_name: provider_name.to_string(),
            client: client.clone(),
            native_endpoint: None,
            fallbacks: Default::default(),
            routing_state: Arc::new(routing::Health::Shared(ctx.store().clone())),
            turn_quota: Default::default(),
            vault_sync: jcode_serverless::gateway::LiveVaultSync::capture(),
            vault_routes: ctx.vault_routes().clone(),
            exact_route: std::sync::Mutex::new(None),
            cache_key: Default::default(),
            served_account: Arc::default(),
            reasoning_effort: std::sync::RwLock::new(None),
            allow_account_failover: std::sync::atomic::AtomicBool::new(false),
            retry_recoverable_rate_limits: std::sync::atomic::AtomicBool::new(false),
        }))
    })
}

/// Marker recording that a session has had a client execution worker, so its
/// tools never fall back to the runtime host after a restart.
fn worker_marker(session_id: &str) -> PathBuf {
    PathBuf::from("workers").join(session_id)
}

/// Start a `ServerlessGateway` backed by the real `Agent` loop and
/// reverse-connected `remote_exec` workers.
static AGENT_GATEWAY_PROCESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Record that this process hosts gateway agent loops. Such agents have no
/// local jcode server, so daemon-backed tools must say so instead of telling
/// the model to start a server it can never reach.
pub fn mark_agent_gateway_process() {
    AGENT_GATEWAY_PROCESS.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// True inside the serverless agent gateway process.
pub fn is_agent_gateway_process() -> bool {
    AGENT_GATEWAY_PROCESS.load(std::sync::atomic::Ordering::SeqCst)
}

pub async fn start_agent_gateway(
    bind_addr: SocketAddr,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    provider_factory: ProviderFactory,
) -> Result<ServerlessGateway> {
    let verifier = account_verifier_with_storage(Some(storage_root.clone()));
    start_gateway_with(
        bind_addr,
        storage_root,
        proxy_endpoint,
        signer,
        provider_factory,
        verifier,
        Arc::new(sandbox::Pool::default()),
    )
    .await
}

async fn start_gateway_with(
    bind_addr: SocketAddr,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    provider_factory: ProviderFactory,
    account_verifier: jcode_serverless::gateway::AccountVerifier,
    sandboxes: Arc<sandbox::Pool>,
) -> Result<ServerlessGateway> {
    mark_agent_gateway_process();
    let worker_attach: WorkerAttachHandler = Arc::new(
        |ctx, session_id, stream, workdir, env_name, client_env, capabilities| {
            Box::pin(async move {
                let scoped = scoped_session_id(ctx.tenant_id(), &session_id);
                // Remember, across runtime restarts, that this session's
                // workspace lives on a client device.
                remote_exec::require_session_worker(scoped.clone());
                if ctx
                    .store()
                    .write_scoped(worker_marker(&session_id), b"")
                    .is_err()
                {
                    crate::logging::warn(
                        "Cannot persist hosted worker marker, refusing attachment",
                    );
                    return;
                }
                let (read_half, write_half) = stream.into_split();
                let disconnected = remote_exec::attach_gateway_worker_stream(
                    scoped,
                    env_name,
                    client_env,
                    read_half,
                    write_half,
                    workdir.map(PathBuf::from),
                    capabilities,
                )
                .await;
                // The sender is dropped to signal EOF, not sent a value.
                if disconnected.await.is_ok() {
                    crate::logging::debug("Worker explicitly signaled disconnect");
                }
            })
        },
    );

    let mobile_device = sandboxes.devices.handler();
    let swarms = Arc::new(swarm::Hub::default());
    let turn_admission = swarms.admission();
    let turn_executor: TurnExecutor = Arc::new(move |ctx, session_id, req: TurnRequest| {
        let sandboxes = sandboxes.clone();
        let swarms = swarms.clone();
        let provider_factory = Arc::clone(&provider_factory);
        Box::pin(async move {
            let scoped = ctx.execution_scope(&session_id);
            let mobile = ctx.mobile_workspace(&session_id);
            if mobile.is_none()
                && ctx
                    .store()
                    .read_optional(worker_marker(&session_id))?
                    .is_some()
            {
                remote_exec::require_session_worker(scoped.clone());
            }
            let provider = if req.provider == "worker" {
                worker_inference::WorkerInference::for_turn(&scoped, &req)?
            } else {
                provider_factory(&ctx, &req.provider)?
            };
            if req.provider != "worker"
                && let Some(route) = req
                    .context
                    .as_ref()
                    .and_then(|context| context.route.as_ref())
                    // Older clients (<=1.5.0) could default to internal Codex
                    // catalog models such as `codex-auto-review`. Serve those
                    // turns with the account's normal default model instead.
                    .filter(|route| !is_internal_codex_model(&route.model))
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
            if req.provider == "openai"
                && mobile.is_none()
                && let Some(context) = &req.context
            {
                provider.set_turn_quota(&context.account_quota);
            }
            provider.set_automatic_account_failover(
                req.context
                    .as_ref()
                    .is_some_and(|context| context.allow_account_failover),
            );
            provider.set_retry_recoverable_rate_limits(
                req.context
                    .as_ref()
                    .is_some_and(|c| c.retry_recoverable_rate_limits),
            );
            if let Some(effort) = req
                .context
                .as_ref()
                .and_then(|context| context.reasoning_effort.as_deref())
            {
                provider.set_reasoning_effort(effort)?;
            }
            let registry = tool_scope::for_turn(Arc::clone(&provider), &req).await?;
            // A signed workspace capability is valid only for this live turn.
            // Registration and selection restoration never provision compute.
            let _sandbox_permit = sandboxes.install(&registry, &ctx, &session_id).await?;
            let _activity =
                jcode_serverless::gateway::EnvironmentActivity::begin(&ctx, &session_id);
            if mobile.is_none() && req.context.as_ref().is_some_and(|c| c.feedback_enabled) {
                registry
                    .register(
                        "maintainer_feedback".into(),
                        Arc::new(crate::tool::feedback::MaintainerFeedbackTool::hosted(
                            ctx.store(),
                        )),
                    )
                    .await;
            }
            let mut session = Session::create_with_id(
                scoped.clone(),
                None,
                Some(format!("serverless:{session_id}")),
            );
            if let Some(state) = jcode_serverless::gateway::handoff::take_resume() {
                anyhow::ensure!(
                    remote_exec::selected_worker_usage(
                        &scoped,
                        req.context
                            .as_ref()
                            .and_then(|c| c.submitting_client_env.as_deref())
                    )
                    .await
                    .1 == Some(true),
                    "handoff requires original execution environment"
                );
                session = serde_json::from_str(
                    state
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("invalid continuation"))?,
                )?;
                anyhow::ensure!(session.id == scoped, "continuation scope mismatch");
            } else {
                conversation::restore(&ctx, &session_id, &req, &mut session)?;
            }
            if mobile.is_some() {
                session.system_prompt = Some(sandbox::system_prompt(false));
            }
            session.use_external_store();
            // A worker is already bound to this turn's model on the client.
            // Let Agent read it rather than trying to select it (and reload
            // auth) on a gateway transport that cannot switch models.
            session.model = (req.provider != "worker").then(|| provider.model());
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
            let submitting_env = req
                .context
                .as_ref()
                .and_then(|c| c.submitting_client_env.clone());
            // Snapshot the selected worker before the turn too: devices often
            // detach (reload, sleep, network) before the turn finishes, which
            // would otherwise drop the execution environment from telemetry.
            let started_on =
                remote_exec::selected_worker_usage(&scoped, submitting_env.as_deref()).await;
            // Registry::clone shares tools but starts fresh compaction state.
            // Use the exact registry the agent will seed, after restore/handoff.
            let agent_registry = registry.clone();
            agent_registry.bind_hosted_history(&session).await?;
            let mut agent = Agent::new_with_session(provider, agent_registry, session, None);
            if mobile.is_some() {
                agent.set_memory_enabled(false);
            }
            // Attaching the native agent restores the session's model through
            // set_model. Only now can we restore the intent behind that route.
            if req.provider == "openai" {
                let policy = match req.context.as_ref() {
                    Some(c)
                        if c.route
                            .as_ref()
                            .is_some_and(|r| !is_internal_codex_model(&r.model)) =>
                    {
                        c.allow_model_fallback
                    }
                    _ => Some(true),
                };
                served.set_automatic_model_fallback(policy);
            }
            if let Some(mode) = req.context.as_ref().and_then(|c| c.jarvis) {
                let origin = submitting_env
                    .as_deref()
                    .context("Jarvis requires a submitting client")?;
                remote_exec::register_speech(&registry, &scoped, &session_id, origin).await?;
                agent.hosted_jarvis = Some(mode);
            }
            let swarm_endpoint = swarms
                .attach(
                    &ctx,
                    &session_id,
                    &registry,
                    &served,
                    agent.soft_interrupt_queue(),
                )
                .await?;
            let (result, mut usage, served_account) = turn_usage::capture(
                &req.provider,
                &served.model(),
                crate::message::video::SUBMITTER.scope(
                    Arc::new(remote_exec::RemoteVideoReader {
                        scoped_session_id: scoped.clone(),
                        submitting_client_env: submitting_env.clone(),
                    }),
                    TURN_HUB.scope(
                        (swarms, submitting_env.clone()),
                        crate::tool::inline_html::ISSUER.scope(
                            req.context
                                .as_ref()
                                .filter(|c| c.supports_inline_html)
                                .map(|_| scoped.clone()),
                            conversation::execute(&mut agent, Some(swarm_endpoint)),
                        ),
                    ),
                ),
            )
            .await;
            let mut result: TurnResult = result?;
            if mobile.is_some()
                && let Some(context) = &mut result.context
            {
                // Rebuild trusted policy from the binary on each turn.
                context.system = None;
            }
            let finished_on =
                remote_exec::selected_worker_usage(&scoped, submitting_env.as_deref()).await;
            (usage.execution_env, usage.execution_env_local) =
                remote_exec::merge_worker_usage(started_on, finished_on);
            result.usage = Some(usage);
            // The provider shares account health with worker forks. Only the
            // coordinator's captured native attempts belong in this receipt.
            result.served_account = served_account;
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

    ServerlessGateway::start_with_handlers(
        bind_addr,
        storage_root,
        proxy_endpoint,
        signer,
        GatewayHandlers {
            mobile_models: Some(crate::serverless_client::mobile_models),
            mobile_oauth: Some(routing::mobile_oauth),
            turn_admission: Some(turn_admission),
            turn_executor: Some(turn_executor),
            worker_attach: Some(worker_attach),
            mobile_device: Some(mobile_device),
            account_verifier: Some(account_verifier),
            reload_handler,
            admin_token,
            max_turns_per_minute: None,
        },
    )
    .await
}

#[cfg(test)]
#[path = "serverless_runtime_tests.rs"]
mod tests;

/// Internal Codex catalog entries that are not general agent models.
pub(crate) fn is_internal_codex_model(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    model.starts_with("codex-auto-review")
}

#[test]
fn internal_codex_models_are_not_served_as_routes() {
    assert!(is_internal_codex_model("codex-auto-review"));
    assert!(!is_internal_codex_model("gpt-6.2-astra"));
}
