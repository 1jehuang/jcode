use super::*;

// Keep inactive direct profiles on the same 15-minute soft-refresh cadence as
// the active OpenRouter/OpenAI-compatible runtime. We continue serving the
// cached routes immediately while a background refresh updates the catalog.
pub(crate) const OPENAI_COMPATIBLE_PROFILE_CATALOG_SOFT_REFRESH_SECS: u64 = 15 * 60;

pub(super) fn openai_compatible_profile_catalog_cache_is_stale(cached_at: u64, now: u64) -> bool {
    now.saturating_sub(cached_at) >= OPENAI_COMPATIBLE_PROFILE_CATALOG_SOFT_REFRESH_SECS
}

pub(crate) fn cached_live_models_for_openai_compatible_profile(
    resolved: &crate::provider_catalog::ResolvedOpenAiCompatibleProfile,
) -> Option<(Vec<String>, bool)> {
    let cache = jcode_provider_openrouter::load_disk_cache_entry_for_namespace(&resolved.id)?;
    let cache_is_stale = jcode_provider_openrouter::current_unix_secs()
        .map(|now| openai_compatible_profile_catalog_cache_is_stale(cache.cached_at, now))
        .unwrap_or(false);
    let source_api_base = cache
        .source_api_base
        .as_deref()
        .and_then(crate::provider_catalog::normalize_api_base)?;
    let expected_api_base = crate::provider_catalog::normalize_api_base(&resolved.api_base)?;
    if source_api_base != expected_api_base {
        return None;
    }
    // The same endpoint serves different models per Authorization or routing
    // header, so a catalog saved under another header set is not ours either.
    // Headers come from the same source the refresh uses: a same-named
    // `[providers.<id>]` block that redirected the endpoint supplies them,
    // otherwise only the global `[provider]` overrides apply.
    if !saved_catalog_headers_match_profile(&resolved, cache.source_headers_fingerprint.as_deref())
    {
        return None;
    }

    let models = cache
        .models
        .into_iter()
        .map(|model| model.id.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect::<Vec<_>>();
    if models.is_empty() {
        None
    } else {
        Some((models, cache_is_stale))
    }
}

pub(super) fn direct_openai_compatible_profile_routes(
    profile: crate::provider_catalog::OpenAiCompatibleProfile,
) -> Vec<ModelRoute> {
    let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
    let static_models = crate::provider_catalog::openai_compatible_profile_static_models(profile);
    // Pure read: the catalog scheduler owns refresh cadence, so rendering
    // routes cannot fan out HTTP requests.
    let (mut models, from_live_catalog) = if let Some((models, _cache_is_stale)) =
        cached_live_models_for_openai_compatible_profile(&resolved)
    {
        (models, true)
    } else {
        let mut models = static_models;
        if models.is_empty()
            && let Some(default_model) = resolved.default_model.as_ref()
            && !default_model.trim().is_empty()
        {
            models.push(default_model.trim().to_string());
        }
        (models, false)
    };

    let provider = resolved.display_name.clone();
    let api_method = format!("openai-compatible:{}", resolved.id);
    let detail = if from_live_catalog {
        resolved.api_base.clone()
    } else if resolved.api_base.trim().is_empty() {
        "fallback: static provider model list".to_string()
    } else {
        format!(
            "{}; fallback: static provider model list",
            resolved.api_base
        )
    };

    let mut routes = Vec::new();
    for model in models.drain(..) {
        if !is_listable_model_name(&model)
            || !crate::provider_catalog::openai_compatible_profile_model_supports_chat(
                &resolved.id,
                &model,
            )
            || routes.iter().any(|route: &ModelRoute| route.model == model)
        {
            continue;
        }

        routes.push(ModelRoute {
            model,
            provider: provider.clone(),
            api_method: api_method.clone(),
            available: true,
            detail: detail.clone(),
            usage: None,
            cheapness: None,
        });
    }

    routes
}

pub(super) fn standard_openrouter_profile_configured() -> bool {
    crate::provider_catalog::load_env_value_from_env_or_config(
        "OPENROUTER_API_KEY",
        "openrouter.env",
    )
    .is_some()
}

pub(super) fn configured_standard_openrouter_profile_routes() -> Vec<ModelRoute> {
    let Some(cache) = jcode_provider_openrouter::load_disk_cache_entry_for_namespace("openrouter")
    else {
        return Vec::new();
    };

    let source_matches_openrouter = cache
        .source_api_base
        .as_deref()
        .and_then(crate::provider_catalog::normalize_api_base)
        .map(|base| base.contains("openrouter.ai"))
        .unwrap_or(false);
    if !source_matches_openrouter {
        return Vec::new();
    }
    // The standard catalog is fetched with the global `[provider]` header set,
    // so a cache saved under different headers is another route's catalog.
    let cfg = crate::config::config();
    let expected =
        crate::provider_catalog::catalog_headers_fingerprint(&cfg.provider, None, "[provider]");
    if !crate::provider_catalog::saved_catalog_headers_match(
        cache.source_headers_fingerprint.as_deref(),
        &expected,
    ) {
        return Vec::new();
    }

    let available = standard_openrouter_profile_configured();
    cache
        .models
        .into_iter()
        .map(|model| model.id.trim().to_string())
        .filter(|model| is_listable_model_name(model))
        .map(|model| build_openrouter_auto_route(&model, available, String::new()))
        .collect()
}

/// True when a profile's saved catalog was fetched under the header set this
/// profile configures today. A saved catalog without a fingerprint predates
/// the field and stays usable, and an unparseable header config keeps the
/// saved catalog instead of dropping it on a config error.
pub(super) fn saved_catalog_headers_match_profile(
    resolved: &crate::provider_catalog::ResolvedOpenAiCompatibleProfile,
    stored_fingerprint: Option<&str>,
) -> bool {
    let cfg = crate::config::config();
    let builtin_endpoint =
        crate::provider_catalog::openai_compatible_profile_by_id(&resolved.id)
            .and_then(|builtin| crate::provider_catalog::normalize_api_base(builtin.api_base))
            .is_some_and(|builtin| builtin == resolved.api_base);
    let (profile, source_label) = if builtin_endpoint {
        (None, "[provider]")
    } else {
        (cfg.providers.get(&resolved.id), resolved.id.as_str())
    };
    let expected =
        crate::provider_catalog::catalog_headers_fingerprint(&cfg.provider, profile, source_label);
    crate::provider_catalog::saved_catalog_headers_match(stored_fingerprint, &expected)
}
