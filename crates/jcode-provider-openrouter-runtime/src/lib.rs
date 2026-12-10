#![deny(unsafe_code)]
//! OpenRouter / OpenAI-compatible provider runtime (aggregator with
//! provider-routing features, plus direct profile endpoints like DeepSeek and
//! NVIDIA NIM), moved out of `jcode-base` so provider edits compile only this
//! crate plus a binary relink instead of rebuilding the base -> app-core ->
//! tui spine. The binary's composition root registers a parameterized factory
//! with `jcode_base::provider::external::register_openrouter_factory`.
// Tests hold the std env/home serialization lock across awaits on purpose.
#![cfg_attr(test, allow(clippy::await_holding_lock))]

//! OpenRouter API provider
//!
//! Uses OpenRouter's OpenAI-compatible API to access 200+ models from various providers.
//! Models are fetched dynamically from the API and cached to disk.
//!
//! Features:
//! - Provider routing: Ranks providers using OpenRouter's endpoint API data (throughput, uptime, cost, cache support)
//! - Provider pinning: Pins to a provider per-session for cache locality; refreshes pin on cache hits
//! - Cache support: Automatically injects cache breakpoints when provider supports caching
//! - Manual pinning: Set JCODE_OPENROUTER_PROVIDER or use model@Provider syntax

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::StreamExt;
use jcode_base::config::ReasoningEffortMapConfig;
use jcode_base::provider_catalog::{
    OPENAI_COMPAT_PROFILE, is_safe_env_file_name, is_safe_env_key_name,
    load_api_key_from_env_or_config, load_env_value_from_env_or_config,
    load_openai_compatible_profile_api_key, normalize_api_base, openai_compatible_profile_by_id,
    openai_compatible_profile_id_for_api_base, openai_compatible_profile_static_context_limits,
    openai_compatible_profile_static_models, openai_compatible_profiles,
    resolve_openai_compatible_profile, resolved_provider_http_header_overrides,
    resolved_provider_random_header_candidates,
};
use jcode_message_types::{CacheControl, ContentBlock, Message, Role, StreamEvent, ToolDefinition};
use jcode_provider_core::{CatalogDefault, EventStream, Provider};
pub use jcode_provider_openrouter::{
    EndpointInfo, ModelInfo, ModelPricing, ModelTimestampIndex, ProviderRouting,
    all_model_timestamps, load_endpoints_disk_cache_public, load_model_pricing_disk_cache_public,
    load_model_timestamp_index, model_created_timestamp, model_created_timestamp_from_index,
};
use jcode_provider_openrouter::{
    KIMI_FALLBACK_PROVIDERS, ModelCatalogRefreshState, ModelsCache, ParsedProvider, PinSource,
    ProviderPin, current_unix_secs, known_providers, load_endpoints_disk_cache, parse_model_spec,
    save_disk_cache_with_source_for_namespace_with_headers, save_endpoints_disk_cache,
};
use models_catalog_parse::parse_openai_compatible_models_response;
use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderName};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{RwLock, mpsc};
use tokio_stream::wrappers::ReceiverStream;

mod catalog_fetch;
use catalog_fetch::fetch_models_from_api;

mod endpoint_url;
use endpoint_url::endpoint_url;

mod openai_compatible_runtime;
mod reasoning_support;

mod request_headers;
use request_headers::*;

/// Base delay for exponential backoff (in milliseconds)
const RETRY_BASE_DELAY_MS: u64 = 1000;

/// OpenRouter API base URL
const DEFAULT_API_BASE: &str = "https://openrouter.ai/api/v1";
const DEFAULT_API_KEY_NAME: &str = "OPENROUTER_API_KEY";
const DEFAULT_ENV_FILE: &str = "openrouter.env";
const OPENROUTER_TRANSPORT_STATE_ENV: &str = "JCODE_OPENROUTER_TRANSPORT_STATE";

/// Default model (Claude Opus via OpenRouter). Once the live catalog loads,
/// [`OpenRouterProvider::promote_placeholder_default_model`] can replace it
/// with a newer flagship OpenRouter serves.
const DEFAULT_MODEL: &str = jcode_provider_core::models::DEFAULT_OPENROUTER_MODEL;

/// Which model should replace the placeholder default, if any. Pure so it can
/// be tested without a network catalog.
mod default_selection;
use default_selection::{local_profile, placeholder_model, select_promoted_default};

/// Soft refresh TTL for the model catalog.
///
/// We keep the 24h disk cache for resilience/offline startup, but after this
/// shorter interval we refresh in the background so new models appear quickly
/// without blocking the picker UI.
const MODEL_CATALOG_SOFT_REFRESH_SECS: u64 = 15 * 60;
/// Minimum delay between background refresh attempts.
const MODEL_CATALOG_REFRESH_RETRY_SECS: u64 = 60;
/// Standard OpenRouter catalog freshness window for the inactive-slot refresh
/// path. Matches the shared on-disk model-catalog TTL (24h).
const STANDARD_OPENROUTER_CATALOG_TTL_SECS: u64 = 24 * 60 * 60;

/// Endpoints cache TTL (1 hour) - per-model provider endpoint data
const ENDPOINTS_CACHE_TTL_SECS: u64 = 60 * 60;
const MAX_BACKGROUND_ENDPOINT_REFRESHES: usize = 8;

fn explicit_openrouter_runtime_configured() -> bool {
    [
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENROUTER_ENV_FILE",
        "JCODE_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
    ]
    .iter()
    .any(|var| jcode_env::var_os(var).is_some())
}

fn autodetected_openai_compatible_profile()
-> Option<jcode_base::provider_catalog::ResolvedOpenAiCompatibleProfile> {
    if explicit_openrouter_runtime_configured() {
        return None;
    }

    if load_api_key_from_env_or_config(DEFAULT_API_KEY_NAME, DEFAULT_ENV_FILE).is_some() {
        return None;
    }

    let compat = resolve_openai_compatible_profile(OPENAI_COMPAT_PROFILE);
    if load_api_key_from_env_or_config(&compat.api_key_env, &compat.env_file).is_some() {
        return Some(compat);
    }

    // Check credentials first and only fully resolve (default-model ranking
    // reads each profile's cached catalog from disk) the profiles that match.
    // Resolving every profile up front was wasted work on every provider
    // construction, which the shared server pays on every new client session.
    let mut matches = openai_compatible_profiles()
        .iter()
        .filter(|profile| profile.id != OPENAI_COMPAT_PROFILE.id)
        .filter(|profile| {
            jcode_base::provider_catalog::openai_compatible_profile_is_configured(**profile)
        })
        .map(|profile| resolve_openai_compatible_profile(*profile))
        .collect::<Vec<_>>();

    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

fn configured_api_base() -> String {
    let raw = jcode_env::var("JCODE_OPENROUTER_API_BASE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| autodetected_openai_compatible_profile().map(|profile| profile.api_base))
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string());
    normalize_api_base(&raw).unwrap_or_else(|| {
        jcode_base::logging::warn(&format!(
            "Ignoring invalid JCODE_OPENROUTER_API_BASE '{}'; using {}",
            raw, DEFAULT_API_BASE
        ));
        DEFAULT_API_BASE.to_string()
    })
}

fn configured_api_key_name() -> String {
    let raw = jcode_env::var("JCODE_OPENROUTER_API_KEY_NAME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| autodetected_openai_compatible_profile().map(|profile| profile.api_key_env))
        .unwrap_or_else(|| DEFAULT_API_KEY_NAME.to_string());
    if is_safe_env_key_name(&raw) {
        raw
    } else {
        jcode_base::logging::warn(&format!(
            "Ignoring invalid JCODE_OPENROUTER_API_KEY_NAME '{}'; using {}",
            raw, DEFAULT_API_KEY_NAME
        ));
        DEFAULT_API_KEY_NAME.to_string()
    }
}

fn configured_env_file_name() -> String {
    let raw = jcode_env::var("JCODE_OPENROUTER_ENV_FILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| autodetected_openai_compatible_profile().map(|profile| profile.env_file))
        .unwrap_or_else(|| DEFAULT_ENV_FILE.to_string());
    if is_safe_env_file_name(&raw) {
        raw
    } else {
        jcode_base::logging::warn(&format!(
            "Ignoring invalid JCODE_OPENROUTER_ENV_FILE '{}'; using {}",
            raw, DEFAULT_ENV_FILE
        ));
        DEFAULT_ENV_FILE.to_string()
    }
}

fn load_named_profile_api_key(
    env_key: &str,
    profile: &jcode_base::config::NamedProviderConfig,
) -> Option<String> {
    if let Some(env_file) = profile
        .env_file
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return load_api_key_from_env_or_config(env_key, env_file);
    }

    jcode_env::var(env_key)
        .ok()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn provider_features_enabled(api_base: &str) -> bool {
    if let Ok(raw) = jcode_env::var("JCODE_OPENROUTER_PROVIDER_FEATURES") {
        if let Some(value) = parse_env_bool(&raw) {
            return value;
        }
        jcode_base::logging::warn(&format!(
            "Ignoring invalid JCODE_OPENROUTER_PROVIDER_FEATURES '{}'; expected true/false",
            raw
        ));
    }
    api_base.contains("openrouter.ai")
}

fn model_catalog_enabled() -> bool {
    if let Ok(raw) = jcode_env::var("JCODE_OPENROUTER_MODEL_CATALOG") {
        if let Some(value) = parse_env_bool(&raw) {
            return value;
        }
        jcode_base::logging::warn(&format!(
            "Ignoring invalid JCODE_OPENROUTER_MODEL_CATALOG '{}'; expected true/false",
            raw
        ));
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthHeaderMode {
    AuthorizationBearer,
    ApiKey,
}

fn configured_auth_header_mode() -> AuthHeaderMode {
    let Some(raw) = jcode_env::var("JCODE_OPENROUTER_AUTH_HEADER")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
    else {
        return AuthHeaderMode::AuthorizationBearer;
    };

    match raw.as_str() {
        "authorization" | "authorization-bearer" | "bearer" => AuthHeaderMode::AuthorizationBearer,
        "api-key" | "apikey" => AuthHeaderMode::ApiKey,
        other => {
            jcode_base::logging::warn(&format!(
                "Ignoring invalid JCODE_OPENROUTER_AUTH_HEADER '{}'; expected authorization-bearer or api-key",
                other
            ));
            AuthHeaderMode::AuthorizationBearer
        }
    }
}

fn configured_auth_header_name() -> HeaderName {
    let raw = jcode_env::var("JCODE_OPENROUTER_AUTH_HEADER_NAME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "api-key".to_string());
    HeaderName::from_bytes(raw.as_bytes()).unwrap_or_else(|_| {
        jcode_base::logging::warn(&format!(
            "Ignoring invalid JCODE_OPENROUTER_AUTH_HEADER_NAME '{}'; using api-key",
            raw
        ));
        HeaderName::from_static("api-key")
    })
}

fn configured_dynamic_bearer_provider() -> Option<String> {
    jcode_env::var("JCODE_OPENROUTER_DYNAMIC_BEARER_PROVIDER")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
}

fn configured_allow_no_auth() -> bool {
    jcode_env::var("JCODE_OPENROUTER_ALLOW_NO_AUTH")
        .ok()
        .and_then(|raw| parse_env_bool(&raw))
        .or_else(|| {
            autodetected_openai_compatible_profile().and_then(|profile| {
                if profile.requires_api_key {
                    None
                } else {
                    Some(true)
                }
            })
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRouterTransportState {
    /// Real OpenRouter BYOK. The provider implementation is both the runtime identity
    /// and the HTTP transport.
    OpenRouterApiKey,
    /// Jcode subscription access currently reuses the OpenRouter HTTP slot, but is
    /// not user BYOK/OpenRouter billing.
    JcodeSubscription,
    /// A direct OpenAI-compatible endpoint that needs a user key, Azure credential,
    /// or provider-profile secret while reusing the OpenRouter-compatible transport.
    DirectApiKey,
    /// A direct local/no-auth OpenAI-compatible endpoint, for example Ollama or LM Studio.
    DirectNoAuth,
}

impl OpenRouterTransportState {
    pub fn from_current_env(runtime_provider: Option<&str>) -> Self {
        if let Some(state) = Self::from_env_marker() {
            return state;
        }

        let runtime_provider = runtime_provider
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());

        if matches!(runtime_provider.as_deref(), Some("jcode")) {
            return Self::JcodeSubscription;
        }

        if matches!(runtime_provider.as_deref(), Some("openrouter")) {
            return Self::OpenRouterApiKey;
        }

        if configured_allow_no_auth() {
            return Self::DirectNoAuth;
        }

        if Self::runtime_provider_is_direct_compatible(runtime_provider.as_deref())
            || jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE").is_some()
        {
            return Self::DirectApiKey;
        }

        let api_base = configured_api_base();
        if provider_features_enabled(&api_base) {
            Self::OpenRouterApiKey
        } else {
            Self::DirectApiKey
        }
    }

    fn from_env_marker() -> Option<Self> {
        let raw = jcode_env::var(OPENROUTER_TRANSPORT_STATE_ENV).ok()?;
        let value = raw.trim().to_ascii_lowercase();
        if value.is_empty() {
            return None;
        }

        match value.as_str() {
            "openrouter" | "openrouter-api-key" | "openrouter_byok" | "openrouter-byok" => {
                Some(Self::OpenRouterApiKey)
            }
            "jcode" | "jcode-subscription" | "subscription" => Some(Self::JcodeSubscription),
            "direct" | "direct-api-key" | "openai-compatible" | "compatible-api-key" => {
                Some(Self::DirectApiKey)
            }
            "direct-no-auth" | "no-auth" | "local" => Some(Self::DirectNoAuth),
            other => {
                jcode_base::logging::warn(&format!(
                    "Ignoring invalid {} '{}'; expected openrouter-api-key, jcode-subscription, direct-api-key, or direct-no-auth",
                    OPENROUTER_TRANSPORT_STATE_ENV, other
                ));
                None
            }
        }
    }

    fn runtime_provider_is_direct_compatible(runtime_provider: Option<&str>) -> bool {
        matches!(runtime_provider, Some("openai-compatible" | "azure-openai"))
            || runtime_provider
                .and_then(jcode_base::provider_catalog::openai_compatible_profile_by_id)
                .is_some()
    }

    pub fn accrues_user_api_key_cost(self) -> bool {
        matches!(self, Self::OpenRouterApiKey | Self::DirectApiKey)
    }

    pub fn is_real_openrouter(self) -> bool {
        matches!(self, Self::OpenRouterApiKey)
    }
}

/// Models the Grok CLI chat proxy serves to Grok Build subscribers.
pub const GROK_BUILD_MODELS: &[&str] = &["grok-4.6", "grok-4.5", "grok-code-fast-1"];
const GROK_BUILD_AUTH_LABEL: &str = "Grok Build subscription (Grok CLI OIDC)";

/// Per-turn Grok CLI sampler headers (model override, conversation/request ids).
fn apply_grok_cli_turn_headers(
    mut req: reqwest::RequestBuilder,
    auth: &ProviderAuth,
    model: &str,
    conversation_id: &str,
) -> reqwest::RequestBuilder {
    if matches!(auth, ProviderAuth::GrokCli { .. }) {
        let request_id = uuid::Uuid::new_v4().to_string();
        for (name, value) in jcode_base::auth::grok_build::chat_proxy_turn_headers(
            model,
            conversation_id,
            &request_id,
        ) {
            req = req.header(name, value);
        }
    }
    req
}

#[derive(Debug, Clone)]
enum ProviderAuth {
    AuthorizationBearer {
        token: String,
        label: String,
    },
    HeaderValue {
        header_name: HeaderName,
        value: String,
        label: String,
    },
    AzureEntra {
        label: String,
    },
    /// Grok Build subscription: the Grok CLI OIDC session from
    /// `~/.grok/auth.json`, resolved (and refreshed when expired) per request,
    /// plus the Grok CLI identity headers the chat proxy requires.
    GrokCli {
        label: String,
    },
    None {
        label: String,
    },
}

impl ProviderAuth {
    async fn apply(&self, req: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        match self {
            Self::AuthorizationBearer { token, .. } => Ok(req.bearer_auth(token)),
            Self::HeaderValue {
                header_name, value, ..
            } => Ok(req.header(header_name, value)),
            Self::AzureEntra { .. } => {
                let token = jcode_base::auth::azure::get_bearer_token().await?;
                Ok(req.bearer_auth(token))
            }
            Self::GrokCli { .. } => {
                let token = jcode_base::auth::grok_build::bearer_token(false).await?;
                let mut req = req.bearer_auth(token);
                for (name, value) in jcode_base::auth::grok_build::chat_proxy_identity_headers() {
                    req = req.header(name, value);
                }
                Ok(req)
            }
            Self::None { .. } => Ok(req),
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::AuthorizationBearer { label, .. } => label,
            Self::HeaderValue { label, .. } => label,
            Self::AzureEntra { label } => label,
            Self::GrokCli { label } => label,
            Self::None { label } => label,
        }
    }
}

#[path = "lib_cache_breakpoints.rs"]
mod cache_breakpoints;
use cache_breakpoints::*;
fn models_fingerprint(models: &[ModelInfo]) -> String {
    serde_json::to_string(models).unwrap_or_default()
}

fn endpoints_fingerprint(endpoints: &[EndpointInfo]) -> String {
    serde_json::to_string(endpoints).unwrap_or_default()
}

type EndpointsCache = HashMap<String, (u64, Vec<EndpointInfo>)>;

#[derive(Debug, Default)]
struct EndpointRefreshTracker {
    in_flight: HashSet<String>,
    last_attempt_unix: HashMap<String, u64>,
}

static GLOBAL_ENDPOINT_REFRESH: OnceLock<Mutex<EndpointRefreshTracker>> = OnceLock::new();

fn global_endpoint_refresh() -> &'static Mutex<EndpointRefreshTracker> {
    GLOBAL_ENDPOINT_REFRESH.get_or_init(|| Mutex::new(EndpointRefreshTracker::default()))
}

#[derive(Debug, Default)]
struct ProfileCatalogRefreshTracker {
    in_flight: HashSet<String>,
    last_attempt_unix: HashMap<String, u64>,
    /// Consecutive failed refresh attempts per profile. Used to back off so a
    /// permanently unreachable profile (no credentials, dead endpoint, local
    /// Ollama that is not running) does not re-attempt every
    /// `MODEL_CATALOG_REFRESH_RETRY_SECS` for the lifetime of the process.
    consecutive_failures: HashMap<String, u32>,
}

static GLOBAL_PROFILE_CATALOG_REFRESH: OnceLock<Mutex<ProfileCatalogRefreshTracker>> =
    OnceLock::new();

fn global_profile_catalog_refresh() -> &'static Mutex<ProfileCatalogRefreshTracker> {
    GLOBAL_PROFILE_CATALOG_REFRESH
        .get_or_init(|| Mutex::new(ProfileCatalogRefreshTracker::default()))
}

/// Clear the process-global profile catalog refresh tracker. Tests that
/// assert a refresh fires must not inherit `last_attempt_unix` backoff (or an
/// in-flight marker) recorded by other tests in the same process.
pub fn reset_profile_catalog_refresh_tracker_for_tests() {
    if let Ok(mut state) = global_profile_catalog_refresh().lock() {
        *state = ProfileCatalogRefreshTracker::default();
    }
}

fn begin_profile_catalog_refresh(profile_id: &str) -> bool {
    let Some(now) = current_unix_secs() else {
        return false;
    };
    let Ok(mut state) = global_profile_catalog_refresh().lock() else {
        return false;
    };
    if state.in_flight.contains(profile_id) {
        return false;
    }
    if let Some(last) = state.last_attempt_unix.get(profile_id)
        && now.saturating_sub(*last)
            < profile_catalog_retry_delay_secs(
                state
                    .consecutive_failures
                    .get(profile_id)
                    .copied()
                    .unwrap_or(0),
            )
    {
        return false;
    }
    state.in_flight.insert(profile_id.to_string());
    state.last_attempt_unix.insert(profile_id.to_string(), now);
    true
}

fn finish_profile_catalog_refresh(profile_id: &str) {
    if let Ok(mut state) = global_profile_catalog_refresh().lock() {
        state.in_flight.remove(profile_id);
    }
}

#[path = "catalog_retry.rs"]
mod catalog_retry;
use catalog_retry::{
    finish_profile_catalog_refresh_with_outcome, profile_catalog_retry_delay_secs,
};

/// Resolve merged header overrides for a named profile, surfacing invalid
/// config to the caller (constructors propagate it as a hard error).
fn resolved_profile_http_header_overrides(
    global: &jcode_base::config::ProviderConfig,
    profile: Option<&jcode_base::config::NamedProviderConfig>,
    source_label: &str,
) -> Result<HeaderMap> {
    resolved_provider_http_header_overrides(global, profile, source_label)
}

/// Resolve global-only header overrides, logging invalid config and falling
/// back to no overrides so background refreshes keep running.
fn resolved_global_http_header_overrides_or_log(
    global: &jcode_base::config::ProviderConfig,
    source_label: &str,
) -> HeaderMap {
    match resolved_provider_http_header_overrides(global, None, source_label) {
        Ok(headers) => headers,
        Err(err) => {
            jcode_base::logging::warn(&format!(
                "Ignoring invalid provider header overrides from {}: {}",
                source_label, err
            ));
            HeaderMap::new()
        }
    }
}

fn resolved_global_random_header_candidates_or_log(
    global: &jcode_base::config::ProviderConfig,
    source_label: &str,
) -> std::collections::BTreeMap<String, Vec<String>> {
    match resolved_provider_random_header_candidates(global, None, source_label) {
        Ok(candidates) => candidates,
        Err(err) => {
            jcode_base::logging::warn(&format!(
                "Ignoring invalid provider random header overrides from {}: {}",
                source_label, err
            ));
            std::collections::BTreeMap::new()
        }
    }
}

pub fn maybe_schedule_openai_compatible_profile_catalog_refresh(
    profile: jcode_base::provider_catalog::OpenAiCompatibleProfile,
    context: &'static str,
) -> bool {
    let resolved = jcode_base::provider_catalog::resolve_openai_compatible_profile(profile);
    if !begin_profile_catalog_refresh(&resolved.id) {
        return false;
    }

    // True when this refresh will target the built-in profile endpoint: a
    // same-named [providers.<id>] block exists but did not redirect it. In that
    // case the headers must also come from the built-in source (global
    // [provider] only), never from the user block, so a custom gateway's
    // private credentials cannot reach the built-in service.
    let builtin_endpoint =
        jcode_base::provider_catalog::openai_compatible_profile_by_id(&resolved.id)
            .and_then(|builtin| normalize_api_base(builtin.api_base))
            .is_some_and(|builtin_base| builtin_base == resolved.api_base);

    let Some(api_base) = normalize_api_base(&resolved.api_base) else {
        finish_profile_catalog_refresh(&resolved.id);
        return false;
    };
    let auth = if let Some(key) = load_openai_compatible_profile_api_key(&resolved) {
        ProviderAuth::AuthorizationBearer {
            token: key,
            label: resolved.api_key_env.clone(),
        }
    } else if !resolved.requires_api_key {
        ProviderAuth::None {
            label: "local endpoint (no auth)".to_string(),
        }
    } else {
        finish_profile_catalog_refresh(&resolved.id);
        return false;
    };

    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        finish_profile_catalog_refresh(&resolved.id);
        return false;
    };

    // Endpoint and headers must come from the same source. When this
    // refresh targets the built-in profile endpoint (a same-named
    // [providers.<id>] block did not redirect it), borrowing that block's
    // headers would send a custom gateway's private credentials to the
    // built-in service, so only global [provider] overrides apply there.
    let headers = if builtin_endpoint {
        resolved_global_http_header_overrides_or_log(
            &jcode_base::config::config().provider,
            "[provider]",
        )
    } else {
        resolved_profile_http_header_overrides(
            &jcode_base::config::config().provider,
            jcode_base::config::config().providers.get(&resolved.id),
            &resolved.id,
        )
        .unwrap_or_else(|err| {
            jcode_base::logging::warn(&format!(
                "Ignoring invalid provider header overrides, using none: {err}"
            ));
            HeaderMap::new()
        })
    };

    let random_candidates = if builtin_endpoint {
        Arc::new(resolved_global_random_header_candidates_or_log(
            &jcode_base::config::config().provider,
            "[provider]",
        ))
    } else {
        Arc::new(
            resolved_provider_random_header_candidates(
                &jcode_base::config::config().provider,
                jcode_base::config::config().providers.get(&resolved.id),
                &resolved.id,
            )
            .unwrap_or_else(|err| {
                jcode_base::logging::warn(&format!(
                    "Ignoring invalid provider random header overrides, using none: {err}"
                ));
                std::collections::BTreeMap::new()
            }),
        )
    };

    let profile_id = resolved.id.clone();
    let display_name = resolved.display_name.clone();
    let previous_fingerprint =
        jcode_provider_openrouter::load_disk_cache_entry_for_namespace(&profile_id)
            .map(|cache| models_fingerprint(&cache.models))
            .unwrap_or_default();
    handle.spawn(async move {
        let models_cache = Arc::new(RwLock::new(ModelsCache::default()));
        let result = fetch_models_from_api(
            jcode_provider_core::shared_http_client(),
            api_base,
            auth,
            headers,
            random_candidates,
            // Same shared rotation window as the live provider would use.
            std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(
                    jcode_base::provider_catalog::effective_random_headers_rotation_requests(
                        &jcode_base::config::config().provider,
                        jcode_base::config::config().providers.get(&resolved.id),
                    ),
                ),
            )),
            models_cache,
            Some(profile_id.clone()),
        )
        .await;
        let succeeded = result.is_ok();
        match result {
            Ok(models) => {
                let updated = models_fingerprint(&models) != previous_fingerprint;
                if updated {
                    jcode_base::logging::info(&format!(
                        "Refreshed OpenAI-compatible profile model catalog in background ({}): {} via {} models",
                        context,
                        display_name,
                        models.len()
                    ));
                    jcode_base::bus::Bus::global().publish_models_updated();
                } else {
                    jcode_base::logging::info(&format!(
                        "OpenAI-compatible profile model catalog refresh produced no material change ({}): {} via {} models",
                        context,
                        display_name,
                        models.len()
                    ));
                }
            }
            Err(error) => jcode_base::logging::info(&format!(
                "Failed to refresh OpenAI-compatible profile model catalog in background ({}): {} ({})",
                context, display_name, error
            )),
        }
        finish_profile_catalog_refresh_with_outcome(&profile_id, succeeded);
    });

    true
}

/// Schedule a background refresh of the *standard* OpenRouter model catalog
/// (the `openrouter` cache namespace), even when standard OpenRouter is not the
/// active provider occupying the shared OpenRouter/OpenAI-compatible runtime
/// slot.
///
/// This matters when a direct OpenAI-compatible profile (e.g. NVIDIA NIM, Groq)
/// is the startup default: that profile owns the single shared slot, so the
/// standard OpenRouter catalog would otherwise never be fetched and its models
/// (e.g. `openrouter/owl-alpha`) would never appear in `/model`. The model
/// picker reads the standard catalog from the `openrouter` disk-cache namespace
/// via `configured_standard_openrouter_profile_routes`; this populates it.
pub fn maybe_schedule_standard_openrouter_catalog_refresh(context: &'static str) -> bool {
    // This always targets canonical openrouter.ai with OPENROUTER_API_KEY and
    // writes to the dedicated `openrouter` cache namespace. It must run even
    // when JCODE_OPENROUTER_* env vars are set by an active named profile
    // (e.g. NVIDIA NIM via `[providers.mynvidia]`, which sets
    // JCODE_OPENROUTER_API_BASE to the NVIDIA endpoint): that profile owns the
    // shared slot and points the live runtime elsewhere, but standard
    // OpenRouter's catalog still needs its own refresh so `/model` can list it
    // (issue #292). Hence we deliberately ignore the shared-slot runtime env.
    let Some(api_key) = load_api_key_from_env_or_config(DEFAULT_API_KEY_NAME, DEFAULT_ENV_FILE)
    else {
        return false;
    };

    let namespace = "openrouter";

    // Only refresh when the cached standard catalog is missing or stale. A
    // present-but-stale cache is the common upgrade case: a user who first ran
    // an older build (before a model like `openrouter/owl-alpha` existed) has a
    // non-empty `openrouter` namespace cache that would otherwise never update
    // while a direct profile owns the shared slot. Reuse the shared 24h catalog
    // TTL so we self-heal on the next picker render after an upgrade.
    let cache_is_fresh = current_unix_secs()
        .zip(jcode_provider_openrouter::load_disk_cache_entry_for_namespace(namespace))
        .map(|(now, cache)| {
            !cache.models.is_empty()
                && now.saturating_sub(cache.cached_at) < STANDARD_OPENROUTER_CATALOG_TTL_SECS
        })
        .unwrap_or(false);
    if cache_is_fresh {
        return false;
    }

    if !begin_profile_catalog_refresh(namespace) {
        return false;
    }

    let Some(api_base) = normalize_api_base(DEFAULT_API_BASE) else {
        finish_profile_catalog_refresh(namespace);
        return false;
    };

    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        finish_profile_catalog_refresh(namespace);
        return false;
    };

    let auth = ProviderAuth::AuthorizationBearer {
        token: api_key,
        label: DEFAULT_API_KEY_NAME.to_string(),
    };
    let previous_fingerprint =
        jcode_provider_openrouter::load_disk_cache_entry_for_namespace(namespace)
            .map(|cache| models_fingerprint(&cache.models))
            .unwrap_or_default();
    handle.spawn(async move {
        let models_cache = Arc::new(RwLock::new(ModelsCache::default()));
        let result = fetch_models_from_api(
            jcode_provider_core::shared_http_client(),
            api_base,
            auth,
            // The standard OpenRouter catalog targets canonical openrouter.ai;
            // only global [provider] overrides apply (no named profile).
            resolved_global_http_header_overrides_or_log(
                &jcode_base::config::config().provider,
                "openrouter",
            ),
            Arc::new(resolved_global_random_header_candidates_or_log(
                &jcode_base::config::config().provider,
                "openrouter",
            )),
            std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(
                    jcode_base::config::config().provider.random_headers_rotation_requests,
                ),
            )),
            models_cache,
            Some(namespace.to_string()),
        )
        .await;
        let succeeded = result.is_ok();
        match result {
            Ok(models) => {
                let updated = models_fingerprint(&models) != previous_fingerprint;
                if updated {
                    jcode_base::logging::info(&format!(
                        "Refreshed standard OpenRouter model catalog in background ({}): {} models",
                        context,
                        models.len()
                    ));
                    jcode_base::bus::Bus::global().publish_models_updated();
                } else {
                    jcode_base::logging::info(&format!(
                        "Standard OpenRouter model catalog refresh produced no material change ({}): {} models",
                        context,
                        models.len()
                    ));
                }
            }
            Err(error) => jcode_base::logging::info(&format!(
                "Failed to refresh standard OpenRouter model catalog in background ({}): {}",
                context, error
            )),
        }
        finish_profile_catalog_refresh_with_outcome(namespace, succeeded);
    });

    true
}

/// Per-instance credential resolver: constructed once, invoked at every use so
/// env-file edits take effect without a process restart (issue #1386).
type AuthResolver = Arc<dyn Fn() -> anyhow::Result<ProviderAuth> + Send + Sync>;

pub struct OpenRouterProvider {
    client: Client,
    model: Arc<RwLock<String>>,
    /// Only an unconfigured, unused built-in model may follow the catalog.
    /// Clear under the model lock even when the chosen ID equals DEFAULT_MODEL.
    catalog_default: CatalogDefault,
    reasoning_effort: Arc<RwLock<Option<String>>>,
    api_base: String,
    auth: AuthResolver,
    supports_provider_features: bool,
    supports_model_catalog: bool,
    profile_id: Option<String>,
    /// The built-in Azure route uses Responses; a named profile with the same ID does not.
    builtin_azure: bool,
    /// Explicit `supports_reasoning_effort` override from named-profile config.
    /// `None` means auto-detect (deepseek profile id or DeepSeek-family model).
    reasoning_effort_support: Option<bool>,
    disable_reasoning_heuristics: bool,
    /// Per-model `(supports effort, default effort)` overrides from a named profile.
    static_reasoning_config: HashMap<String, (Option<bool>, Option<String>)>,
    max_tokens: Option<u32>,
    /// Extra top-level JSON object fields merged into every chat/completions
    /// request body (e.g. NVIDIA NIM DeepSeek-V4 `chat_template_kwargs`).
    /// Resolved once at construction from named-profile config or the
    /// `JCODE_OPENAI_EXTRA_BODY` env/env-file value.
    extra_body: Option<serde_json::Map<String, Value>>,
    static_models: Vec<String>,
    static_context_limits: HashMap<String, usize>,
    /// Explicit per-model image-input capability from named-provider `models[].input`.
    /// Missing entries mean unspecified and preserve the provider-level fallback.
    static_image_input_support: HashMap<String, bool>,
    /// Per-model display names from named-provider `models[].display_name`.
    /// Used by `available_models_display` so the picker shows the user-configured
    /// alias instead of the raw upstream id (opencode `name` field parity).
    static_model_display_names: HashMap<String, String>,
    /// Reverse lookup: display name (lowercased) -> raw model id. Populated
    /// alongside `static_model_display_names` so `set_model` can convert the
    /// display-name alias the picker sends back to the raw id the upstream
    /// API expects.
    static_display_name_to_id: HashMap<String, String>,
    /// Per-model reasoning support from named-provider `models[].reasoning`.
    /// `Some(true)` enables the effort ladder for that model even when the
    /// provider-level flag is unset (opencode `reasoning: bool` parity).
    static_model_reasoning: HashMap<String, bool>,
    /// Per-model reasoning-effort maps from named-provider config
    /// (`models[].reasoning_map`, opencode-style per-level mapping: rung ->
    /// wire value or disabled). Presence of a non-empty map declares the
    /// model accepts the OpenAI-style `reasoning_effort` field.
    static_model_reasoning_maps: HashMap<String, ReasoningEffortMapConfig>,
    /// Per-model max output tokens from named-provider `models[].max_output_tokens`
    /// (opencode `limit.output` parity). Overrides the runtime's default.
    static_model_max_output_tokens: HashMap<String, u32>,
    /// Provider-level display name from named-provider `display_name`.
    /// Overrides the raw profile id in `runtime_display_name`.
    display_name: Option<String>,
    send_openrouter_headers: bool,
    /// Stable per-conversation identifier sent as `x-opencode-session` to
    /// OpenCode (Zen / Go) endpoints, which require it for routing (issue #1167).
    /// Each provider instance (and each `fork()`) gets a fresh UUID.
    conversation_id: String,
    models_cache: Arc<RwLock<ModelsCache>>,
    model_catalog_refresh: Arc<Mutex<ModelCatalogRefreshState>>,
    /// Provider routing preferences
    provider_routing: Arc<RwLock<ProviderRouting>>,
    /// Pinned provider for this session (cache-aware)
    provider_pin: Arc<Mutex<Option<ProviderPin>>>,
    /// In-memory cache of per-model endpoint data
    endpoints_cache: Arc<RwLock<EndpointsCache>>,
    /// Background refresh state for per-model endpoint data
    endpoint_refresh: Arc<Mutex<EndpointRefreshTracker>>,
    /// Config-driven HTTP header overrides (User-Agent and arbitrary extra
    /// headers) applied last to every outgoing request, so they win over any
    /// built-in header. Resolved once at construction by merging the global
    /// `[provider]` config with the active named profile (profile wins per
    /// header name).
    http_header_overrides: HeaderMap,
    /// Config-driven random header candidates; one value per name is picked
    /// per request (rotated per `random_headers_rotation_requests`), winning
    /// over same-named static overrides. Arc'd: the map can be large and is
    /// shared across spawns, never deep-cloned per request.
    random_header_candidates: Arc<std::collections::BTreeMap<String, Vec<String>>>,
    /// Shared rotation state so all requests to this profile count against
    /// the same window, including background refreshes and retries.
    random_header_rotation: Arc<Mutex<jcode_base::provider_catalog::RandomHeaderRotation>>,
}

impl OpenRouterProvider {
    fn effective_http_header_overrides(&self) -> HeaderMap {
        let mut rotation = self
            .random_header_rotation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        jcode_base::provider_catalog::effective_provider_http_header_overrides(
            &self.http_header_overrides,
            &self.random_header_candidates,
            &mut rotation,
        )
    }

    /// Resolve a stored effort for request time: swarm sentinels go through
    /// the configured root effort, and when a per-model reasoning map exists
    /// the root must be one of its enabled rungs. A map that enables only
    /// `high` means the endpoint accepts exactly the mapped values, so the
    /// default root (`low`) would send an unlisted rung; clamp to the highest
    /// enabled rung in that case, mirroring how `available_efforts` presents
    /// the map's ladder to the user.
    fn resolve_swarm_root_effort_for_request(&self, effort: &str) -> String {
        let effort_key = effort.trim().to_ascii_lowercase();
        if !jcode_provider_core::SWARM_EFFORTS.contains(&effort_key.as_str()) {
            return effort.to_string();
        }
        let root = jcode_base::prompt::swarm_root_reasoning_effort(effort).unwrap_or("low");
        if let Some(map) = self.model_reasoning_map()
            && !map.is_disabled(root)
            && map.resolve(root).is_some()
        {
            return root.to_string();
        }
        self.model_reasoning_map()
            .map(|map| {
                map.rungs()
                    .filter(|(_, rung)| !rung.disabled)
                    .map(|(key, _)| key)
                    .last()
                    .unwrap_or(root)
                    .to_string()
            })
            .unwrap_or_else(|| root.to_string())
    }

    /// Full request-time effort resolution for the Responses API branch: the
    /// swarm sentinel resolves to its map-valid root (above), then the
    /// per-model map translates the rung to its wire value. Disabled rungs
    /// resolve to `None` so no `reasoning` field is sent.
    fn resolve_request_reasoning_effort(&self, effort: &str) -> Option<String> {
        let effort_key = effort.trim().to_ascii_lowercase();
        if jcode_provider_core::SWARM_EFFORTS.contains(&effort_key.as_str()) {
            let root = self.resolve_swarm_root_effort_for_request(effort);
            return self.resolve_request_reasoning_effort(&root);
        }
        if let Some(map) = self.model_reasoning_map() {
            return if map.is_disabled(effort) {
                None
            } else {
                map.resolve(effort).or_else(|| Some(effort.to_string()))
            };
        }
        (effort != "none").then(|| effort.to_string())
    }

    /// Apply a real (already resolved) effort without changing the stored swarm mode.
    fn apply_resolved_reasoning_effort(
        &self,
        request: &mut Value,
        effort: &str,
        strict_openai_schema: bool,
    ) -> bool {
        // A configured reasoning map is authoritative for the wire value: the
        // stored effort is the user-facing rung, and the map names the exact
        // `reasoning_effort` value the endpoint expects for it (opencode
        // per-level mapping parity). Explicitly mapped wire values are sent
        // literally, including "none" — the implicit built-in convention of
        // omitting the field for "none" does not apply to explicit maps.
        // Disabled rungs are never sent; unlisted rungs fall through to the
        // built-in identity ladder.
        if let Some(map) = self.model_reasoning_map() {
            if map.is_disabled(effort) {
                return false;
            }
            if let Some(wire_value) = map.resolve(effort) {
                request["reasoning_effort"] = serde_json::json!(wire_value);
                return true;
            }
        }
        if self.supports_deepseek_reasoning_effort() {
            let effort = match effort {
                "minimal" => "low",
                "xhigh" => "high",
                other => other,
            };
            // Opted-in compatible endpoints may require explicit `none` to disable thinking.
            // Preserve omission for built-in and heuristic provider contracts.
            if effort == "none" && self.reasoning_effort_support != Some(true) {
                return false;
            }
            request["reasoning_effort"] = serde_json::json!(effort);
        } else if self.supports_openai_reasoning_effort() {
            // Strict endpoints such as Mistral reject the UX alias `max`.
            let effort = if strict_openai_schema && effort == "max" {
                "xhigh"
            } else {
                effort
            };
            // Opted-in compatible endpoints may require explicit `none` to disable thinking.
            // Preserve omission for built-in and heuristic provider contracts.
            if effort == "none" && self.reasoning_effort_support != Some(true) {
                return false;
            }
            request["reasoning_effort"] = serde_json::json!(effort);
        } else if Self::profile_supports_unified_reasoning(
            self.profile_id.as_deref(),
            self.send_openrouter_headers,
        ) {
            let effort = if effort == "max" { "xhigh" } else { effort };
            request["reasoning"] = serde_json::json!({"effort": effort});
        } else {
            return false;
        }
        true
    }

    fn model_snapshot(&self) -> String {
    fn profile_supports_reasoning_effort(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("deepseek"))
    }

    fn profile_supports_openai_reasoning_effort(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("zai"))
    }

    /// Per-model `reasoning` override from named-provider config.
    /// Returns `Some(true)` when the model is explicitly flagged as reasoning-
    /// capable, `Some(false)` when disabled, and `None` when unspecified (fall
    /// back to the provider-level detection). Mirrors opencode's per-model
    /// `reasoning: bool`.
    fn normalized_model_key(model: &str) -> String {
        model.trim().to_ascii_lowercase()
    }

    fn model_reasoning_override_for_key(&self, model_key: &str) -> Option<bool> {
        self.static_model_reasoning.get(model_key).copied()
    }

    fn max_output_tokens_for_key(&self, model_key: &str) -> Option<u32> {
        self.static_model_max_output_tokens
            .get(model_key)
            .copied()
            .or(self.max_tokens)
    }

    /// Resolve a model identifier that may be a display-name alias back to the
    /// raw upstream id. The picker shows display names from
    /// `models[].display_name`, and `set_model` receives whatever the picker
    /// sent. Without this reverse lookup the display name would leak to the
    /// upstream API and be rejected as an invalid model id.
    ///
    /// Raw model ids are the selection identity: when a caller passes a string
    /// that is itself a configured raw id (case-insensitive), it must never be
    /// reinterpreted as some other model's display-name alias, even if a
    /// sibling model carries that string as its label.
    fn resolve_display_name_to_id(&self, model: &str) -> String {
        let key = model.trim().to_ascii_lowercase();
        if key.is_empty() {
            return model.trim().to_string();
        }
        if self
            .static_models
            .iter()
            .any(|id| id.to_ascii_lowercase() == key)
        {
            return model.trim().to_string();
        }
        if let Some(raw_id) = self.static_display_name_to_id.get(&key) {
            return raw_id.clone();
        }
        model.trim().to_string()
    }

    /// DeepSeek-family models accept the DeepSeek-style top-level
    /// `reasoning_effort` request field regardless of which OpenAI-compatible
    /// gateway serves them (issue #352: profiles like opencode-go serve
    /// DeepSeek V4 but were rejected by the profile-id-only check).
    fn model_key_is_deepseek_family(model_key: &str) -> bool {
        model_key.contains("deepseek")
    }

    /// Does this runtime accept the DeepSeek-style `reasoning_effort` field?
    /// Priority: per-model `reasoning` override (only for DeepSeek-family
    /// models), then explicit named-profile config override, then the
    /// dedicated deepseek profile, then the active model family for direct
    /// compat endpoints (never for real OpenRouter, which uses unified
    /// reasoning).
    ///
    /// The per-model `reasoning` override is `Some(true)`/`Some(false)`, but it
    /// only forces *this* DeepSeek path on for DeepSeek-family models. A
    /// `reasoning: true` on a GPT-family model must enable the OpenAI ladder
    /// instead, so we gate the override on the model family here and in
    /// `supports_openai_reasoning_effort`.
    pub(crate) fn supports_deepseek_reasoning_effort(&self) -> bool {
        let model_key = self.model_key_snapshot();
        // A configured reasoning map declares the exact wire values this
        // model accepts, so it overrides the DeepSeek family auto-detection:
        // the OpenAI-style ladder with mapped values applies instead.
        if self.model_reasoning_map().is_some() {
            return false;
        }
        if let Some(per_model) = self.model_reasoning_override_for_key(&model_key) {
            // Per-model override is authoritative for reasoning support, but
            // it does not change *which* effort ladder applies: a DeepSeek
            // model gets the DeepSeek ladder, a GPT-family model gets the
            // OpenAI ladder. `false` force-disables this path either way.
            if !per_model {
                return false;
            }
            return Self::model_key_is_deepseek_family(&model_key);
        }
        if let Some(explicit) = self.reasoning_effort_support {
            return explicit;
        }
        if Self::profile_supports_reasoning_effort(self.profile_id.as_deref()) {
            return true;
        }
        !self.disable_reasoning_heuristics
            && !Self::profile_supports_unified_reasoning(
                self.profile_id.as_deref(),
                self.send_openrouter_headers,
            )
            && Self::model_key_is_deepseek_family(&model_key)
    }

    /// GPT-family reasoning models (gpt-5.x, codex variants, o-series) accept
    /// the standard OpenAI `reasoning_effort` request field on any
    /// OpenAI-compatible gateway that proxies them (e.g. OpenCode Zen serving
    /// `gpt-5.3-codex-spark`). Real OpenRouter uses unified reasoning instead.
    fn model_key_is_openai_reasoning_family(model_key: &str) -> bool {
        model_key.starts_with("gpt-5")
            || model_key == "gpt-6.1-sol"
            || model_key.contains("codex")
            || model_key.starts_with("o1")
            || model_key.starts_with("o3")
            || model_key.starts_with("o4")
            || model_key.starts_with("o5")
    }

    /// Does this runtime accept the OpenAI-style `reasoning_effort` field for
    /// the active model? Only for direct compat endpoints serving GPT-family
    /// reasoning models, and only when no explicit config override or
    /// DeepSeek-style support already applies.
    ///
    /// The per-model `reasoning` override mirrors the gating in
    /// `supports_deepseek_reasoning_effort`: `false` force-disables this path,
    /// `true` enables it only for GPT-family models (DeepSeek-family models
    /// get the DeepSeek ladder instead).
    pub(crate) fn supports_openai_reasoning_effort(&self) -> bool {
        let model_key = self.model_key_snapshot();
        if let Some(per_model) = self.model_reasoning_override_for_key(&model_key) {
            if !per_model {
                return false;
            }
            // A reasoning map is an explicit declaration that this model accepts
            // the OpenAI-style `reasoning_effort` field, stronger than family
            // detection: it wins even for DeepSeek-family model ids (the map
            // names the wire values the endpoint actually accepts).
            if self.model_reasoning_map().is_some() {
                return true;
            }
            // `reasoning: true` enables the OpenAI `reasoning_effort` ladder for
            // any model that is not DeepSeek-family (DeepSeek models get the
            // DeepSeek ladder via `supports_deepseek_reasoning_effort`). This
            // covers GPT-family reasoning models *and* generic custom models
            // on OpenAI-compatible gateways that accept the standard
            // `reasoning_effort` field but don't match the family auto-detection.
            return !Self::model_key_is_deepseek_family(&model_key);
        }
        // Even without a per-model `reasoning` flag, a configured reasoning map
        // declares the endpoint accepts `reasoning_effort` for this model.
        if self.model_reasoning_map().is_some() {
            return true;
        }
        if self.reasoning_effort_support == Some(false) {
            return false;
        }
        if self.builtin_azure
            || Self::profile_supports_openai_reasoning_effort(self.profile_id.as_deref())
        {
            return true;
        }
        !self.disable_reasoning_heuristics
            && !Self::profile_supports_unified_reasoning(
                self.profile_id.as_deref(),
                self.send_openrouter_headers,
            )
            && Self::model_key_is_openai_reasoning_family(&model_key)
    }

    fn model_key_snapshot(&self) -> String {
        // try_read, not a blocking read: these capability lookups run on the
        // sync request-setup path where a contended tokio RwLock would panic or
        // block the reactor. A held write lock (model switch or placeholder
        // promotion) degrades to an empty key, which every lookup treats as an
        // unknown model instead of crashing mid-request.
        self.model
            .try_read()
            .map(|model| Self::normalized_model_key(&model))
            .unwrap_or_default()
    }

    async fn model_for_request(&self, messages: &[Message], resume: Option<&str>) -> String {
        if !self.catalog_default.pending() {
            return self.model.read().await.clone();
        }
        // A background fetch (or a sibling fork) can have updated the shared
        // cache since startup. Never wait on the network to start a turn.
        let mut model = self.model.write().await;
        let first_turn = self.catalog_default.take_first_turn(messages, resume);
        if first_turn
            && let Ok(cache) = self.models_cache.try_read()
            && cache.fetched
            && let Some(best) = select_promoted_default(
                self.profile_id.as_deref().unwrap_or("openrouter"),
                &model,
                &cache.models,
            )
        {
            *model = best;
        }
        if first_turn && model.is_empty() && local_profile(self.profile_id.as_deref()) {
            // No dispatch will take place. A later refresh can still initialize
            // this unused slot. Never reopen a resumed or in-progress session.
            self.catalog_default.set_pending(true);
        }
        model.clone()
    }

    fn model_reasoning_config(&self) -> Option<&(Option<bool>, Option<String>)> {
        let model = self.model_key_snapshot().trim().to_ascii_lowercase();
        self.static_reasoning_config.get(&model)
    }

    /// Per-model reasoning-effort map from named-provider config, when the
    /// active model has a non-empty `reasoning_map`. The map is authoritative
    /// for both which rungs are selectable and which wire value each rung
    /// sends (opencode per-level mapping parity).
    fn model_reasoning_map(&self) -> Option<&ReasoningEffortMapConfig> {
        let model = self.model_key_snapshot().trim().to_ascii_lowercase();
        self.static_model_reasoning_maps
            .get(&model)
            .filter(|map| !map.is_empty())
    }

    fn configured_compat_effort() -> &'static str {
        jcode_base::config::config()
            .provider
            .openai_reasoning_effort
            .as_deref()
            .unwrap_or("low")
    }

    fn configured_effort_for_model(&self) -> Option<String> {
        let model_reasoning_map = self.model_reasoning_map();
        if model_reasoning_map.is_some() {
            // A configured map is authoritative for this model: the configured
            // default effort must be one of its enabled rungs. The wire value
            // is resolved at request time, so we store the rung itself.
            let raw = self
                .model_reasoning_config()
                .and_then(|config| config.1.clone())
                .or_else(|| {
                    jcode_base::config::config()
                        .provider
                        .openai_reasoning_effort
                        .clone()
                })?;
            let rung = raw.trim().to_ascii_lowercase();
            if rung.is_empty() {
                return None;
            }
            // Swarm sentinels are UI modes, not map rungs: preserve them
            // before the map lookup so a `swarm` default (including one
            // inherited from openai_reasoning_effort) is not silently
            // dropped to None (greptile F9, PR 1879).
            if jcode_provider_core::SWARM_EFFORTS.contains(&rung.as_str()) {
                return Some(rung);
            }
            let map = model_reasoning_map?;
            // Only enabled rungs are valid defaults; `resolve` rejects disabled
            // and absent rungs.
            map.resolve(&rung)?;
            return Some(rung);
        }
        self.model_reasoning_config()
            .and_then(|config| config.1.clone())
            .or_else(|| {
                if self.builtin_azure {
                    jcode_base::auth::azure::load_reasoning_effort()
                } else {
                    Some(Self::configured_compat_effort().into())
                }
            })
            .and_then(|effort| self.normalize_reasoning_effort_for_self(&effort))
    }

    pub(crate) fn supports_any_reasoning_effort(&self) -> bool {
        self.supports_deepseek_reasoning_effort()
            || self.supports_openai_reasoning_effort()
            || Self::profile_supports_unified_reasoning(
                self.profile_id.as_deref(),
                self.send_openrouter_headers,
            )
    }

    pub(crate) fn normalize_reasoning_effort_for_self(&self, effort: &str) -> Option<String> {
        // A configured reasoning map defines the valid rungs exactly: enabled
        // rungs are accepted as-is (they are user-facing rung names, not wire
        // values), disabled ones are rejected. The wire translation happens at
        // request time. Swarm sentinels (both `swarm` and `swarm-deep`) are
        // Jcode UI modes, not provider rungs, so they pass through untouched
        // (resolved to the root effort before any map lookup at request time);
        // letting them reach the map or the family normalizers would silently
        // clear the stored effort.
        let effort_key = effort.trim().to_ascii_lowercase();
        if jcode_provider_core::SWARM_EFFORTS.contains(&effort_key.as_str()) {
            return Some(effort_key);
        }
        if let Some(map) = self.model_reasoning_map() {
            let rung = effort.trim().to_ascii_lowercase();
            if rung.is_empty() {
                return None;
            }
            return map.resolve(&rung).map(|_| rung);
        }
        if self.supports_deepseek_reasoning_effort() {
            Self::normalize_reasoning_effort(effort)
        } else if self.supports_openai_reasoning_effort() {
            Self::normalize_openai_reasoning_effort(effort)
        } else {
            Self::normalize_unified_reasoning_effort(effort)
        }
    }

    /// Display-only effort actually sent to the backend when the switchable
    /// `/effort` state is empty. Reads the `extra_body` fields that can carry
    /// an effort on strict-schema OpenAI-compatible endpoints:
    /// - top-level `reasoning_effort` (DeepSeek/OpenAI style),
    /// - `reasoning` = `{ "effort": ... }` (unified style),
    /// - `chat_template_kwargs` = `{ "reasoning_effort": ... }` (NVIDIA NIM style).
    ///
    /// Returns nothing when the switchable effort is already set, so live
    /// `/effort` changes always win in the UI.
    pub(crate) fn extra_body_reasoning_effort(&self) -> Option<String> {
        if self
            .reasoning_effort
            .try_read()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
        {
            return None;
        }
        let extra = self.extra_body.as_ref()?;
        let effort = extra
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .or_else(|| {
                extra
                    .get("reasoning")
                    .and_then(Value::as_object)
                    .and_then(|reasoning| reasoning.get("effort"))
                    .and_then(Value::as_str)
            })
            .or_else(|| {
                extra
                    .get("chat_template_kwargs")
                    .and_then(Value::as_object)
                    .and_then(|kwargs| kwargs.get("reasoning_effort"))
                    .and_then(Value::as_str)
            })?;
        let effort = effort.trim();
        if effort.is_empty() {
            return None;
        }
        Some(effort.to_ascii_lowercase())
    }

    /// Initial reasoning effort at construction. Named/compat profiles that
    /// support effort honor the user's configured `openai_reasoning_effort`
    /// (issue #352: previously hardcoded to None so the config was ignored).
    ///
    /// The per-model `reasoning` override (opencode `reasoning: bool`) also
    /// enables effort for the default model even when the provider-level flag
    /// is unset. The configured effort is normalized with the ladder that
    /// actually applies to the default model (DeepSeek vs OpenAI), so a
    /// `minimal`/`xhigh` value is not silently dropped for GPT-family or
    /// generic models.
    fn initial_reasoning_effort(
        reasoning_effort_support: Option<bool>,
        profile_id: Option<&str>,
        model_key: &str,
        per_model_reasoning: Option<bool>,
    ) -> Option<String> {
        let provider_supported = reasoning_effort_support.unwrap_or(
            Self::profile_supports_reasoning_effort(profile_id)
                || Self::profile_supports_openai_reasoning_effort(profile_id),
        );
        // The per-model override mirrors supports_deepseek/openai_reasoning_effort:
        // `Some(false)` force-disables, `Some(true)` enables for the matching family.
        let deepseek_family = Self::model_key_is_deepseek_family(model_key);
        let openai_family = Self::model_key_is_openai_reasoning_family(model_key);
        let supported = match per_model_reasoning {
            Some(false) => false,
            Some(true) => true,
            None => provider_supported,
        };
        if !supported {
            return None;
        }
        // Normalize with the ladder that will actually be used at request time
        // so OpenAI-only rungs (minimal, xhigh) are not rejected for non-DeepSeek
        // models. If reasoning is enabled purely via the per-model override on a
        // non-DeepSeek model, the OpenAI ladder applies (see
        // supports_openai_reasoning_effort). The default comes from the shared
        // compat-effort config ("low" when unset, issue #352).
        let effort = Self::configured_compat_effort();
        if per_model_reasoning == Some(true) && !deepseek_family {
            Self::normalize_openai_reasoning_effort(effort)
        } else if per_model_reasoning == Some(true) && deepseek_family {
            Self::normalize_reasoning_effort(effort)
        } else if !provider_supported && deepseek_family {
            // Auto-detected DeepSeek model on a direct compat endpoint.
            Self::normalize_reasoning_effort(effort)
        } else if !provider_supported && openai_family {
            // Auto-detected GPT-family model on a direct compat endpoint.
            Self::normalize_openai_reasoning_effort(effort)
        } else if Self::profile_supports_openai_reasoning_effort(profile_id) {
            Self::normalize_openai_reasoning_effort(effort)
        } else {
            Self::normalize_reasoning_effort(effort)
        }
    }

    fn profile_rejects_image_input(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("deepseek") || id.eq_ignore_ascii_case("zai"))
    }

    fn normalize_reasoning_effort(raw: &str) -> Option<String> {
        let value = raw.trim().to_ascii_lowercase();
        if value.is_empty() {
            return None;
        }
        match value.as_str() {
            "none" | "low" | "medium" | "high" | "max" | "swarm" => Some(value),
            // Match the existing OpenAI UX: accept unknown non-empty effort values
            // by snapping to the strongest setting instead of rejecting the command.
            other => {
                jcode_base::logging::info(&format!(
                    "Warning: Ignoring unsupported DeepSeek reasoning effort '{}'; expected none|low|medium|high|max.",
                    other
                ));
                None
            }
        }
    }

    fn normalize_openai_reasoning_effort(raw: &str) -> Option<String> {
        let value = raw.trim().to_ascii_lowercase();
        if value.is_empty() {
            return None;
        }
        match value.as_str() {
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "swarm" => {
                Some(value)
            }
            other => {
                jcode_base::logging::info(&format!(
                    "Warning: Ignoring unsupported OpenAI-compatible reasoning effort '{}'.",
                    other
                ));
                None
            }
        }
    }

    fn normalize_unified_reasoning_effort(raw: &str) -> Option<String> {
        let value = raw.trim().to_ascii_lowercase();
        if value.is_empty() {
            return None;
        }
        match value.as_str() {
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "swarm" => Some(value),
            "max" => Some("xhigh".to_string()),
            other => {
                jcode_base::logging::info(&format!(
                    "Warning: Ignoring unsupported OpenRouter reasoning effort '{}'; expected none|minimal|low|medium|high|xhigh|max alias.",
                    other
                ));
                None
            }
        }
    }

    fn configured_max_tokens(_profile_id: Option<&str>) -> Option<u32> {
        if let Ok(raw) = jcode_env::var("JCODE_OPENROUTER_MAX_TOKENS") {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                return None;
            }
            match trimmed.parse::<u32>() {
                Ok(0) => return None,
                Ok(value) => return Some(value),
                Err(_) => jcode_base::logging::warn(&format!(
                    "Ignoring invalid JCODE_OPENROUTER_MAX_TOKENS '{}'; expected a positive integer or auto",
                    raw
                )),
            }
        }

        None
    }

    /// Resolve extra request-body fields for an OpenAI-compatible/OpenRouter
    /// provider.
    ///
    /// Sources, in precedence order (later overrides earlier):
    /// 1. An optional named-profile `extra_body` config object.
    /// 2. The `JCODE_OPENAI_EXTRA_BODY` env var (or the same key inside the
    ///    profile's `.env` file), parsed as a JSON object string.
    ///
    /// This lets users inject non-standard parameters that some backends
    /// require, e.g. NVIDIA NIM DeepSeek-V4 reasoning models need
    /// `chat_template_kwargs = { "thinking": true, "reasoning_effort": "high" }`
    /// or they silently hang instead of responding (issue #341).
    ///
    /// Returns `None` when nothing is configured. Invalid input is logged and
    /// ignored rather than failing provider construction.
    fn resolve_extra_body(
        config: Option<&serde_json::Value>,
        env_file: &str,
    ) -> Option<serde_json::Map<String, Value>> {
        let mut merged = serde_json::Map::new();

        if let Some(value) = config {
            match value.as_object() {
                Some(object) => {
                    for (key, val) in object {
                        merged.insert(key.clone(), val.clone());
                    }
                }
                None => jcode_base::logging::warn(
                    "Ignoring provider `extra_body`: expected a table/object of top-level request fields",
                ),
            }
        }

        if let Some(raw) = load_env_value_from_env_or_config("JCODE_OPENAI_EXTRA_BODY", env_file) {
            match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(object)) => {
                    for (key, val) in object {
                        merged.insert(key, val);
                    }
                }
                Ok(_) => jcode_base::logging::warn(
                    "Ignoring JCODE_OPENAI_EXTRA_BODY: expected a JSON object string, e.g. {\"chat_template_kwargs\":{\"thinking\":true}}",
                ),
                Err(err) => jcode_base::logging::warn(&format!(
                    "Ignoring invalid JCODE_OPENAI_EXTRA_BODY JSON: {err}"
                )),
            }
        }

        if merged.is_empty() {
            None
        } else {
            Some(merged)
        }
    }

    /// Provider-specific request fields that built-in profiles need by default.
    /// User-supplied `JCODE_OPENAI_EXTRA_BODY` values win.
    fn with_profile_default_extra_body(
        profile_id: Option<&str>,
        extra: Option<serde_json::Map<String, Value>>,
    ) -> Option<serde_json::Map<String, Value>> {
        if profile_id != Some("venice") {
            return extra;
        }
        // Venice prepends its own system prompt unless told not to, which
        // would compete with jcode's agent instructions.
        let mut merged = extra.unwrap_or_default();
        let params = merged
            .entry("venice_parameters")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(params) = params.as_object_mut() {
            params
                .entry("include_venice_system_prompt")
                .or_insert(Value::Bool(false));
        }
        Some(merged)
    }

    pub fn supports_provider_routing_features(&self) -> bool {
        self.supports_provider_features
    }

    /// Human-facing label for the runtime backing this provider instance.
    ///
    /// Unlike the env-var based [`jcode_base::provider_catalog::runtime_provider_display_name`],
    /// this reads the instance's own `profile_id`/`api_base`, so it stays correct
    /// after a runtime `/model` switch to a different OpenAI-compatible profile
    /// (e.g. NVIDIA NIM) even though `name()` is fixed at `"openrouter"`.
    pub fn runtime_display_name(&self) -> String {
        if self.is_jcode_subscription_runtime() {
            return jcode_base::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string();
        }

        // User-configured `display_name` from the named-provider profile wins
        // over the built-in catalog and the raw profile id.
        if let Some(display) = self.display_name.as_deref() {
            return display.to_string();
        }

        // Direct OpenAI-compatible profile (NVIDIA NIM, DeepSeek, Z.AI, ...).
        if let Some(profile_id) = self.profile_id.as_deref() {
            if self.builtin_azure {
                return "Azure OpenAI".to_string();
            }
            if let Some(profile) = openai_compatible_profile_by_id(profile_id) {
                return profile.display_name.to_string();
            }
            return profile_id.to_string();
        }

        // Non-aggregator endpoint without a known profile id: classify by base
        // URL so custom OpenAI-compatible endpoints don't masquerade as the
        // public OpenRouter aggregator.
        if !self.supports_provider_features {
            if let Some(profile_id) =
                jcode_base::provider_catalog::openai_compatible_profile_id_for_api_base(
                    &self.api_base,
                )
                && let Some(profile) = openai_compatible_profile_by_id(profile_id)
            {
                return profile.display_name.to_string();
            }
            if jcode_env::var("JCODE_RUNTIME_PROVIDER")
                .ok()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("azure-openai"))
            {
                return "Azure OpenAI".to_string();
            }
            if !self.api_base.contains("openrouter.ai") {
                return "OpenAI-compatible".to_string();
            }
        }

        "OpenRouter".to_string()
    }

    pub fn direct_openai_compatible_route_parts(&self) -> Option<(String, String, String)> {
        if self.supports_provider_features {
            return None;
        }

        if self.is_jcode_subscription_runtime() {
            return Some((
                jcode_base::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
                jcode_base::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string(),
                self.api_base.clone(),
            ));
        }
        if self.builtin_azure {
            return Some((
                "Azure OpenAI".to_string(),
                "openrouter".to_string(),
                self.api_base.clone(),
            ));
        }

        let provider_label = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                self.profile_id
                    .as_deref()
                    .map(|profile_id| {
                        openai_compatible_profile_by_id(profile_id)
                            .map(|profile| profile.display_name.to_string())
                            .unwrap_or_else(|| profile_id.to_string())
                    })
                    .unwrap_or_else(|| "OpenAI-compatible".to_string())
            });
        let api_method = self
            .profile_id
            .as_deref()
            .map(|profile_id| format!("openai-compatible:{}", profile_id))
            .unwrap_or_else(|| "openai-compatible".to_string());

        Some((provider_label, api_method, self.api_base.clone()))
    }

    /// The account/device flow exchanges its one-time browser approval for a
    /// scoped `JCODE_API_KEY`, then routes through the OpenAI-compatible
    /// transport slot. Keep that implementation detail out of model-picker
    /// labels: the captured auth label is per-instance and remains stable even
    /// if another provider changes the process environment later.
    fn is_jcode_subscription_runtime(&self) -> bool {
        !self.supports_provider_features
            && self.api_base.trim_end_matches('/')
                == jcode_base::subscription_catalog::DEFAULT_JCODE_API_BASE.trim_end_matches('/')
            && (self.auth)()
                .map(|auth| {
                    auth.label()
                        .eq_ignore_ascii_case(jcode_base::subscription_catalog::JCODE_API_KEY_ENV)
                })
                .unwrap_or(false)
    }

    pub fn new_named_openai_compatible(
        profile_name: &str,
        profile: &jcode_base::config::NamedProviderConfig,
    ) -> Result<Self> {
        // The OpenRouter/OpenAI-compatible catalog cache helpers are currently
        // process-env scoped. Named provider profiles are constructed directly
        // in several CLI/TUI paths, so make sure their cache namespace is active
        // before any model-cache reads/writes happen. Without this, a custom
        // endpoint can accidentally display the default OpenRouter catalog.
        jcode_base::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", profile_name);
        let api_base = normalize_api_base(&profile.base_url).ok_or_else(|| {
            anyhow::anyhow!("Provider profile '{}' has invalid base_url", profile_name)
        })?;
        let auth_profile = profile.clone();
        let auth: AuthResolver = Arc::new(move || {
            let key_env = auth_profile
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let key_label = key_env.unwrap_or("inline api_key").to_string();
            let key = key_env
                .and_then(|name| load_named_profile_api_key(name, &auth_profile))
                .or_else(|| auth_profile.api_key.clone());
            Ok(match auth_profile.auth {
                jcode_base::config::NamedProviderAuth::None => ProviderAuth::None {
                    label: "local endpoint (no auth)".to_string(),
                },
                jcode_base::config::NamedProviderAuth::Bearer => {
                    ProviderAuth::AuthorizationBearer {
                        token: key.ok_or_else(|| {
                            anyhow::anyhow!("{} not found in environment", key_label)
                        })?,
                        label: key_label,
                    }
                }
                jcode_base::config::NamedProviderAuth::Header => ProviderAuth::HeaderValue {
                    header_name: HeaderName::from_bytes(
                        auth_profile
                            .auth_header
                            .as_deref()
                            .unwrap_or("api-key")
                            .as_bytes(),
                    )?,
                    value: key
                        .ok_or_else(|| anyhow::anyhow!("{} not found in environment", key_label))?,
                    label: key_label,
                },
            })
        });
        auth()?;
        let model = profile
            .default_model
            .clone()
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let model_key = Self::normalized_model_key(&model);
        let static_models = profile
            .models
            .iter()
            .map(|m| m.id.trim())
            .filter(|id| !id.is_empty())
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let static_context_limits = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                model
                    .context_window
                    .map(|limit| (id.to_ascii_lowercase(), limit))
            })
            .collect::<HashMap<_, _>>();
        let static_image_input_support = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() || model.input.is_empty() {
                    return None;
                }
                let supports_images = model
                    .input
                    .iter()
                    .any(|input| input.eq_ignore_ascii_case("image"));
                Some((id.to_ascii_lowercase(), supports_images))
            })
            .collect::<HashMap<_, _>>();
        let static_reasoning_config = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() || (model.reasoning.is_none() && model.reasoning_effort.is_none())
                {
                    return None;
                }
                Some((
                    id.to_ascii_lowercase(),
                    (model.reasoning, model.reasoning_effort.clone()),
                ))
            })
            .collect::<HashMap<_, _>>();
        let static_model_display_names = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                model
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(|display| (id.to_ascii_lowercase(), display.to_string()))
            })
            .collect::<HashMap<_, _>>();
        let static_display_name_to_id = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                model
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(|display| (display.to_ascii_lowercase(), id.to_string()))
            })
            .collect::<HashMap<_, _>>();
        let static_model_reasoning = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                model
                    .reasoning
                    .map(|reasoning| (id.to_ascii_lowercase(), reasoning))
            })
            .collect::<HashMap<_, _>>();
        let static_model_reasoning_maps = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                let map = model.reasoning_map.as_ref()?;
                if map.is_empty() {
                    return None;
                }
                Some((id.to_ascii_lowercase(), map.clone()))
            })
            .collect::<HashMap<_, _>>();
        let default_model_reasoning = static_model_reasoning.get(&model_key).copied();
        let static_model_max_output_tokens = profile
            .models
            .iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                model
                    .max_output_tokens
                    .map(|limit| (id.to_ascii_lowercase(), limit as u32))
            })
            .collect::<HashMap<_, _>>();
        let display_name = profile
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        let provider = Self {
            client: jcode_provider_core::shared_http_client(),
            model: Arc::new(RwLock::new(model.clone())),
            catalog_default: CatalogDefault::default(),
            reasoning_effort: Arc::new(RwLock::new(Self::initial_reasoning_effort(
                profile.supports_reasoning_effort,
                Some(profile_name),
                &model_key,
                default_model_reasoning,
            ))),
            api_base,
            auth,
            supports_provider_features: matches!(
                profile.provider_type,
                jcode_base::config::NamedProviderType::OpenRouter
            ) || profile.provider_routing
                || profile.allow_provider_pinning,
            supports_model_catalog: profile.model_catalog
                || matches!(
                    profile.provider_type,
                    jcode_base::config::NamedProviderType::OpenRouter
                ),
            profile_id: Some(profile_name.to_string()),
            builtin_azure: false,
            reasoning_effort_support: profile.supports_reasoning_effort,
            disable_reasoning_heuristics: profile.disable_reasoning_heuristics,
            static_reasoning_config,
            max_tokens: Self::configured_max_tokens(Some(profile_name)),
            extra_body: Self::resolve_extra_body(
                profile.extra_body.as_ref(),
                profile
                    .env_file
                    .as_deref()
                    .filter(|name| is_safe_env_file_name(name))
                    .unwrap_or(DEFAULT_ENV_FILE),
            ),
            static_models,
            static_context_limits,
            static_image_input_support,
            static_model_display_names,
            static_display_name_to_id,
            static_model_reasoning,
            static_model_reasoning_maps,
            static_model_max_output_tokens,
            display_name,
            send_openrouter_headers: false,
            conversation_id: new_conversation_id(),
            models_cache: Arc::new(RwLock::new(ModelsCache::default())),
            model_catalog_refresh: Arc::new(Mutex::new(ModelCatalogRefreshState::default())),
            provider_routing: Arc::new(RwLock::new(ProviderRouting::default())),
            provider_pin: Arc::new(Mutex::new(None)),
            endpoints_cache: Arc::new(RwLock::new(HashMap::new())),
            endpoint_refresh: Arc::new(Mutex::new(EndpointRefreshTracker::default())),
            http_header_overrides: resolved_profile_http_header_overrides(
                &jcode_base::config::config().provider,
                Some(profile),
                profile_name,
            )?,
            random_header_candidates: Arc::new(resolved_provider_random_header_candidates(
                &jcode_base::config::config().provider,
                Some(profile),
                profile_name,
            )?),
            random_header_rotation: Arc::new(Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(
                    jcode_base::provider_catalog::effective_random_headers_rotation_requests(
                        &jcode_base::config::config().provider,
                        Some(profile),
                    ),
                ),
            )),
        };
        let initial_effort = if provider.supports_any_reasoning_effort() {
            provider.configured_effort_for_model()
        } else {
            None
        };
        if let Ok(mut effort) = provider.reasoning_effort.try_write() {
            *effort = initial_effort;
        }
        Ok(provider)
    }

    /// Return true if this model is a Kimi K2/K2.5 variant (Moonshot).
    fn is_kimi_model(model: &str) -> bool {
        jcode_provider_openrouter::is_kimi_model(model)
    }

    /// Strip a session-routing `<profile>:` prefix from a model spec.
    ///
    /// Session restore persists models as `<provider-key>:<model>` (see
    /// `MultiProvider::model_switch_request_for_session_*`). For a standalone
    /// `OpenRouterProvider` bound to a named OpenAI-compatible profile, that
    /// prefix is a routing token, not part of the model id, and must not reach
    /// the wire. We strip it when:
    /// - the spec has a `:` separator, and
    /// - the prefix is NOT a built-in routing prefix
    ///   (`explicit_model_provider_prefix`), and
    /// - the prefix matches either this provider's own `profile_id` or a known
    ///   built-in OpenAI-compatible profile id.
    ///
    /// Built-in routing prefixes (`claude:`, `openai:`, `copilot:`, ...) are
    /// left intact so switching the active provider from a saved session still
    /// round-trips verbatim.
    fn strip_session_profile_prefix<'a>(&self, model: &'a str) -> &'a str {
        let Some((prefix, rest)) = model.split_once(':') else {
            return model;
        };
        if jcode_provider_core::explicit_model_provider_prefix(model).is_some() {
            return model;
        }
        let rest = rest.trim();
        if rest.is_empty() {
            return model;
        }
        let prefix = prefix.trim();
        let matches_known_profile = self
            .profile_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(prefix))
            || openai_compatible_profile_by_id(prefix).is_some()
            // A user-defined named provider profile (`[providers.<name>]` in
            // config.toml) is also a valid session-routing prefix. The shared
            // server may boot via the deferred-auth path without binding this
            // provider's `profile_id`, so without this check a `<name>:` prefix
            // (e.g. `cline:`) would leak verbatim to the upstream API and be
            // rejected with a 404 model_not_found.
            || jcode_base::config::config()
                .providers
                .keys()
                .any(|id| id.eq_ignore_ascii_case(prefix));
        if matches_known_profile { rest } else { model }
    }

    /// Return true when this request targets Moonshot's dedicated Kimi coding
    /// endpoint (`https://api.kimi.com/coding/v1`, default model
    /// `kimi-for-coding`). That endpoint enables thinking server-side and
    /// rejects any assistant tool-call message that lacks `reasoning_content`
    /// (issue #322). The endpoint's own model id (`kimi-for-coding`) is not
    /// caught by `is_kimi_model`, so detect it by profile/api-base/model.
    fn is_kimi_coding_endpoint(&self, model: &str) -> bool {
        self.profile_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case("kimi"))
            || is_kimi_coding_api_base(&self.api_base)
            || is_kimi_model_name(model)
    }

    /// Parse thinking override from env. Values: "enabled"/"disabled"/"auto".
    /// Returns Some(true)=force enable, Some(false)=force disable, None=auto.
    fn thinking_override() -> Option<bool> {
        let raw = jcode_env::var("JCODE_OPENROUTER_THINKING").ok()?;
        let value = raw.trim().to_lowercase();
        match value.as_str() {
            "enabled" | "enable" | "on" | "true" | "1" => Some(true),
            "disabled" | "disable" | "off" | "false" | "0" => Some(false),
            "auto" | "" => None,
            other => {
                jcode_base::logging::info(&format!(
                    "Warning: Unsupported JCODE_OPENROUTER_THINKING '{}'; expected enabled/disabled/auto",
                    other
                ));
                None
            }
        }
    }

    /// Detect providers that strictly enforce the OpenAI-compatible schema and
    /// reject the non-standard `reasoning_content` message field and top-level
    /// `thinking` request field. Mistral's API returns 422 "Extra inputs are
    /// not permitted" when either is present (issue #261).
    fn strict_openai_schema_endpoint(profile_id: Option<&str>, api_base: &str) -> bool {
        if profile_id
            .map(|id| id.eq_ignore_ascii_case("mistral"))
            .unwrap_or(false)
        {
            return true;
        }
        api_base.to_ascii_lowercase().contains("mistral.ai")
    }

    pub fn new() -> Result<Self> {
        let new_start = std::time::Instant::now();
        let autodetected_profile = autodetected_openai_compatible_profile();
        let autodetect_ms = new_start.elapsed().as_millis();
        let api_base = configured_api_base();
        let supports_provider_features = provider_features_enabled(&api_base);
        let supports_model_catalog = model_catalog_enabled();
        let send_openrouter_headers = supports_provider_features;
        let auth: AuthResolver = Arc::new(Self::resolve_auth);
        let auth_start = std::time::Instant::now();
        auth()?;
        jcode_base::logging::info(&format!(
            "[TIMING] openrouter_new: autodetect={}ms, auth={}ms, before_auth={}ms",
            autodetect_ms,
            auth_start.elapsed().as_millis(),
            auth_start.duration_since(new_start).as_millis()
        ));
        let profile_id = jcode_env::var("JCODE_OPENROUTER_CACHE_NAMESPACE")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
            .filter(|id| id == "azure-openai" || openai_compatible_profile_by_id(id).is_some())
            .or_else(|| {
                autodetected_profile
                    .as_ref()
                    .map(|profile| profile.id.clone())
            })
            .or_else(|| {
                openai_compatible_profile_id_for_api_base(&api_base).map(ToString::to_string)
            });
        let builtin_azure = profile_id.as_deref() == Some("azure-openai")
            && configured_api_key_name() == jcode_base::auth::azure::API_KEY_ENV
            && configured_env_file_name() == jcode_base::auth::azure::ENV_FILE;
        let static_context_limits = profile_id
            .as_deref()
            .and_then(openai_compatible_profile_by_id)
            .map(openai_compatible_profile_static_context_limits)
            .unwrap_or_default();
        let static_models = jcode_env::var("JCODE_OPENROUTER_STATIC_MODELS")
            .ok()
            .map(|raw| {
                raw.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| {
                autodetected_profile
                    .as_ref()
                    .and_then(|profile| openai_compatible_profile_by_id(&profile.id))
                    .map(openai_compatible_profile_static_models)
                    .unwrap_or_default()
            });

        if jcode_env::var_os("JCODE_OPENROUTER_CACHE_NAMESPACE").is_none()
            && let Some(profile) = autodetected_profile.as_ref()
        {
            jcode_base::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", &profile.id);
        }

        let explicit_model = jcode_env::var("JCODE_OPENROUTER_MODEL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        // Profile activation disables autodetection by setting the API base.
        // Resolve its own default and endpoint (including key-based overrides)
        // rather than inheriting a different profile's catalog or model.
        let profile = autodetected_profile.or_else(|| {
            profile_id
                .as_deref()
                .and_then(openai_compatible_profile_by_id)
                .map(resolve_openai_compatible_profile)
        });
        let auto_select_model = explicit_model.is_none()
            && jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE").is_none()
            && match profile_id.as_deref() {
                None | Some("openrouter") => {
                    supports_provider_features && api_base == DEFAULT_API_BASE
                }
                Some(id) => {
                    jcode_base::provider_catalog::profile_uses_catalog_default(id)
                        && profile.as_ref().is_some_and(|p| {
                            p.id == id
                                && normalize_api_base(&p.api_base).as_deref() == Some(&api_base)
                        })
                }
            };
        let model = explicit_model
            .or_else(|| {
                // A cache namespace alone is not evidence this endpoint owns
                // the built-in profile's installed models.
                profile
                    .filter(|_| auto_select_model || !local_profile(profile_id.as_deref()))
                    .and_then(|p| p.default_model)
            })
            .unwrap_or_else(|| placeholder_model(profile_id.as_deref()));

        // Parse provider routing from environment
        let provider_routing = if supports_provider_features {
            Self::parse_provider_routing()
        } else {
            ProviderRouting::default()
        };
        let max_tokens = Self::configured_max_tokens(profile_id.as_deref());
        let extra_body = Self::with_profile_default_extra_body(
            profile_id.as_deref(),
            Self::resolve_extra_body(None, &configured_env_file_name()),
        );
        jcode_base::logging::info(&format!(
            "[TIMING] openrouter_new: pre_struct={}ms",
            new_start.elapsed().as_millis()
        ));

        Ok(Self {
            client: jcode_provider_core::shared_http_client(),
            model: Arc::new(RwLock::new(model.clone())),
            catalog_default: CatalogDefault::new(auto_select_model),
            reasoning_effort: Arc::new(RwLock::new(if builtin_azure {
                jcode_base::auth::azure::load_reasoning_effort()
                    .as_deref()
                    .and_then(Self::normalize_openai_reasoning_effort)
            } else {
                Self::initial_reasoning_effort(
                    None,
                    profile_id.as_deref(),
                    &Self::normalized_model_key(&model),
                    None,
                )
            })),
            api_base,
            auth,
            supports_provider_features,
            supports_model_catalog,
            profile_id,
            builtin_azure,
            reasoning_effort_support: None,
            disable_reasoning_heuristics: false,
            static_reasoning_config: HashMap::new(),
            max_tokens,
            extra_body,
            static_models,
            static_context_limits,
            static_image_input_support: HashMap::new(),
            static_model_display_names: HashMap::new(),
            static_display_name_to_id: HashMap::new(),
            static_model_reasoning: HashMap::new(),
            static_model_reasoning_maps: HashMap::new(),
            static_model_max_output_tokens: HashMap::new(),
            display_name: None,
            send_openrouter_headers,
            conversation_id: new_conversation_id(),
            models_cache: Arc::new(RwLock::new(ModelsCache::default())),
            model_catalog_refresh: Arc::new(Mutex::new(ModelCatalogRefreshState::default())),
            provider_routing: Arc::new(RwLock::new(provider_routing)),
            provider_pin: Arc::new(Mutex::new(None)),
            endpoints_cache: Arc::new(RwLock::new(HashMap::new())),
            endpoint_refresh: Arc::new(Mutex::new(EndpointRefreshTracker::default())),
            // Global [provider] overrides only: this runtime has no named
            // profile, so there is no per-profile layer to merge.
            http_header_overrides: resolved_profile_http_header_overrides(
                &jcode_base::config::config().provider,
                None,
                "[provider]",
            )?,
            random_header_candidates: Arc::new(resolved_provider_random_header_candidates(
                &jcode_base::config::config().provider,
                None,
                "[provider]",
            )?),
            random_header_rotation: Arc::new(Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(
                    jcode_base::config::config()
                        .provider
                        .random_headers_rotation_requests,
                ),
            )),
        })
    }

    /// Grok Build subscription over the Grok CLI chat proxy
    /// (`https://cli-chat-proxy.grok.com/v1`, OpenAI-compatible).
    ///
    /// Auth is the Grok CLI OIDC session, not `XAI_API_KEY`. The token is read
    /// from `auth.json` for every request so refreshes (by Jcode or the Grok
    /// CLI) are picked up without rebuilding the provider. Jcode owns tools.
    pub fn new_grok_build_subscription(model: &str) -> Self {
        let static_models = GROK_BUILD_MODELS
            .iter()
            .map(|model| model.to_string())
            .collect::<Vec<_>>();
        let static_context_limits = GROK_BUILD_MODELS
            .iter()
            .map(|model| {
                let limit = if model.contains("grok-code-fast") {
                    256_000
                } else {
                    500_000
                };
                (model.to_string(), limit)
            })
            .collect();
        Self {
            client: jcode_provider_core::shared_http_client(),
            model: Arc::new(RwLock::new(model.to_string())),
            catalog_default: CatalogDefault::default(),
            reasoning_effort: Arc::new(RwLock::new(None)),
            api_base: jcode_base::auth::grok_build::chat_proxy_base_url(),
            auth: Arc::new(|| {
                Ok(ProviderAuth::GrokCli {
                    label: GROK_BUILD_AUTH_LABEL.to_string(),
                })
            }),
            supports_provider_features: false,
            // The official CLI discovers releases through GET /v1/models.
            // Static models remain only an offline/pre-discovery fallback.
            supports_model_catalog: true,
            profile_id: Some("grok-build".to_string()),
            builtin_azure: false,
            reasoning_effort_support: Some(false),
            disable_reasoning_heuristics: true,
            static_reasoning_config: HashMap::new(),
            max_tokens: Self::configured_max_tokens(None),
            extra_body: None,
            static_models,
            static_context_limits,
            static_image_input_support: HashMap::new(),
            static_model_display_names: HashMap::new(),
            static_display_name_to_id: HashMap::new(),
            static_model_reasoning: HashMap::new(),
            static_model_reasoning_maps: HashMap::new(),
            static_model_max_output_tokens: HashMap::new(),
            display_name: None,
            send_openrouter_headers: false,
            conversation_id: new_conversation_id(),
            models_cache: Arc::new(RwLock::new(ModelsCache::default())),
            model_catalog_refresh: Arc::new(Mutex::new(ModelCatalogRefreshState::default())),
            provider_routing: Arc::new(RwLock::new(ProviderRouting::default())),
            provider_pin: Arc::new(Mutex::new(None)),
            endpoints_cache: Arc::new(RwLock::new(HashMap::new())),
            endpoint_refresh: Arc::new(Mutex::new(EndpointRefreshTracker::default())),
            // Grok build-subscription requests carry identity headers set by
            // the dedicated client defaults, so no config overrides apply.
            http_header_overrides: HeaderMap::new(),
            random_header_candidates: Arc::new(std::collections::BTreeMap::new()),
            random_header_rotation: Arc::new(Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::default(),
            )),
        }
    }

    /// Grok's ordinary constructor accepts an explicit model. Only the fresh
    /// subscription path opts into automatic selection, including warm starts.
    pub fn new_automatic_grok_build_subscription(fallback: &str) -> Self {
        let mut provider = Self::new_grok_build_subscription(fallback);
        provider.catalog_default = CatalogDefault::new(true);
        if let Some(cache) = provider.load_usable_model_disk_cache_entry() {
            provider.promote_placeholder_default_model(&cache.models);
        }
        provider
    }

    pub fn new_openrouter_api_key_runtime() -> Result<Self> {
        let auth: AuthResolver = Arc::new(|| {
            let api_key = load_api_key_from_env_or_config(DEFAULT_API_KEY_NAME, DEFAULT_ENV_FILE)
                .ok_or_else(|| {
                let path = jcode_base::storage::app_config_dir()
                    .map(|dir| dir.join(DEFAULT_ENV_FILE).display().to_string())
                    .unwrap_or_else(|_| DEFAULT_ENV_FILE.to_string());
                anyhow::anyhow!(
                    "{} not found in environment or {}",
                    DEFAULT_API_KEY_NAME,
                    path
                )
            })?;
            Ok(ProviderAuth::AuthorizationBearer {
                token: api_key,
                label: DEFAULT_API_KEY_NAME.to_string(),
            })
        });
        auth()?;

        Ok(Self {
            client: jcode_provider_core::shared_http_client(),
            model: Arc::new(RwLock::new(
                jcode_base::provider_catalog::newest_released_model_for_openai_compatible_profile(
                    "openrouter",
                )
                .unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            )),
            catalog_default: CatalogDefault::new(true),
            reasoning_effort: Arc::new(RwLock::new(None)),
            api_base: DEFAULT_API_BASE.to_string(),
            auth,
            supports_provider_features: true,
            supports_model_catalog: true,
            profile_id: None,
            builtin_azure: false,
            reasoning_effort_support: None,
            disable_reasoning_heuristics: false,
            static_reasoning_config: HashMap::new(),
            max_tokens: Self::configured_max_tokens(None),
            extra_body: Self::resolve_extra_body(None, DEFAULT_ENV_FILE),
            static_models: Vec::new(),
            static_context_limits: HashMap::new(),
            static_image_input_support: HashMap::new(),
            static_model_display_names: HashMap::new(),
            static_display_name_to_id: HashMap::new(),
            static_model_reasoning: HashMap::new(),
            static_model_reasoning_maps: HashMap::new(),
            static_model_max_output_tokens: HashMap::new(),
            display_name: None,
            send_openrouter_headers: true,
            conversation_id: new_conversation_id(),
            models_cache: Arc::new(RwLock::new(ModelsCache::default())),
            model_catalog_refresh: Arc::new(Mutex::new(ModelCatalogRefreshState::default())),
            provider_routing: Arc::new(RwLock::new(Self::parse_provider_routing())),
            provider_pin: Arc::new(Mutex::new(None)),
            endpoints_cache: Arc::new(RwLock::new(HashMap::new())),
            endpoint_refresh: Arc::new(Mutex::new(EndpointRefreshTracker::default())),
            // Global [provider] overrides only: this runtime has no named
            // profile, so there is no per-profile layer to merge.
            http_header_overrides: resolved_profile_http_header_overrides(
                &jcode_base::config::config().provider,
                None,
                "[provider]",
            )?,
            random_header_candidates: Arc::new(resolved_provider_random_header_candidates(
                &jcode_base::config::config().provider,
                None,
                "[provider]",
            )?),
            random_header_rotation: Arc::new(Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(
                    jcode_base::config::config()
                        .provider
                        .random_headers_rotation_requests,
                ),
            )),
        })
    }

    fn should_background_refresh_model_catalog(&self, cache_age_secs: u64) -> bool {
        if cache_age_secs < MODEL_CATALOG_SOFT_REFRESH_SECS {
            return false;
        }

        let Some(now) = current_unix_secs() else {
            return false;
        };

        let Ok(state) = self.model_catalog_refresh.lock() else {
            return false;
        };

        if state.in_flight {
            return false;
        }

        state
            .last_attempt_unix
            .map(|last| now.saturating_sub(last) >= MODEL_CATALOG_REFRESH_RETRY_SECS)
            .unwrap_or(true)
    }

    pub(crate) fn filter_profile_chat_supported_models(&self, models: Vec<String>) -> Vec<String> {
        let Some(profile_id) = self.profile_id.as_deref() else {
            return models;
        };

        models
            .into_iter()
            .filter(|model| {
                jcode_base::provider_catalog::openai_compatible_profile_model_supports_chat(
                    profile_id, model,
                )
            })
            .collect()
    }

    fn model_disk_cache_source_matches(
        &self,
        cache_entry: &jcode_provider_openrouter::DiskCache,
    ) -> bool {
        let Some(source_api_base) = cache_entry
            .source_api_base
            .as_deref()
            .and_then(normalize_api_base)
        else {
            // Legacy cache files did not record which endpoint produced the
            // catalog. They are acceptable for real OpenRouter catalogs, but
            // not for direct OpenAI-compatible profiles: a process-wide cache
            // namespace can leave an OpenRouter catalog under a profile such as
            // `chutes`, which then makes every picker row look like that direct
            // provider.
            return self.supports_provider_features;
        };

        source_api_base == self.api_base
    }

    fn begin_background_model_catalog_refresh(&self) -> bool {
        let Some(now) = current_unix_secs() else {
            return false;
        };

        let Ok(mut state) = self.model_catalog_refresh.lock() else {
            return false;
        };

        if state.in_flight {
            return false;
        }

        if let Some(last) = state.last_attempt_unix
            && now.saturating_sub(last) < MODEL_CATALOG_REFRESH_RETRY_SECS
        {
            return false;
        }

        state.in_flight = true;
        state.last_attempt_unix = Some(now);
        true
    }

    fn finish_background_model_catalog_refresh(
        refresh_state: &Arc<Mutex<ModelCatalogRefreshState>>,
    ) {
        if let Ok(mut state) = refresh_state.lock() {
            state.in_flight = false;
        }
    }

    fn begin_background_endpoint_refresh(&self, model: &str) -> bool {
        let Some(now) = current_unix_secs() else {
            return false;
        };

        let Ok(mut state) = self.endpoint_refresh.lock() else {
            return false;
        };
        let Ok(mut global_state) = global_endpoint_refresh().lock() else {
            return false;
        };

        if state.in_flight.contains(model) {
            return false;
        }
        if global_state.in_flight.len() >= MAX_BACKGROUND_ENDPOINT_REFRESHES {
            return false;
        }
        if global_state.in_flight.contains(model) {
            return false;
        }

        if let Some(last) = state.last_attempt_unix.get(model)
            && now.saturating_sub(*last) < MODEL_CATALOG_REFRESH_RETRY_SECS
        {
            return false;
        }
        if let Some(last) = global_state.last_attempt_unix.get(model)
            && now.saturating_sub(*last) < MODEL_CATALOG_REFRESH_RETRY_SECS
        {
            return false;
        }

        state.in_flight.insert(model.to_string());
        state.last_attempt_unix.insert(model.to_string(), now);
        global_state.in_flight.insert(model.to_string());
        global_state
            .last_attempt_unix
            .insert(model.to_string(), now);
        true
    }

    fn finish_background_endpoint_refresh(
        refresh_state: &Arc<Mutex<EndpointRefreshTracker>>,
        model: &str,
    ) {
        if let Ok(mut state) = refresh_state.lock() {
            state.in_flight.remove(model);
        }
        if let Ok(mut global_state) = global_endpoint_refresh().lock() {
            global_state.in_flight.remove(model);
        }
    }

    fn maybe_schedule_endpoint_refresh(
        &self,
        model: &str,
        cache_age_secs: Option<u64>,
        context: &'static str,
        notify_models_updated: bool,
    ) -> bool {
        if !self.supports_provider_features || !self.supports_model_catalog {
            return false;
        }

        if matches!(cache_age_secs, Some(age) if age < ENDPOINTS_CACHE_TTL_SECS) {
            return false;
        }

        if !self.begin_background_endpoint_refresh(model) {
            return false;
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            Self::finish_background_endpoint_refresh(&self.endpoint_refresh, model);
            return false;
        };

        let client = self.client.clone();
        let api_base = self.api_base.clone();
        let auth = self.auth.clone();
        let model_name = model.to_string();
        let refresh_state = Arc::clone(&self.endpoint_refresh);
        let endpoints_cache = Arc::clone(&self.endpoints_cache);
        let previous_fingerprint = self.cached_endpoints_fingerprint(model);
        let http_header_overrides = self.http_header_overrides.clone();
        let random_header_candidates = Arc::clone(&self.random_header_candidates);
        let random_header_rotation = Arc::clone(&self.random_header_rotation);

        handle.spawn(async move {
            let provider = OpenRouterProvider {
                client,
                model: Arc::new(RwLock::new(model_name.clone())),
                catalog_default: CatalogDefault::default(),
                reasoning_effort: Arc::new(RwLock::new(None)),
                api_base,
                auth,
                supports_provider_features: true,
                supports_model_catalog: true,
                profile_id: None,
                builtin_azure: false,
                reasoning_effort_support: None,
                disable_reasoning_heuristics: false,
                static_reasoning_config: HashMap::new(),
                max_tokens: None,
                extra_body: None,
                static_models: Vec::new(),
                static_context_limits: HashMap::new(),
                static_image_input_support: HashMap::new(),
                static_model_display_names: HashMap::new(),
                static_display_name_to_id: HashMap::new(),
                static_model_reasoning: HashMap::new(),
                static_model_reasoning_maps: HashMap::new(),
                static_model_max_output_tokens: HashMap::new(),
                display_name: None,
                send_openrouter_headers: true,
                conversation_id: new_conversation_id(),
                models_cache: Arc::new(RwLock::new(ModelsCache::default())),
                model_catalog_refresh: Arc::new(Mutex::new(ModelCatalogRefreshState::default())),
                provider_routing: Arc::new(RwLock::new(ProviderRouting::default())),
                provider_pin: Arc::new(Mutex::new(None)),
                endpoints_cache,
                endpoint_refresh: Arc::clone(&refresh_state),
                http_header_overrides,
                random_header_candidates,
                random_header_rotation,
            };

            match provider.fetch_endpoints(&model_name).await {
                Ok(endpoints) => {
                    let updated = endpoints_fingerprint(&endpoints) != previous_fingerprint;
                    if notify_models_updated && updated {
                        jcode_base::logging::info(&format!(
                            "Refreshed OpenRouter endpoint providers in background ({}): {} via {} providers",
                            context,
                            model_name,
                            endpoints.len()
                        ));
                        jcode_base::bus::Bus::global().publish_models_updated();
                    } else if updated {
                        jcode_base::logging::info(&format!(
                            "Refreshed OpenRouter endpoint providers in background without broadcast ({}): {} via {} providers",
                            context,
                            model_name,
                            endpoints.len()
                        ));
                    } else {
                        jcode_base::logging::info(&format!(
                            "OpenRouter endpoint refresh produced no material change ({}): {}",
                            context, model_name
                        ));
                    }
                }
                Err(error) => jcode_base::logging::info(&format!(
                    "Failed to refresh OpenRouter endpoint providers in background ({}): {} ({})",
                    context, model_name, error
                )),
            }

            OpenRouterProvider::finish_background_endpoint_refresh(&refresh_state, &model_name);
        });

        true
    }

    fn maybe_schedule_model_catalog_refresh(&self, cache_age_secs: u64, context: &'static str) {
        if !self.should_background_refresh_model_catalog(cache_age_secs)
            || !self.begin_background_model_catalog_refresh()
        {
            return;
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            Self::finish_background_model_catalog_refresh(&self.model_catalog_refresh);
            return;
        };

        let client = self.client.clone();
        let api_base = self.api_base.clone();
        let Ok(auth) = (self.auth)() else {
            Self::finish_background_model_catalog_refresh(&self.model_catalog_refresh);
            return;
        };
        let models_cache = Arc::clone(&self.models_cache);
        let refresh_state = Arc::clone(&self.model_catalog_refresh);
        let previous_fingerprint = self.cached_model_catalog_fingerprint();
        let ns = self.foreground_cache_namespace();
        let http_header_overrides = self.http_header_overrides.clone();
        let random_header_candidates = Arc::clone(&self.random_header_candidates);
        let random_header_rotation = Arc::clone(&self.random_header_rotation);
        handle.spawn(async move {
            match fetch_models_from_api(
                client,
                api_base,
                auth,
                http_header_overrides,
                random_header_candidates,
                random_header_rotation,
                models_cache,
                ns,
            )
            .await
            {
                Ok(models) => {
                    let updated = models_fingerprint(&models) != previous_fingerprint;
                    if updated {
                        jcode_base::logging::info(&format!(
                            "Refreshed OpenRouter model catalog in background ({}): {} models",
                            context,
                            models.len()
                        ));
                        jcode_base::bus::Bus::global().publish_models_updated();
                    } else {
                        jcode_base::logging::info(&format!(
                            "OpenRouter model catalog refresh produced no material change ({}): {} models",
                            context,
                            models.len()
                        ));
                    }
                }
                Err(e) => jcode_base::logging::info(&format!(
                    "Failed to refresh OpenRouter model catalog in background ({}): {}",
                    context, e
                )),
            }
            OpenRouterProvider::finish_background_model_catalog_refresh(&refresh_state);
        });
    }

    /// Parse provider routing configuration from environment variables
    fn parse_provider_routing() -> ProviderRouting {
        jcode_provider_openrouter::parse_provider_routing_from_env()
    }

    fn set_explicit_pin(&self, model: &str, provider: ParsedProvider) {
        let mut pin = self
            .provider_pin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *pin = Some(ProviderPin {
            model: model.to_string(),
            provider: provider.name,
            source: PinSource::Explicit,
            allow_fallbacks: provider.allow_fallbacks,
            last_cache_read: None,
        });
    }

    fn clear_pin_if_model_changed(&self, model: &str, clear_explicit: bool) {
        let mut pin = self
            .provider_pin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = pin.as_ref() {
            let should_clear = existing.model != model
                || (clear_explicit && existing.source == PinSource::Explicit);
            if should_clear {
                *pin = None;
            }
        }
    }

    pub fn explicit_provider_pin_for_current_model(&self) -> Option<String> {
        if !self.supports_provider_features {
            return None;
        }

        let model = self.model.try_read().ok()?.clone();
        self.provider_pin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|pin| pin.model == model && pin.source == PinSource::Explicit)
            .map(|pin| pin.provider.clone())
    }

    fn rank_providers_from_endpoints(endpoints: &[EndpointInfo]) -> Vec<String> {
        jcode_provider_openrouter::rank_providers_from_endpoints(endpoints)
    }

    async fn effective_routing(&self, model: &str) -> ProviderRouting {
        if !self.supports_provider_features {
            return ProviderRouting::default();
        }

        let base = self.provider_routing.read().await.clone();
        let pin = self
            .provider_pin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();

        if let Some(pin) = pin
            && pin.model == model
        {
            // Once OpenRouter has actually served a request for this model from a
            // concrete provider, stick to that provider for the rest of the
            // session. Re-selecting a provider per request would route to a
            // backend with a cold KV cache, so we pin the observed provider and
            // disable fallbacks to keep prompt-prefix caching warm.
            let use_pin = match pin.source {
                PinSource::Explicit => true,
                // Honor an explicit user-configured order only when the user
                // actively narrowed routing themselves; otherwise the observed
                // session provider wins so the cache stays warm.
                PinSource::Observed => base.order.is_none(),
            };

            if use_pin {
                let mut routing = base.clone();
                routing.order = Some(vec![pin.provider.clone()]);
                // Pin hard: an explicit pin honors its own fallback preference,
                // an observed (session) pin always disables fallbacks so every
                // turn reuses the same upstream provider and its KV cache.
                match pin.source {
                    PinSource::Explicit if pin.allow_fallbacks => {}
                    _ => routing.allow_fallbacks = false,
                }
                return routing;
            }
        }

        if base.order.is_some() {
            return base;
        }

        let ranked = {
            let mut endpoints = load_endpoints_disk_cache(model).or_else(|| {
                let cache = self.endpoints_cache.try_read().ok()?;
                cache.get(model).map(|(_, eps)| eps.clone())
            });

            // Fetch endpoints from API if no cache available
            if endpoints.is_none()
                && let Ok(fetched) = self.fetch_endpoints(model).await
                && !fetched.is_empty()
            {
                endpoints = Some(fetched);
            }

            Self::rank_providers_from_endpoints(&endpoints.unwrap_or_default())
        };
        if !ranked.is_empty() {
            let mut routing = base.clone();
            routing.order = Some(ranked);
            return routing;
        }

        if Self::is_kimi_model(model) {
            let mut routing = base.clone();
            routing.order = Some(
                KIMI_FALLBACK_PROVIDERS
                    .iter()
                    .map(|p| (*p).to_string())
                    .collect(),
            );
            routing.allow_fallbacks = false;
            return routing;
        }

        let mut routing = base.clone();
        if routing.sort.is_none() {
            routing.sort = Some("throughput".to_string());
        }
        routing
    }

    /// Set provider routing at runtime
    pub async fn set_provider_routing(&self, routing: ProviderRouting) {
        if !self.supports_provider_features {
            return;
        }
        let mut current = self.provider_routing.write().await;
        *current = routing;
    }

    /// Get current provider routing
    pub async fn get_provider_routing(&self) -> ProviderRouting {
        self.provider_routing.read().await.clone()
    }

    /// Return the currently preferred provider for display.
    /// Returns the pinned provider if set, otherwise the top-ranked provider from endpoint data.
    pub fn preferred_provider(&self) -> Option<String> {
        if !self.supports_provider_features {
            return None;
        }

        let model = self.model.try_read().ok()?.clone();

        // Check pin first
        let pin = self
            .provider_pin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(ref pin) = *pin
            && pin.model == model
        {
            return Some(pin.provider.clone());
        }

        // Check explicit routing
        if let Ok(routing) = self.provider_routing.try_read()
            && let Some(ref order) = routing.order
            && let Some(first) = order.first()
        {
            return Some(first.clone());
        }

        // Fall back to ranked endpoint data
        let endpoints = load_endpoints_disk_cache(&model).or_else(|| {
            self.endpoints_cache
                .try_read()
                .ok()?
                .get(&model)
                .map(|(_, eps)| eps.clone())
        });

        if let Some(ref eps) = endpoints {
            let ranked = Self::rank_providers_from_endpoints(eps);
            if let Some(first) = ranked.into_iter().next() {
                return Some(first);
            }
        }

        // For Kimi models, use the hardcoded fallback order
        if Self::is_kimi_model(&model) {
            return KIMI_FALLBACK_PROVIDERS.first().map(|s| s.to_string());
        }

        None
    }

    /// Return a list of known/observed providers for a model (for autocomplete).
    pub fn available_providers_for_model(&self, model: &str) -> Vec<String> {
        if !self.supports_provider_features {
            return Vec::new();
        }

        let mut providers: Vec<String> = Vec::new();

        if let Some(endpoints) = load_endpoints_disk_cache(model) {
            providers.extend(endpoints.into_iter().map(|e| e.provider_name));
        } else if let Ok(cache) = self.endpoints_cache.try_read()
            && let Some((_, endpoints)) = cache.get(model)
        {
            providers.extend(endpoints.iter().map(|e| e.provider_name.clone()));
        }

        if providers.is_empty() {
            self.maybe_schedule_endpoint_refresh(
                model,
                None,
                "provider autocomplete cache miss",
                false,
            );
            providers = known_providers();
        } else if let Some((_, age)) = load_endpoints_disk_cache_public(model) {
            self.maybe_schedule_endpoint_refresh(
                model,
                Some(age),
                "provider autocomplete stale cache",
                false,
            );
        }

        providers.sort();
        providers.dedup();
        providers
    }

    /// Return provider details from cached endpoints data (sync, no network).
    pub fn provider_details_for_model(&self, model: &str) -> Vec<(String, String)> {
        if !self.supports_provider_features {
            return Vec::new();
        }

        // Try endpoints disk cache first (has pricing, uptime, cache info)
        if let Some(endpoints) = load_endpoints_disk_cache(model) {
            if let Some((_, age)) = load_endpoints_disk_cache_public(model) {
                self.maybe_schedule_endpoint_refresh(
                    model,
                    Some(age),
                    "provider details stale cache",
                    false,
                );
            }
            return endpoints
                .iter()
                .map(|e| (e.provider_name.clone(), e.detail_string()))
                .collect();
        }

        // Try in-memory endpoints cache
        if let Ok(cache) = self.endpoints_cache.try_read()
            && let Some((_, endpoints)) = cache.get(model)
        {
            return endpoints
                .iter()
                .map(|e| (e.provider_name.clone(), e.detail_string()))
                .collect();
        }

        self.maybe_schedule_endpoint_refresh(model, None, "provider details cache miss", false);

        Vec::new()
    }

    pub fn maybe_schedule_endpoint_refresh_for_display(
        &self,
        model: &str,
        cache_age_secs: Option<u64>,
        context: &'static str,
    ) -> bool {
        self.maybe_schedule_endpoint_refresh(model, cache_age_secs, context, false)
    }

    fn cached_model_catalog_fingerprint(&self) -> String {
        if let Ok(cache) = self.models_cache.try_read()
            && cache.fetched
        {
            return models_fingerprint(&cache.models);
        }
        if let Some(cache_entry) = self.load_usable_model_disk_cache_entry() {
            return models_fingerprint(&cache_entry.models);
        }
        String::new()
    }

    pub(crate) fn cached_live_model_ids_for_display(&self) -> Option<HashSet<String>> {
        if let Ok(cache) = self.models_cache.try_read()
            && cache.fetched
            && !cache.models.is_empty()
        {
            return Some(cache.models.iter().map(|model| model.id.clone()).collect());
        }

        self.load_usable_model_disk_cache_entry().and_then(|entry| {
            if entry.models.is_empty() {
                None
            } else {
                Some(entry.models.into_iter().map(|model| model.id).collect())
            }
        })
    }

    fn cached_endpoints_fingerprint(&self, model: &str) -> String {
        if let Some(endpoints) = load_endpoints_disk_cache(model) {
            return endpoints_fingerprint(&endpoints);
        }
        if let Ok(cache) = self.endpoints_cache.try_read()
            && let Some((_, endpoints)) = cache.get(model)
        {
            return endpoints_fingerprint(endpoints);
        }
        String::new()
    }

    /// Check if OPENROUTER_API_KEY is available (env var or config file)
    pub fn has_credentials() -> bool {
        if matches!(
            configured_dynamic_bearer_provider().as_deref(),
            Some("azure")
        ) {
            return jcode_base::auth::azure::has_configuration();
        }
        if configured_allow_no_auth() {
            return true;
        }
        Self::get_api_key().is_some()
    }

    fn resolve_auth() -> Result<ProviderAuth> {
        if let Some(provider) = configured_dynamic_bearer_provider() {
            return match provider.as_str() {
                "azure" => {
                    if jcode_base::auth::azure::has_configuration() {
                        Ok(ProviderAuth::AzureEntra {
                            label: "Azure OpenAI Entra ID".to_string(),
                        })
                    } else {
                        anyhow::bail!(
                            "Azure OpenAI is configured for Entra ID, but Azure settings are incomplete. Run `jcode login --provider azure`."
                        )
                    }
                }
                other => anyhow::bail!(
                    "Unsupported JCODE_OPENROUTER_DYNAMIC_BEARER_PROVIDER '{}'.",
                    other
                ),
            };
        }

        if configured_allow_no_auth() {
            if let Some(api_key) = Self::get_api_key() {
                let key_name = configured_api_key_name();
                return Ok(match configured_auth_header_mode() {
                    AuthHeaderMode::AuthorizationBearer => ProviderAuth::AuthorizationBearer {
                        token: api_key,
                        label: key_name,
                    },
                    AuthHeaderMode::ApiKey => ProviderAuth::HeaderValue {
                        header_name: configured_auth_header_name(),
                        value: api_key,
                        label: key_name,
                    },
                });
            }
            return Ok(ProviderAuth::None {
                label: "local endpoint (no auth)".to_string(),
            });
        }

        let key_name = configured_api_key_name();
        let api_key = Self::get_api_key().ok_or_else(|| {
            let env_file = configured_env_file_name();
            let path = jcode_base::storage::app_config_dir()
                .map(|dir| dir.join(&env_file).display().to_string())
                .unwrap_or_else(|_| env_file.clone());
            anyhow::anyhow!("{} not found in environment or {}", key_name, path)
        })?;

        Ok(match configured_auth_header_mode() {
            AuthHeaderMode::AuthorizationBearer => ProviderAuth::AuthorizationBearer {
                token: api_key,
                label: key_name,
            },
            AuthHeaderMode::ApiKey => ProviderAuth::HeaderValue {
                header_name: configured_auth_header_name(),
                value: api_key,
                label: key_name,
            },
        })
    }

    /// Get API key from environment or config file
    fn get_api_key() -> Option<String> {
        let key_name = configured_api_key_name();
        let env_file = configured_env_file_name();
        jcode_base::provider_catalog::load_runtime_api_key(&key_name, &env_file)
    }

    /// Rank automatic defaults like post-login selection. A live refresh can
    /// supersede a cached catalog, but never a pin or a conversation in use.
    pub(crate) fn promote_placeholder_default_model(&self, catalog: &[ModelInfo]) {
        if !self.catalog_default.pending() {
            return;
        }
        let previous = self.model_snapshot();
        let profile = self.profile_id.as_deref().unwrap_or("openrouter");
        let Some(best) = select_promoted_default(profile, &previous, catalog) else {
            return;
        };
        if let Ok(mut current) = self.model.try_write()
            && self.catalog_default.pending()
            && *current == previous
        {
            if !local_profile(self.profile_id.as_deref()) {
                jcode_base::logging::info(&format!(
                    "{profile} default model {previous} -> {best} (newest eligible model in catalog)"
                ));
            }
            *current = best;
        }
    }

    /// Fetch available models from OpenRouter API (with disk caching)
    pub async fn fetch_models(&self) -> Result<Vec<ModelInfo>> {
        if !self.supports_model_catalog {
            return Ok(Vec::new());
        }

        // Check in-memory cache first
        {
            let cache = self.models_cache.read().await;
            if cache.fetched {
                if let Some(cached_at) = cache
                    .cached_at
                    .and_then(|t| current_unix_secs().map(|now| now.saturating_sub(t)))
                {
                    self.maybe_schedule_model_catalog_refresh(cached_at, "memory cache");
                }
                return Ok(cache.models.clone());
            }
        }

        // Check disk cache
        if let Some(cache_entry) = self.load_usable_model_disk_cache_entry() {
            let cache_age = current_unix_secs()
                .map(|now| now.saturating_sub(cache_entry.cached_at))
                .unwrap_or(0);
            let mut cache = self.models_cache.write().await;
            cache.models = cache_entry.models.clone();
            cache.fetched = true;
            cache.cached_at = Some(cache_entry.cached_at);
            drop(cache);
            self.maybe_schedule_model_catalog_refresh(cache_age, "disk cache");
            return Ok(cache_entry.models);
        }

        fetch_models_from_api(
            self.client.clone(),
            self.api_base.clone(),
            (self.auth)()?,
            self.http_header_overrides.clone(),
            Arc::clone(&self.random_header_candidates),
            Arc::clone(&self.random_header_rotation),
            Arc::clone(&self.models_cache),
            self.foreground_cache_namespace(),
        )
        .await
    }

    /// Force refresh the models cache from API
    pub async fn refresh_models(&self) -> Result<Vec<ModelInfo>> {
        if !self.supports_model_catalog {
            return Ok(Vec::new());
        }

        fetch_models_from_api(
            self.client.clone(),
            self.api_base.clone(),
            (self.auth)()?,
            self.http_header_overrides.clone(),
            Arc::clone(&self.random_header_candidates),
            Arc::clone(&self.random_header_rotation),
            Arc::clone(&self.models_cache),
            self.foreground_cache_namespace(),
        )
        .await
    }

    /// Fetch per-provider endpoint data for a model from OpenRouter API.
    /// Returns cached data if available and fresh (1-hour TTL).
    pub async fn fetch_endpoints(&self, model: &str) -> Result<Vec<EndpointInfo>> {
        if !self.supports_provider_features || !self.supports_model_catalog {
            return Ok(Vec::new());
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Check in-memory cache
        {
            let cache = self.endpoints_cache.read().await;
            if let Some((cached_at, endpoints)) = cache.get(model)
                && now - cached_at < ENDPOINTS_CACHE_TTL_SECS
            {
                return Ok(endpoints.clone());
            }
        }

        // Check disk cache
        if let Some(endpoints) = load_endpoints_disk_cache(model) {
            let mut cache = self.endpoints_cache.write().await;
            cache.insert(model.to_string(), (now, endpoints.clone()));
            return Ok(endpoints);
        }

        // Fetch from API
        let url = endpoint_url(&self.api_base, &format!("models/{model}/endpoints"))?;
        let response = (self.auth)()?
            .apply(self.client.get(&url))
            .await?
            // Config-driven overrides apply last so they win over any
            // same-named header jcode set earlier on the request.
            .headers(self.effective_http_header_overrides())
            .send()
            .await
            .context("Failed to fetch endpoint data")?;

        if !response.status().is_success() {
            let status = response.status();
            let body = jcode_base::util::http_error_body(response, "HTTP error").await;
            anyhow::bail!("Endpoints API error ({}): {}", status, body);
        }

        #[derive(Deserialize)]
        struct EndpointsWrapper {
            endpoints: Vec<EndpointInfo>,
        }

        #[derive(Deserialize)]
        struct EndpointsResponse {
            data: EndpointsWrapper,
        }

        let resp: EndpointsResponse = response
            .json()
            .await
            .context("Failed to parse endpoints response")?;

        let endpoints = resp.data.endpoints;

        // Save to disk cache
        save_endpoints_disk_cache(model, &endpoints);

        // Update in-memory cache
        {
            let mut cache = self.endpoints_cache.write().await;
            cache.insert(model.to_string(), (now, endpoints.clone()));
        }

        Ok(endpoints)
    }

    /// Force refresh per-provider endpoint data for a model from the API.
    pub async fn refresh_endpoints(&self, model: &str) -> Result<Vec<EndpointInfo>> {
        if !self.supports_provider_features || !self.supports_model_catalog {
            return Ok(Vec::new());
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let url = endpoint_url(&self.api_base, &format!("models/{model}/endpoints"))?;
        let response = (self.auth)()?
            .apply(self.client.get(&url))
            .await?
            // Config-driven overrides apply last so they win over any
            // same-named header jcode set earlier on the request.
            .headers(self.effective_http_header_overrides())
            .send()
            .await
            .context("Failed to refresh endpoint data")?;

        if !response.status().is_success() {
            let status = response.status();
            let body = jcode_base::util::http_error_body(response, "HTTP error").await;
            anyhow::bail!("Endpoints API error ({}): {}", status, body);
        }

        #[derive(Deserialize)]
        struct EndpointsWrapper {
            endpoints: Vec<EndpointInfo>,
        }

        #[derive(Deserialize)]
        struct EndpointsResponse {
            data: EndpointsWrapper,
        }

        let resp: EndpointsResponse = response
            .json()
            .await
            .context("Failed to parse endpoints response")?;

        let endpoints = resp.data.endpoints;
        save_endpoints_disk_cache(model, &endpoints);

        let mut cache = self.endpoints_cache.write().await;
        cache.insert(model.to_string(), (now, endpoints.clone()));

        Ok(endpoints)
    }

    /// Get context length for a model
    pub async fn context_length_for_model(&self, model_id: &str) -> Option<u64> {
        if let Ok(models) = self.fetch_models().await {
            models
                .iter()
                .find(|m| m.id == model_id)
                .and_then(|m| m.context_length)
        } else {
            None
        }
    }

    async fn model_pricing(&self, model_id: &str) -> Option<ModelPricing> {
        // Scope the read guard: `fetch_models()` below takes a write guard on the
        // same `RwLock`, and tokio's writers block new/holding readers, so holding
        // this guard across the fetch deadlocks on a cold catalog (issue #649).
        {
            let cache = self.models_cache.read().await;
            if cache.fetched
                && let Some(model) = cache.models.iter().find(|m| m.id == model_id)
            {
                return Some(model.pricing.clone());
            }
        }

        if let Some(cache_entry) = self.load_usable_model_disk_cache_entry() {
            let models = cache_entry.models;
            let pricing = models
                .iter()
                .find(|m| m.id == model_id)
                .map(|m| m.pricing.clone());
            if pricing.is_some() {
                if let Ok(mut cache) = self.models_cache.try_write() {
                    cache.models = models;
                    cache.fetched = true;
                }
                return pricing;
            }
        }

        if let Ok(models) = self.fetch_models().await
            && let Some(model) = models.iter().find(|m| m.id == model_id)
        {
            return Some(model.pricing.clone());
        }

        None
    }

    async fn model_supports_cache(&self, model_id: &str) -> bool {
        // Check model-level pricing first
        if let Some(pricing) = self.model_pricing(model_id).await {
            let has_cache_read = pricing
                .input_cache_read
                .as_deref()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
                > 0.0;
            let has_cache_write = pricing
                .input_cache_write
                .as_deref()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
                > 0.0;
            if has_cache_read || has_cache_write {
                return true;
            }
        }

        // Check per-provider endpoint data (any provider supporting cache is enough)
        let endpoints = load_endpoints_disk_cache(model_id).or_else(|| {
            self.endpoints_cache
                .try_read()
                .ok()?
                .get(model_id)
                .map(|(_, eps)| eps.clone())
        });
        if let Some(endpoints) = endpoints {
            return endpoints.iter().any(|e| {
                e.supports_implicit_caching == Some(true)
                    || e.pricing
                        .input_cache_read
                        .as_deref()
                        .and_then(|v| v.parse::<f64>().ok())
                        .unwrap_or(0.0)
                        > 0.0
            });
        }

        false
    }
}

mod models_catalog_parse;
mod ollama_context;
mod opencode_go_responses;
#[path = "openrouter_provider_impl.rs"]
mod openrouter_provider_impl;
#[path = "openrouter_sse_stream.rs"]
mod openrouter_sse_stream;

#[cfg(test)]
#[allow(clippy::await_holding_lock)]
#[path = "openrouter_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(clippy::await_holding_lock)]
#[path = "openrouter_header_tests.rs"]
mod openrouter_header_tests;

#[cfg(test)]
#[path = "ollama_context_tests.rs"]
mod ollama_context_tests;

#[cfg(test)]
#[path = "openrouter_catalog_merge_tests.rs"]
mod openrouter_catalog_merge_tests;

#[cfg(test)]
#[path = "openrouter_pricing_deadlock_tests.rs"]
mod openrouter_pricing_deadlock_tests;

#[cfg(test)]
#[path = "openrouter_input_modalities_tests.rs"]
mod openrouter_input_modalities_tests;

#[cfg(test)]
#[path = "issue_1056_tests.rs"]
mod issue_1056_tests;

#[cfg(test)]
#[path = "profile_catalog_backoff_tests.rs"]
mod profile_catalog_backoff_tests;

#[cfg(test)]
mod muse_native_tests;

#[cfg(test)]
#[path = "placeholder_default_tests.rs"]
mod placeholder_default_tests;
