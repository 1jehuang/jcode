use anyhow::{Context, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::API_URL;

pub(crate) fn direct_api_url() -> String {
    let base = jcode_env::var("JCODE_ANTHROPIC_API_BASE")
        .ok()
        .or_else(|| jcode_env::var("ANTHROPIC_BASE_URL").ok())
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty());
    match base {
        Some(base) if base.ends_with("/messages") => base,
        Some(base) => format!("{base}/messages"),
        None => API_URL.to_string(),
    }
}

pub(crate) fn configured_direct_headers() -> Result<HeaderMap> {
    // Named-profile bridge wins (the profile launcher serializes its merged
    // headers into JCODE_ANTHROPIC_HEADERS). Otherwise fall back to the global
    // `[provider].user_agent` and `[provider.headers]` config.
    let config_fallback = || -> HeaderMap {
        let config = jcode_base::config::config();
        // Reuse the shared resolver so `provider.user_agent` keeps priority
        // over `provider.headers["User-Agent"]`, matching named profiles and
        // the other compatible runtimes (greptile F15).
        jcode_base::provider_catalog::merged_provider_header_overrides(&config.provider, None)
            .iter()
            .filter_map(|(name, value)| {
                Some((
                    HeaderName::from_bytes(name.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                ))
            })
            .collect()
    };
    let Some(raw) = jcode_env::var("JCODE_ANTHROPIC_HEADERS")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return Ok(config_fallback());
    };
    let headers: BTreeMap<String, String> = serde_json::from_str(&raw)
        .context("JCODE_ANTHROPIC_HEADERS must be a JSON object of string values")?;
    let mut result = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .with_context(|| format!("invalid Anthropic-compatible header name '{name}'"))?;
        let value = HeaderValue::from_str(&value)
            .with_context(|| format!("invalid value for Anthropic-compatible header '{name}'"))?;
        result.insert(name, value);
    }
    Ok(result)
}

pub(crate) fn configured_direct_random_headers() -> (Arc<BTreeMap<String, Vec<String>>>, String) {
    // Named-profile bridge wins; otherwise fall back to global config. Use
    // the file-aware resolver so `random_header_files` entries are loaded
    // and validated like every other runtime, with invalid files surfaced
    // instead of silently dropping the headers.
    let config_fallback = || {
        let config = jcode_base::config::config();
        match jcode_base::provider_catalog::resolved_provider_random_header_candidates(
            &config.provider,
            None,
            "[provider]",
        ) {
            Ok(candidates) => (Arc::new(candidates), String::new()),
            Err(err) => {
                jcode_base::logging::warn(&format!(
                    "Ignoring invalid provider random header overrides from [provider]: {err}"
                ));
                (Arc::new(BTreeMap::new()), String::new())
            }
        }
    };
    let Some(raw) = jcode_env::var("JCODE_ANTHROPIC_RANDOM_HEADERS")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return config_fallback();
    };
    let parsed: BTreeMap<String, Vec<String>> = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(_) => return config_fallback(),
    };
    (Arc::new(parsed), raw)
}

pub(crate) fn configured_direct_rotation_requests() -> u64 {
    let config_fallback = {
        let config = jcode_base::config::config();
        config.provider.random_headers_rotation_requests
    };
    jcode_env::var("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(config_fallback)
}

pub(crate) fn effective_direct_headers(
    static_headers: &HeaderMap,
    candidates: &Arc<BTreeMap<String, Vec<String>>>,
    _identity: &str,
    _window: u64,
    rotation_state: &Arc<Mutex<jcode_base::provider_catalog::RandomHeaderRotation>>,
) -> HeaderMap {
    let mut rotation = rotation_state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    jcode_base::provider_catalog::effective_provider_http_header_overrides(
        static_headers,
        candidates,
        &mut rotation,
    )
}

pub(crate) fn direct_auth_mode() -> String {
    jcode_env::var("JCODE_ANTHROPIC_AUTH")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            if jcode_env::var("ANTHROPIC_AUTH_TOKEN")
                .ok()
                .is_some_and(|value| !value.trim().is_empty())
            {
                "bearer".to_string()
            } else {
                "header".to_string()
            }
        })
        .trim()
        .to_ascii_lowercase()
}

pub(crate) fn active_anthropic_profile_name() -> Option<String> {
    let profile_name = jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE").ok()?;
    let profile = jcode_base::config::config().providers.get(&profile_name)?;
    matches!(
        profile.provider_type,
        jcode_base::config::NamedProviderType::AnthropicCompatible
    )
    .then_some(profile_name)
}

pub(crate) fn active_anthropic_profile_models() -> Option<Vec<String>> {
    let profile_name = active_anthropic_profile_name()?;
    let profile = jcode_base::config::config().providers.get(&profile_name)?;
    let mut models = profile
        .models
        .iter()
        .map(|configured| configured.id.clone())
        .collect::<Vec<_>>();
    if let Some(default) = &profile.default_model
        && !models.contains(default)
    {
        models.push(default.clone());
    }
    Some(models)
}

#[derive(Clone)]
pub(crate) struct DirectTransportConfig {
    pub(crate) profile_name: Option<String>,
    pub(crate) api_url: String,
    pub(crate) oauth_api_url: Option<String>,
    pub(crate) tenant: bool,
    /// An explicit set_model pins even a previously automatic tenant route.
    pub(crate) tenant_model_fallback: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) headers: std::result::Result<HeaderMap, String>,
    pub(crate) random_headers: Arc<BTreeMap<String, Vec<String>>>,
    pub(crate) random_headers_identity: String,
    pub(crate) random_headers_rotation_requests: u64,
    /// Shared per-profile rotation state so main, subagents, and swarm workers
    /// targeting the same profile count against one request window.
    pub(crate) random_headers_rotation_state:
        Arc<Mutex<jcode_base::provider_catalog::RandomHeaderRotation>>,
    pub(crate) auth_mode: String,
    pub(crate) auth_header: String,
}

impl DirectTransportConfig {
    pub(crate) fn from_env() -> Self {
        let profile_name = active_anthropic_profile_name();
        let api_url = direct_api_url();
        let (random_headers, random_headers_identity) = configured_direct_random_headers();
        let random_headers_rotation_requests = configured_direct_rotation_requests();
        let scope = match profile_name.as_deref() {
            Some(name) => format!("anthropic:{name}"),
            None => "anthropic:direct".to_string(),
        };
        let random_headers_rotation_state =
            jcode_base::provider_catalog::shared_random_header_rotation(
                &scope,
                &api_url,
                &random_headers,
                random_headers_rotation_requests,
            );
        Self {
            profile_name,
            api_url,
            oauth_api_url: None,
            tenant: false,
            tenant_model_fallback: Arc::default(),
            headers: configured_direct_headers().map_err(|err| format!("{err:#}")),
            random_headers,
            random_headers_identity,
            random_headers_rotation_requests,
            random_headers_rotation_state,
            auth_mode: direct_auth_mode(),
            auth_header: jcode_env::var("JCODE_ANTHROPIC_AUTH_HEADER")
                .unwrap_or_else(|_| "x-api-key".to_string()),
        }
    }

    pub(crate) fn effective_headers(&self) -> Result<HeaderMap> {
        let static_headers = self.headers.clone().map_err(anyhow::Error::msg)?;
        Ok(effective_direct_headers(
            &static_headers,
            &self.random_headers,
            &self.random_headers_identity,
            self.random_headers_rotation_requests,
            &self.random_headers_rotation_state,
        ))
    }

    /// Cache identity for the direct (API-key) catalog route: the effective
    /// credential plus the configured random-header candidates and rotation
    /// window. The stable configuration is hashed directly; no candidate is
    /// drawn (drawing here would consume a rotation slot and could pick a
    /// different value than the actual request). The digest is a hash, never
    /// the key itself. Must stay in lockstep (same fields, same order, same
    /// bytes) with `anthropic_catalog_scope_for_route` in jcode-base, which
    /// hashes the same inputs straight from env/config.
    pub(crate) fn catalog_scope_digest(&self, effective_key: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(effective_key);
        hasher.update([0]);
        hasher.update(self.random_headers_rotation_requests.to_le_bytes());
        hasher.update([0]);
        for (name, values) in self.random_headers.iter() {
            hasher.update(name.trim().to_ascii_lowercase().as_bytes());
            hasher.update([0]);
            for value in values {
                hasher.update(value.trim().as_bytes());
                hasher.update([0]);
            }
        }
        format!("api-key::{:x}", hasher.finalize())
    }
}

/// Base re-resolves the API-key catalog scope from config on every lookup, so
/// an edited random-header file mid-session could split readers from the
/// transport's captured identity (greptile k5O). Each constructed runtime
/// registers its own captured scope: base-side readers union across the
/// registrations, so one provider's construction cannot redirect another
/// session's catalog lookups (greptile KJSVQ). Tenants never call this.
pub(crate) fn publish_active_anthropic_transport_catalog_scope(scope: Option<String>) {
    match scope {
        Some(scope) => {
            jcode_base::provider::models::register_anthropic_transport_catalog_scope(scope)
        }
        // The transient clear before re-capture keeps the old identity from
        // answering lookups while the new one is being computed.
        None => jcode_base::provider::models::set_active_anthropic_transport_catalog_scope(None),
    }
}
