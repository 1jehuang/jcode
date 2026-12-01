//! Purpose: Resolve native context metadata only within its catalog credential and endpoint.
//! Invariants: Live native metadata never enters the unscoped configuration cache.
//! Outbound module/file tree:
//! crates/jcode-base/src/provider/models/catalog_metadata.rs
//! ├── crates/jcode-base/src/provider/models/catalog_metadata_tests.rs
//! ├── crates/jcode-base/src/provider/models/catalog_scope.rs
//! ├── crates/jcode-base/src/provider/models/model_catalog_state.rs
//! ├── crates/jcode-provider-core/src/models.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/provider/models/catalog_metadata.rs
//! ├── crates/jcode-base/src/provider/models/catalog_metadata_tests.rs
//! └── crates/jcode-provider-openai-runtime/src/transport_scope_tests.rs

use super::*;

type ScopedLimits = HashMap<(String, String), HashMap<String, usize>>;
static SCOPED_CONTEXT_LIMITS: std::sync::LazyLock<RwLock<ScopedLimits>> =
    std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

/// Publish context metadata for the exact catalog that supplied it. Empty
/// results leave the last useful observation intact, like model availability.
pub fn populate_context_limits_for_scope(
    provider: &str,
    scope: &str,
    limits: HashMap<String, usize>,
) {
    let limits: HashMap<_, _> = limits
        .into_iter()
        .filter(|(_, limit)| *limit > 0)
        .map(|(model, limit)| (jcode_provider_core::model_id::canonical(&model), limit))
        .filter(|(model, _)| !model.is_empty())
        .collect();
    if limits.is_empty() {
        return;
    }
    let provider = native_provider(provider);
    if let Ok(mut cache) = SCOPED_CONTEXT_LIMITS.write() {
        cache.insert((provider.to_string(), scope.to_string()), limits);
    }
}

fn native_provider(provider: &str) -> &str {
    if matches!(provider, "anthropic" | "claude") {
        "claude"
    } else {
        provider
    }
}

pub fn cached_context_limit_for_scope(provider: &str, scope: &str, model: &str) -> Option<usize> {
    let provider = native_provider(provider);
    if !matches!(provider, "openai" | "claude") {
        return None;
    }
    let model = jcode_provider_core::model_id::canonical(model);
    if let Some(limit) = SCOPED_CONTEXT_LIMITS
        .read()
        .ok()?
        .get(&(provider.to_string(), scope.to_string()))
        .and_then(|limits| limits.get(&model))
        .copied()
    {
        return Some(limit);
    }
    let file = if provider == "claude" {
        ANTHROPIC_MODEL_CATALOG_CACHE_FILE
    } else {
        OPENAI_MODEL_CATALOG_CACHE_FILE
    };
    let store = catalog_store::load_persisted_model_catalog_store(file)?;
    store
        .scopes
        .get(scope)?
        .context_limits
        .get(&model)
        .copied()
        .filter(|limit| *limit > 0)
}

/// Resolve actual runtime capacity without consulting other endpoint catalogs.
pub fn context_limit_for_model_in_scope(model: &str, provider: &str, scope: &str) -> Option<usize> {
    context_limit_for_model_with_provider_and_cache(model, Some(provider), |id| {
        cached_context_limit_for_scope(provider, scope, id)
    })
}

pub(super) fn current_native_context_limit(
    model: &str,
    provider_hint: Option<&str>,
) -> Option<usize> {
    let explicit_route = provider_hint.map(|hint| hint.trim().to_ascii_lowercase());
    let route_provider = match explicit_route.as_deref() {
        Some(
            "openai-api" | "openai-api-key" | "openai-key" | "openai-platform" | "openai-oauth",
        ) => Some("openai"),
        Some("claude-api" | "anthropic-api" | "claude-oauth" | "anthropic-oauth") => Some("claude"),
        _ => None,
    };
    let provider = route_provider
        .or_else(|| provider_key_from_hint(provider_hint))
        .or_else(|| core_provider_for_model_with_hint(model, None))?;
    match provider {
        "openai" => {
            let api = matches!(
                provider_hint.map(str::trim),
                Some("openai-api" | "openai-api-key" | "openai-key" | "openai-platform")
            );
            let scope = if api {
                catalog_scope::configured_openai_api_key_catalog_scope()?
            } else {
                catalog_scope::current_openai_account_scope()
            };
            cached_context_limit_for_scope("openai", &scope, model)
        }
        "claude" | "anthropic" => {
            let scope = match provider_hint.map(str::trim) {
                Some("claude-api" | "anthropic-api") => anthropic_catalog_scope_for_route(false),
                Some("claude-oauth" | "anthropic-oauth") => anthropic_catalog_scope_for_route(true),
                _ => catalog_scope::current_anthropic_catalog_scope(),
            };
            cached_context_limit_for_scope("claude", &scope, model)
        }
        _ => None,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn reset_scoped_metadata_for_tests() {
    SCOPED_CONTEXT_LIMITS
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

#[cfg(test)]
#[path = "catalog_metadata_tests.rs"]
mod tests;
