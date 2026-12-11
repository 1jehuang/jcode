pub use jcode_provider_env::{
    load_api_key_from_env_or_config, load_env_value_from_config_file,
    load_env_value_from_env_or_config, register_api_key_fallback_resolver,
    save_env_value_to_env_file, save_named_api_key,
};
pub use jcode_provider_metadata::*;
use std::collections::{HashMap, HashSet};

pub const OPENAI_COMPAT_LOCAL_ENABLED_ENV: &str = "JCODE_OPENAI_COMPAT_LOCAL_ENABLED";
pub const MINIMAX_CHINA_API_BASE: &str = "https://api.minimaxi.com/v1";
pub const MINIMAX_CHINA_SETUP_URL: &str = "https://platform.minimaxi.com/docs/llms.txt";

mod profile_credentials;
pub use profile_credentials::{
    load_openai_compatible_profile_api_key, load_runtime_api_key,
    openai_compatible_profile_is_configured,
};

pub fn api_base_uses_localhost(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };

    let Some(host) = parsed.host_str().map(|host| host.to_ascii_lowercase()) else {
        return false;
    };

    if host == "localhost" || host.ends_with(".local") {
        return true;
    }

    // A bare IP names one machine, like loopback: a self-hosted inference
    // server reached by address needs no key by default, whether that address
    // is private or public.
    ip_addr_from_host(&host).is_some()
}

pub fn resolve_openai_compatible_profile(
    profile: OpenAiCompatibleProfile,
) -> ResolvedOpenAiCompatibleProfile {
    resolve_openai_compatible_profile_with_api_key_hint(profile, None)
}

pub fn resolve_openai_compatible_profile_with_api_key_hint(
    profile: OpenAiCompatibleProfile,
    api_key_hint: Option<&str>,
) -> ResolvedOpenAiCompatibleProfile {
    let mut resolved = resolve_openai_compatible_profile_endpoint(profile, api_key_hint);
    // Never silently promote a native subscription login into a Contributor
    // model, which has different content-use implications.
    if profile.id != OPENAI_COMPAT_PROFILE.id
        && profile.id != "muse-subscription"
        && let Some(newest_model) =
            newest_released_model_for_resolved_openai_compatible_profile(profile.id, &resolved)
    {
        resolved.default_model = Some(newest_model);
    }
    resolved
}

/// Resolve a profile's endpoint and credential bindings (api base, key env,
/// env file, `requires_api_key`) without picking a default model.
///
/// Choosing the default model reads the profile's cached model catalog from
/// disk and ranks it, which costs milliseconds per profile. Credential checks
/// (auth status, which runs on the TUI's first frame across every profile)
/// never look at the model, so they use this cheaper path.
fn resolve_openai_compatible_profile_endpoint(
    profile: OpenAiCompatibleProfile,
    api_key_hint: Option<&str>,
) -> ResolvedOpenAiCompatibleProfile {
    let mut resolved = ResolvedOpenAiCompatibleProfile {
        id: profile.id.to_string(),
        display_name: profile.display_name.to_string(),
        api_base: profile.api_base.to_string(),
        api_key_env: profile.api_key_env.to_string(),
        env_file: profile.env_file.to_string(),
        setup_url: profile.setup_url.to_string(),
        default_model: profile.default_model.map(ToString::to_string),
        requires_api_key: profile.requires_api_key,
    };

    // MiniMax historically used OPENAI_API_KEY because it exposes an
    // OpenAI-compatible API. Prefer the dedicated key, but keep existing
    // installations working when only the legacy binding is configured.
    if profile.id == MINIMAX_PROFILE.id
        && load_env_value_from_env_or_config(profile.api_key_env, profile.env_file).is_none()
        && load_env_value_from_env_or_config("OPENAI_API_KEY", profile.env_file).is_some()
    {
        resolved.api_key_env = "OPENAI_API_KEY".to_string();
    }

    apply_profile_key_based_endpoint_overrides(profile, &mut resolved, api_key_hint);

    if profile.id != OPENAI_COMPAT_PROFILE.id {
        return resolved;
    }

    if let Some(base) = env_override("JCODE_OPENAI_COMPAT_API_BASE") {
        if let Some(normalized) = normalize_api_base(&base) {
            resolved.api_base = normalized;
        } else {
            eprintln!(
                "Warning: ignoring invalid JCODE_OPENAI_COMPAT_API_BASE '{}'. Use https://..., or http:// with a localhost/.local name or a bare IP address.",
                base
            );
        }
    }

    if let Some(key_name) = env_override("JCODE_OPENAI_COMPAT_API_KEY_NAME") {
        if is_safe_env_key_name(&key_name) {
            resolved.api_key_env = key_name;
        } else {
            eprintln!(
                "Warning: ignoring invalid JCODE_OPENAI_COMPAT_API_KEY_NAME '{}'.",
                key_name
            );
        }
    }

    if let Some(env_file) = env_override("JCODE_OPENAI_COMPAT_ENV_FILE") {
        if is_safe_env_file_name(&env_file) {
            resolved.env_file = env_file;
        } else {
            eprintln!(
                "Warning: ignoring invalid JCODE_OPENAI_COMPAT_ENV_FILE '{}'.",
                env_file
            );
        }
    }

    if let Some(setup_url) = env_override("JCODE_OPENAI_COMPAT_SETUP_URL") {
        resolved.setup_url = setup_url;
    }

    if let Some(model) = env_override("JCODE_OPENAI_COMPAT_DEFAULT_MODEL") {
        resolved.default_model = Some(model);
    }

    if api_base_uses_localhost(&resolved.api_base) {
        resolved.requires_api_key = false;
    }

    resolved
}

pub fn newest_released_model_for_openai_compatible_profile(profile_id: &str) -> Option<String> {
    let profile = openai_compatible_profile_by_id(profile_id)?;
    let resolved = resolve_openai_compatible_profile(profile);
    newest_released_model_for_resolved_openai_compatible_profile(profile_id, &resolved)
}

fn newest_released_model_for_resolved_openai_compatible_profile(
    profile_id: &str,
    resolved: &ResolvedOpenAiCompatibleProfile,
) -> Option<String> {
    openai_compatible_profile_by_id(profile_id)?;
    let cache = jcode_provider_openrouter::load_disk_cache_entry_for_namespace(&resolved.id)?;
    // Ranking is a pure function of the profile, its API base, and the cached
    // catalog, but costs ~8ms for OpenRouter's catalog. Every provider fork
    // (each client reconnect) resolves it, so remember the answer for this
    // exact catalog content. The key hashes the ranked inputs (ids and release
    // times), so two different catalogs never share an entry even if written
    // within the same second; the hash is ~100x cheaper than the ranking.
    type Key = (String, String, Option<String>, u64);
    static MEMO: std::sync::LazyLock<std::sync::Mutex<HashMap<Key, Option<String>>>> =
        std::sync::LazyLock::new(Default::default);
    let content_hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for model in &cache.models {
            model.id.hash(&mut hasher);
            model.created.hash(&mut hasher);
        }
        hasher.finish()
    };
    let key: Key = (
        profile_id.to_string(),
        resolved.api_base.clone(),
        cache.source_api_base.clone(),
        content_hash,
    );
    if let Some(hit) = MEMO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return hit.clone();
    }
    let ranked = rank_newest_released_model(profile_id, resolved, cache);
    let mut memo = MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if memo.len() > 64 {
        memo.clear();
    }
    memo.insert(key, ranked.clone());
    ranked
}

#[path = "provider_catalog/model_ranking.rs"]
mod model_ranking;
#[cfg(test)]
use model_ranking::openai_compatible_model_quality_tier;
use model_ranking::rank_newest_released_model;
fn apply_profile_key_based_endpoint_overrides(
    profile: OpenAiCompatibleProfile,
    resolved: &mut ResolvedOpenAiCompatibleProfile,
    api_key_hint: Option<&str>,
) {
    if profile.id != MINIMAX_PROFILE.id {
        return;
    }

    let key = api_key_hint
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(ToString::to_string)
        .or_else(|| load_env_value_from_env_or_config(&resolved.api_key_env, &resolved.env_file));

    if key
        .as_deref()
        .map(|key| key.trim_start().starts_with("sk-cp-"))
        .unwrap_or(false)
    {
        resolved.api_base = MINIMAX_CHINA_API_BASE.to_string();
        resolved.setup_url = MINIMAX_CHINA_SETUP_URL.to_string();
    }
}

pub fn resolve_openai_compatible_profile_selection(input: &str) -> Option<OpenAiCompatibleProfile> {
    let provider = resolve_login_provider(input)?;
    match provider.target {
        LoginProviderTarget::OpenAiCompatible(profile) => Some(profile),
        _ => None,
    }
}

pub fn active_openai_compatible_display_name() -> Option<String> {
    if let Ok(profile_name) = jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE") {
        let trimmed = profile_name.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    if let Ok(namespace) = jcode_env::var("JCODE_OPENROUTER_CACHE_NAMESPACE") {
        let trimmed = namespace.trim();
        if let Some(profile) = openai_compatible_profiles()
            .iter()
            .copied()
            .find(|profile| profile.id == trimmed)
        {
            return Some(profile.display_name.to_string());
        }
    }

    let api_base = jcode_env::var("JCODE_OPENROUTER_API_BASE")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| env_override("JCODE_OPENAI_COMPAT_API_BASE"));

    let api_base = api_base.and_then(|value| normalize_api_base(&value))?;

    for profile in openai_compatible_profiles().iter().copied() {
        if normalize_api_base(profile.api_base).as_deref() == Some(api_base.as_str()) {
            return Some(profile.display_name.to_string());
        }
    }

    if !api_base.contains("openrouter.ai") {
        return Some("OpenAI-compatible".to_string());
    }

    None
}

pub fn runtime_provider_display_name(provider_name: &str) -> String {
    if provider_name.eq_ignore_ascii_case("openrouter") {
        if let Ok(runtime_provider) = jcode_env::var("JCODE_RUNTIME_PROVIDER")
            && runtime_provider.trim().eq_ignore_ascii_case("azure-openai")
        {
            return "Azure OpenAI".to_string();
        }

        active_openai_compatible_display_name().unwrap_or_else(|| "OpenRouter".to_string())
    } else {
        provider_name.to_string()
    }
}

pub fn openai_compatible_profile_by_id(id: &str) -> Option<OpenAiCompatibleProfile> {
    let normalized = id.trim().to_ascii_lowercase();
    openai_compatible_profiles()
        .iter()
        .copied()
        .find(|profile| profile.id == normalized)
}

pub fn openai_compatible_profile_id_for_api_base(api_base: &str) -> Option<&'static str> {
    let normalized = normalize_api_base(api_base)?;
    openai_compatible_profiles()
        .iter()
        .copied()
        .find(|profile| {
            normalize_api_base(profile.api_base).as_deref() == Some(normalized.as_str())
        })
        .map(|profile| profile.id)
}

pub fn openai_compatible_profile_id_for_display_name(display_name: &str) -> Option<&'static str> {
    let normalized = display_name.trim().to_ascii_lowercase();
    openai_compatible_profiles()
        .iter()
        .copied()
        .find(|profile| {
            profile.id == normalized
                || profile
                    .display_name
                    .eq_ignore_ascii_case(display_name.trim())
        })
        .map(|profile| profile.id)
}

pub fn openai_compatible_profile_static_models(profile: OpenAiCompatibleProfile) -> Vec<String> {
    let mut models = Vec::new();
    let mut push = |model: &str| {
        let model = model.trim();
        if !model.is_empty() && !models.iter().any(|existing| existing == model) {
            models.push(model.to_string());
        }
    };

    match profile.id {
        "opencode" => {
            push("minimax-m2.7");
            push("kimi-k2.5");
            push("glm-4.7");
            push("glm-5");
            push("claude-haiku-4-5");
            push("gpt-5.1-codex-max");
        }
        "opencode-go" => {
            push("minimax-m2.7");
            push("kimi-k2.5");
            push("glm-5");
            push("glm-5.1");
            push("deepseek-v4-flash");
            push("qwen3.5-plus");
        }
        "zai" => {
            push("glm-4.5");
            push("glm-4.7");
            push("glm-5");
            push("glm-5.1");
            push("glm-4.7-flash");
            push("glm-4.7-flashx");
        }
        "302ai" => {
            push("qwen3-235b-a22b-instruct-2507");
            push("glm-4.7");
            push("glm-5.1");
            push("MiniMax-M2");
            push("kimi-k2-0905-preview");
            push("claude-haiku-4-5");
        }
        "baseten" => {
            push("zai-org/GLM-4.7");
            push("zai-org/GLM-5");
            push("openai/gpt-oss-120b");
            push("moonshotai/Kimi-K2.6");
            push("moonshotai/Kimi-K2.5");
            push("deepseek-ai/DeepSeek-V4-Pro");
        }
        "conifer" => {
            push("claude-fable-5");
            push("claude-opus-5");
            push("claude-opus-4-8");
            push("claude-sonnet-5");
            push("claude-sonnet-4-6");
            push("claude-haiku-4-5");
            push("gpt-5.6-sol");
            push("gpt-5.6-terra");
            push("gpt-5.6-luna");
            push("gpt-5.5");
            push("gpt-5.4");
            push("gpt-5.4-mini");
            push("gpt-5.4-nano");
            push("gemini-3.1-pro");
            push("gemini-3.1-pro-preview");
            push("gemini-3.7-flash");
            push("gemini-3.6-flash");
            push("gemini-3.5-flash");
            push("gemini-3.5-flash-lite");
            push("gemini-3.1-flash-lite");
            push("gemini-3-flash-preview");
            push("grok-4.6");
            push("grok-4.5");
            push("grok-4.3");
            push("kimi-k3");
            push("kimi-k3-together");
            push("kimi-k2.7-code");
            push("kimi-k2.7-code-highspeed");
            push("kimi-k2.7-code-nebius");
            push("kimi-k2.6");
            push("kimi-k2.6-fireworks");
            push("deepseek-v4-pro");
            push("deepseek-v4-pro-together");
            push("deepseek-v4-flash");
            push("deepseek-v4-flash-0731");
            push("deepseek-v4-flash-vision");
            push("deepseek-v4-flash-deepinfra");
            push("deepseek-v4-flash-0731-deepinfra");
            push("deepseek-v3.2");
            push("deepseek-v3.1-sambanova");
            push("glm-5.3");
            push("glm-5.3-flash");
            push("glm-5.2");
            push("glm-5.2-deepinfra");
            push("glm-5.2-sail");
            push("glm-4.7");
            push("glm-4.7-flash");
            push("glm-4.7-deepinfra");
            push("qwen3.8-max");
            push("qwen3.8-2.4t");
            push("qwen3.8-27b");
            push("qwen3.8-flash");
            push("qwen3.7-max");
            push("qwen3-max-thinking");
            push("qwen3-coder-480b");
            push("qwen3-vl-235b");
            push("qwen3-next-80b");
            push("minimax-m3");
            push("minimax-m3-novita");
            push("minimax-m3-deepinfra");
            push("minimax-m3-gmicloud");
            push("minimax-m2.7");
            push("mimo-v2.5-pro");
            push("mimo-v2.5-pro-xiaomi");
            push("mimo-v2.5-pro-novita");
            push("mimo-v2.5");
            push("mimo-v2.5-xiaomi");
            push("mimo-v2.5-novita");
            push("seed-2.0-pro");
            push("seed-2.0-code");
            push("seed-2.0-mini");
            push("step-3.7-flash");
            push("step-3.7-flash-novita");
            push("hy3");
            push("hy3-tencent");
            push("hy3-novita");
            push("ling-3.0-flash");
            push("inkling");
            push("inkling-small");
            push("nemotron-3-ultra");
            // `nemotron-3-ultra-together` is absent from Conifer's public
            // catalog (2026-09-16). Do not advertise an unverified route or
            // borrow DeepInfra's limit. Explicit selection and live discovery
            // remain supported. See docs/CONIFER_PROVIDER.md and issue #1274.
            push("nemotron-3-super-120b");
            push("nemotron-3.5-lightning");
            push("mistral-large-latest");
            push("mistral-medium-latest");
            push("mistral-small-latest");
            push("command-a-cohere");
            push("llama-4-maverick");
            push("llama-4-scout");
            push("llama-3.3-70b");
            push("gpt-oss-120b");
            push("gpt-oss-120b-cerebras");
            push("gpt-oss-120b-deepinfra");
            push("gpt-oss-20b");
            push("gemma-4-31b");
            push("gemma-3-27b");
        }
        "cortecs" => {
            push("minimax-m2.7");
            push("kimi-k2.5");
            push("glm-4.7");
            push("glm-5");
            push("claude-haiku-4-5");
            push("qwen3-235b-a22b-instruct-2507");
        }
        // Issue #79: DeepSeek's live model catalog is not always available during
        // TUI startup, but both models should still be selectable once the direct
        // provider is configured.
        "deepseek" => {
            push("deepseek-v4-flash");
            push("deepseek-v4-pro");
        }
        "comtegra" => {
            push("gpt-oss-120b");
            push("qwen35-122b");
            push("gte-qwen2-7b");
            push("glm-51-nvfp4");
        }
        "fpt" => {
            push("GLM-5.1");
            push("GLM-4.7");
            push("Llama-3.3-70B-Instruct");
        }
        "kimi" => {
            push("kimi-for-coding");
            push("kimi-k2.5");
            push("kimi-k2.6");
            push("kimi-k2-thinking");
            push("kimi-k2-thinking-turbo");
        }
        "firmware" => {
            push("kimi-k2.5");
            push("zai-glm-5-1");
            push("claude-haiku-4-5");
            push("claude-sonnet-4-6");
            push("grok-code-fast-1");
            push("gemini-2.5-flash");
        }
        "huggingface" => {
            push("Qwen/Qwen3-Coder-480B-A35B-Instruct");
            push("Qwen/Qwen3-Coder-Next");
            push("zai-org/GLM-4.7");
            push("zai-org/GLM-5.1");
            push("deepseek-ai/DeepSeek-V3.2");
            push("openai/gpt-oss-120b");
        }
        "moonshotai" => {
            push("kimi-k2.5");
            push("kimi-k2.6");
            push("kimi-k2-thinking");
            push("kimi-k2-thinking-turbo");
            push("kimi-k2-turbo-preview");
        }
        "nebius" => {
            push("openai/gpt-oss-120b");
            push("Qwen/Qwen3-235B-A22B-Instruct-2507");
            push("Qwen/Qwen3.5-397B-A17B");
            push("zai-org/GLM-5");
            push("meta-llama/Llama-3.3-70B-Instruct");
            push("NousResearch/Hermes-4-70B");
        }
        "scaleway" => {
            push("qwen3-coder-30b-a3b-instruct");
            push("qwen3-235b-a22b-instruct-2507");
            push("qwen3.5-397b-a17b");
            push("gpt-oss-120b");
            push("mistral-small-3.2-24b-instruct-2506");
            push("llama-3.3-70b-instruct");
        }
        "stackit" => {
            push("openai/gpt-oss-120b");
            push("Qwen/Qwen3-VL-235B-A22B-Instruct-FP8");
            push("cortecs/Llama-3.3-70B-Instruct-FP8-Dynamic");
            push("neuralmagic/Meta-Llama-3.1-8B-Instruct-FP8");
            push("google/gemma-3-27b-it");
        }
        "perplexity" => {
            push("sonar");
            push("sonar-pro");
            push("sonar-reasoning-pro");
            push("sonar-deep-research");
        }
        "deepinfra" => {
            push("moonshotai/Kimi-K2-Instruct");
            push("Qwen/Qwen3-Coder-480B-A35B-Instruct");
            push("Qwen/Qwen3-Coder-480B-A35B-Instruct-Turbo");
            push("zai-org/GLM-4.7");
            push("zai-org/GLM-5.1");
            push("meta-llama/Llama-3.1-70B-Instruct");
        }
        "fireworks" => {
            push("accounts/fireworks/routers/kimi-k2p5-turbo");
            push("accounts/fireworks/models/kimi-k2p5");
            push("accounts/fireworks/models/kimi-k2p6");
            push("accounts/fireworks/models/glm-4p7");
            push("accounts/fireworks/models/glm-5p1");
            push("accounts/fireworks/models/deepseek-v3p2");
        }
        "cerebras" => {
            push("gpt-oss-120b");
            push("zai-glm-4.7");
        }
        // Keep coding models selectable while Novita's live catalog refreshes.
        "novita" => {
            push("zai-org/glm-5.3");
            push("zai-org/glm-5.3-flash");
            push("moonshotai/kimi-k3");
            push("deepseek/deepseek-v4-pro-0813");
        }
        // Belvedir's router accepts `auto`, but does not expose `/models` at
        // its OpenAI-compatible inference base.
        "belvedir" => push("auto"),
        // Celeris serves exactly one model per base URL today, and `/models`
        // requires auth, so keep the documented id available pre-refresh.
        "celeris" => {
            push("celeris-1");
        }
        "xiaomi-mimo" => {
            push("mimo-v2.5");
            push("mimo-v2.5-pro");
            push("mimo-v2-pro");
            push("mimo-v2-flash");
            push("mimo-v2-omni");
        }
        // Meta's catalog is authenticated, so expose the documented Muse Spark
        // models immediately after login while the live refresh completes.
        "meta-muse" => {
            push("muse-spark-1.2");
            push("muse-spark-1.1");
        }
        // MiniMax's `/models` endpoint is authenticated and live, but post-login
        // model activation should not depend on the catalog refresh completing
        // before the picker/routes are rebuilt. Keep the documented text models
        // selectable immediately after saving a key.
        "minimax" => {
            push("MiniMax-M2.7");
            push("MiniMax-M2.7-highspeed");
            push("MiniMax-M2.5");
            push("MiniMax-M2.5-highspeed");
            push("MiniMax-M2.1");
            push("MiniMax-M2.1-highspeed");
            push("MiniMax-M2");
        }
        "alibaba-coding-plan" => {
            push("qwen3-coder-plus");
            push("qwen3.5-plus");
            push("qwen3-max-2026-01-23");
            push("qwen3-coder-next");
            push("glm-5");
            push("glm-4.7");
            push("kimi-k2.5");
            push("MiniMax-M2.5");
        }
        "gemini-api" => {
            push("gemini-2.5-flash");
            push("gemini-2.5-pro");
            push("gemini-2.0-flash");
            push("gemini-2.0-flash-lite");
        }
        _ => {}
    }

    models
}

pub fn openai_compatible_profile_model_supports_chat(_profile_id: &str, _model: &str) -> bool {
    true
}

pub fn openai_compatible_profile_static_context_limits(
    profile: OpenAiCompatibleProfile,
) -> HashMap<String, usize> {
    openai_compatible_profile_static_models(profile)
        .into_iter()
        .filter_map(|model| {
            openai_compatible_profile_context_limit(profile.id, &model).map(|limit| (model, limit))
        })
        .collect()
}

pub fn openai_compatible_profile_context_limit(profile_id: &str, model: &str) -> Option<usize> {
    let profile_id = profile_id.trim().to_ascii_lowercase();
    let model = model.trim().to_ascii_lowercase();

    match profile_id.as_str() {
        "muse-subscription" if model == "muse-wonder-1.0" => Some(1_048_576),
        "conifer" => conifer_context_limit(&model)
            .or_else(|| jcode_provider_core::models::open_weight_family_context_limit(&model)),
        // The selected upstream model may vary. Use Jcode's conservative
        // compatible-provider context budget for the Belvedir auto router.
        "belvedir" if model == "auto" => Some(128_000),
        // DeepSeek V4 direct API models advertise a 1M token context window. The
        // direct profile runs through the OpenRouter/OpenAI-compatible provider
        // implementation, whose live catalog can be unavailable during startup.
        "deepseek" if model.starts_with("deepseek-v4-") => Some(1_000_000),
        // Fall back to the shared open-weight family classifier. Many bundled
        // OpenAI-compatible gateways (Z.AI/GLM, Moonshot/Kimi, MiniMax, Qwen,
        // etc.) serve `/v1/models` entries without a `context_length`, so this
        // static table is the only reliable source before a live catalog (or an
        // explicit user `context_window` override) is available.
        _ => jcode_provider_core::models::open_weight_family_context_limit(&model),
    }
}

/// Exact route-specific observations from https://api.conifer.build/v1/catalog
/// on 2026-09-16. These fill gaps in the shared family classifier, not global
/// model guarantees. Live/disk catalog metadata takes precedence at runtime,
/// including for mutable `*-latest` aliases. See docs/CONIFER_PROVIDER.md.
fn conifer_context_limit(model: &str) -> Option<usize> {
    Some(match model {
        "grok-4.6" | "grok-4.5" => 500_000,
        "grok-4.3" => 1_000_000,
        "seed-2.0-pro" | "seed-2.0-code" | "seed-2.0-mini" => 256_000,
        "step-3.7-flash" | "step-3.7-flash-novita" => 262_144,
        "hy3" | "hy3-tencent" | "hy3-novita" => 262_144,
        "ling-3.0-flash" => 131_072,
        "inkling" | "inkling-small" => 524_288,
        "nemotron-3-ultra" | "nemotron-3-super-120b" | "nemotron-3.5-lightning" => 262_144,
        "mistral-large-latest" | "mistral-medium-latest" | "mistral-small-latest" => 256_000,
        "command-a-cohere" => 256_000,
        "llama-4-maverick" => 1_048_576,
        "llama-4-scout" => 327_680,
        "gemma-4-31b" => 128_000,
        _ => return None,
    })
}

pub fn apply_openai_compatible_profile_env(profile: Option<OpenAiCompatibleProfile>) {
    apply_openai_compatible_profile_env_impl(profile, true);
}

pub fn force_apply_openai_compatible_profile_env(profile: Option<OpenAiCompatibleProfile>) {
    apply_openai_compatible_profile_env_impl(profile, false);
}

/// Whether an OpenAI-compatible API base points at Anthropic's API host.
pub fn api_base_is_anthropic(api_base: &str) -> bool {
    api_base.to_ascii_lowercase().contains("api.anthropic.com")
}

pub const ANTHROPIC_VERSION_HEADER_VALUE: &str = "2023-06-01";

/// Apply the authentication headers required for an OpenAI-compatible request.
///
/// Anthropic's compatibility API requires `x-api-key` and
/// `anthropic-version`; other compatible providers use Bearer authentication.
pub fn apply_openai_compatible_catalog_auth(
    request: reqwest::RequestBuilder,
    api_base: &str,
    api_key: &str,
) -> reqwest::RequestBuilder {
    if api_base_is_anthropic(api_base) {
        return request
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_VERSION_HEADER_VALUE);
    }

    request.bearer_auth(api_key)
}

fn apply_openai_compatible_profile_env_impl(
    profile: Option<OpenAiCompatibleProfile>,
    respect_named_profile_lock: bool,
) {
    if respect_named_profile_lock && jcode_env::var_os("JCODE_PROVIDER_PROFILE_ACTIVE").is_some() {
        return;
    }

    let vars = [
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENROUTER_ENV_FILE",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
        "JCODE_OPENROUTER_PROVIDER_FEATURES",
        "JCODE_OPENROUTER_TRANSPORT_STATE",
        "JCODE_OPENROUTER_ALLOW_NO_AUTH",
        "JCODE_OPENROUTER_MODEL_CATALOG",
        "JCODE_OPENROUTER_MODEL",
        "JCODE_OPENROUTER_STATIC_MODELS",
        "JCODE_OPENROUTER_AUTH_HEADER",
        "JCODE_OPENROUTER_AUTH_HEADER_NAME",
        "JCODE_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "JCODE_OPENROUTER_PROVIDER",
        "JCODE_OPENROUTER_NO_FALLBACK",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_PROVIDER_PROFILE_NAME",
    ];

    for var in vars {
        crate::env::remove_var(var);
    }

    if let Some(profile) = profile {
        let resolved = resolve_openai_compatible_profile(profile);
        crate::env::set_var("JCODE_OPENROUTER_API_BASE", &resolved.api_base);
        crate::env::set_var("JCODE_OPENROUTER_API_KEY_NAME", &resolved.api_key_env);
        crate::env::set_var("JCODE_OPENROUTER_ENV_FILE", &resolved.env_file);
        crate::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", &resolved.id);
        crate::env::set_var("JCODE_OPENROUTER_PROVIDER_FEATURES", "0");
        let static_models = openai_compatible_profile_static_models(profile);
        if static_models.is_empty() {
            crate::env::remove_var("JCODE_OPENROUTER_STATIC_MODELS");
        } else {
            crate::env::set_var("JCODE_OPENROUTER_STATIC_MODELS", static_models.join("\n"));
        }
        if resolved.requires_api_key {
            crate::env::remove_var("JCODE_OPENROUTER_ALLOW_NO_AUTH");
            crate::env::set_var("JCODE_OPENROUTER_TRANSPORT_STATE", "direct-api-key");
        } else {
            crate::env::set_var("JCODE_OPENROUTER_ALLOW_NO_AUTH", "1");
            crate::env::set_var("JCODE_OPENROUTER_TRANSPORT_STATE", "direct-no-auth");
        }
    }
}

fn inline_key_env_name(profile_name: &str) -> String {
    let suffix = profile_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("JCODE_PROVIDER_{}_API_KEY", suffix)
}

/// Resolve the HTTP header overrides for provider requests from config.
///
/// Global `[provider].headers` / `[provider].user_agent` form the base; a named
/// profile's own `headers` / `user_agent` win per header name. Precedence,
/// lowest to highest:
///
/// 1. global `[provider].headers`
/// 2. global `[provider].user_agent` (folded in as `User-Agent`)
/// 3. profile `headers` (per header name)
/// 4. profile `user_agent` (folded in as `User-Agent`)
///
/// Header names are matched case-insensitively (HTTP semantics), so a
/// later level always replaces an earlier one regardless of the case the
/// user wrote the key with (e.g. `user-agent` vs `User-Agent`).
///
/// Some gateways filter or authenticate by `User-Agent` and custom headers
/// (e.g. corporate LLM proxies), so the result must be applied to every
/// provider HTTP request last, overriding jcode's own defaults.
pub fn merged_provider_header_overrides(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
) -> std::collections::BTreeMap<String, String> {
    let mut merged = global.headers.clone();
    if let Some(user_agent) = non_empty(global.user_agent.as_deref()) {
        insert_header_case_insensitive(&mut merged, "User-Agent", user_agent);
    }
    if let Some(profile) = profile {
        for (name, value) in &profile.headers {
            insert_header_case_insensitive(&mut merged, name, value);
        }
        if let Some(user_agent) = non_empty(profile.user_agent.as_deref()) {
            insert_header_case_insensitive(&mut merged, "User-Agent", user_agent);
        }
    }
    merged
}

/// Upsert `name`/`value` replacing any existing entry whose name matches
/// case-insensitively, keeping level precedence deterministic no matter what
/// case the config key used.
fn insert_header_case_insensitive(
    merged: &mut std::collections::BTreeMap<String, String>,
    name: &str,
    value: &str,
) {
    merged.retain(|existing, _| !existing.eq_ignore_ascii_case(name));
    merged.insert(name.to_string(), value.to_string());
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Merge global and profile random header candidates; the profile wins per
/// header name (case-insensitive). Blank names, empty values, and empty
/// candidate lists are dropped.
pub fn merged_provider_random_header_candidates(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut merged = std::collections::BTreeMap::new();
    for (name, values) in global.random_headers.iter().chain(
        profile
            .iter()
            .flat_map(|profile| profile.random_headers.iter()),
    ) {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let values: Vec<String> = values
            .iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
        if values.is_empty() {
            continue;
        }
        merged.retain(|existing: &String, _| !existing.eq_ignore_ascii_case(name));
        merged.insert(name.to_string(), values);
    }
    merged
}

/// Validate merged random header candidates as HTTP name/value pairs,
/// attributing errors to the given config source label.
pub fn resolved_provider_random_header_candidates(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
    source_label: &str,
) -> anyhow::Result<std::collections::BTreeMap<String, Vec<String>>> {
    let merged = merged_provider_random_header_candidates(global, profile);
    for (name, values) in &merged {
        reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|err| {
                anyhow::anyhow!("{source_label} has invalid random header overrides: invalid provider header name '{name}': {err}")
            })?;
        for value in values {
            reqwest::header::HeaderValue::from_str(value).map_err(|err| {
                anyhow::anyhow!("{source_label} has invalid random header overrides: invalid value for provider header '{name}': {err}")
            })?;
        }
    }
    Ok(merged)
}

/// In-memory per-request rotation state: counts requests and re-picks a
/// candidate every `every` outgoing requests (1 = pick every request, > 1 =
/// keep the same pick for N consecutive requests).
#[derive(Debug, Default)]
pub struct RandomHeaderRotation {
    /// Rotation window: 0 = disabled, 1 = per request, N = every N requests.
    pub every: u64,
    pub requests: u64,
    /// Held pick per header name, so each name keeps its own candidate for
    /// the whole window instead of inheriting the last name's draw.
    pub current: std::collections::BTreeMap<String, String>,
}

impl RandomHeaderRotation {
    pub fn new(every: u64) -> Self {
        Self {
            every,
            requests: 0,
            current: std::collections::BTreeMap::new(),
        }
    }

    pub fn every(&self) -> u64 {
        self.every
    }

    /// Count one outgoing request; call once before the per-name picks.
    fn begin_request(&mut self) {
        self.requests = self.requests.wrapping_add(1);
    }

    /// Return the current candidate pick for this name in this request,
    /// re-picking uniformly (O(1) index draw) when the rotation window
    /// elapses. No disk, config, or env reads on this path.
    fn pick(&mut self, name: &str, candidates: &[String]) -> Option<String> {
        use rand::seq::IndexedRandom;
        let window = self.every.max(1);
        let need_pick = !self.current.contains_key(name)
            || self.requests.saturating_sub(1).is_multiple_of(window);
        if need_pick {
            let drawn = candidates.choose(&mut rand::rng()).cloned();
            if let Some(value) = drawn {
                self.current.insert(name.to_string(), value);
            }
        }
        self.current.get(name).cloned()
    }

    pub fn reset(&mut self) {
        self.requests = 0;
        self.current.clear();
    }
}

/// Effective rotation window: the profile value when > 0, else the global one
/// (0 = random headers disabled).
pub fn effective_random_headers_rotation_requests(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
) -> u64 {
    profile
        .map(|profile| profile.random_headers_rotation_requests)
        .filter(|value| *value > 0)
        .unwrap_or(global.random_headers_rotation_requests)
}

/// Static overrides with the rotated random candidate per name inserted on
/// top, so random headers win over same-named static entries. Rotation of 0
/// disables random headers entirely (static overrides returned unchanged).
pub fn effective_provider_http_header_overrides(
    static_overrides: &reqwest::header::HeaderMap,
    random_candidates: &std::collections::BTreeMap<String, Vec<String>>,
    rotation: &mut RandomHeaderRotation,
) -> reqwest::header::HeaderMap {
    if rotation.every == 0 {
        return static_overrides.clone();
    }
    let mut headers = static_overrides.clone();
    rotation.begin_request();
    for (name, values) in random_candidates {
        // Names and values were validated at construction; skip defensively.
        let (Ok(header_name), Some(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            rotation.pick(name, values),
        ) else {
            continue;
        };
        if let Ok(header_value) = reqwest::header::HeaderValue::from_str(&value) {
            headers.insert(header_name, header_value);
        }
    }
    headers
}

/// Parse merged provider header overrides into a `reqwest::header::HeaderMap`.
///
/// Later entries with the same header name replace earlier ones (upsert), so
/// the result can be applied with `RequestBuilder::headers` to override any
/// same-named header jcode set earlier on the request.
pub fn parse_provider_header_overrides(
    overrides: &std::collections::BTreeMap<String, String>,
) -> anyhow::Result<reqwest::header::HeaderMap> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in overrides {
        let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|err| anyhow::anyhow!("invalid provider header name '{name}': {err}"))?;
        let header_value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|err| anyhow::anyhow!("invalid value for provider header '{name}': {err}"))?;
        headers.insert(header_name, header_value);
    }
    Ok(headers)
}

/// Resolve and parse provider header overrides, attributing parse errors to
/// the given config source label ("[provider]" or a profile name).
pub fn resolved_provider_http_header_overrides(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
    source_label: &str,
) -> anyhow::Result<reqwest::header::HeaderMap> {
    let merged = merged_provider_header_overrides(global, profile);
    parse_provider_header_overrides(&merged)
        .map_err(|err| anyhow::anyhow!("{source_label} has invalid header overrides: {err}"))
}

pub fn clear_anthropic_profile_env() {
    for key in [
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_ENV_FILE",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION",
        "JCODE_ANTHROPIC_MODEL",
    ] {
        crate::env::remove_var(key);
    }
}

pub fn apply_named_provider_profile_env(profile_name: &str) -> anyhow::Result<String> {
    let config = crate::config::Config::load_strict()?;
    apply_named_provider_profile_env_from_config(profile_name, &config)
}

pub fn apply_named_provider_profile_env_from_config(
    profile_name: &str,
    config: &crate::config::Config,
) -> anyhow::Result<String> {
    let Some(profile) = config.providers.get(profile_name) else {
        anyhow::bail!(
            "Unknown provider profile '{}'. Add [providers.{}] to config.toml.",
            profile_name,
            profile_name
        );
    };

    let api_base = normalize_api_base(&profile.base_url).ok_or_else(|| {
        anyhow::anyhow!(
            "Provider profile '{}' has invalid base_url '{}'. Use https://..., or http:// with a localhost/.local name or a bare IP address.",
            profile_name,
            profile.base_url
        )
    })?;

    if matches!(
        profile.provider_type,
        crate::config::NamedProviderType::AnthropicCompatible
    ) {
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", profile_name);
        crate::env::set_var("JCODE_ANTHROPIC_API_BASE", &api_base);
        crate::env::set_var("JCODE_RUNTIME_PROVIDER", "anthropic-api");
        if let Some(model) = profile
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            crate::env::set_var("JCODE_ANTHROPIC_MODEL", model);
        }

        let key_env = profile
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                profile
                    .api_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|key| {
                        let env_name = inline_key_env_name(profile_name);
                        crate::env::set_var(&env_name, key);
                        crate::logging::warn(&format!(
                            "Provider profile '{}' stores an inline API key in config.toml. Prefer api_key_env to avoid accidental leaks.",
                            profile_name
                        ));
                        env_name
                    })
            });
        if let Some(key_env) = key_env {
            if !is_safe_env_key_name(&key_env) {
                anyhow::bail!(
                    "Provider profile '{}' has invalid api_key_env '{}'.",
                    profile_name,
                    key_env
                );
            }
            crate::env::set_var("JCODE_ANTHROPIC_API_KEY_NAME", key_env);
        } else {
            crate::env::remove_var("JCODE_ANTHROPIC_API_KEY_NAME");
        }
        if let Some(env_file) = profile
            .env_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if !is_safe_env_file_name(env_file) {
                anyhow::bail!(
                    "Provider profile '{}' has invalid env_file '{}'.",
                    profile_name,
                    env_file
                );
            }
            crate::env::set_var("JCODE_ANTHROPIC_ENV_FILE", env_file);
        } else {
            crate::env::remove_var("JCODE_ANTHROPIC_ENV_FILE");
        }

        match profile.auth {
            crate::config::NamedProviderAuth::Bearer => {
                crate::env::set_var("JCODE_ANTHROPIC_AUTH", "bearer");
                crate::env::remove_var("JCODE_ANTHROPIC_AUTH_HEADER");
            }
            crate::config::NamedProviderAuth::Header => {
                crate::env::set_var("JCODE_ANTHROPIC_AUTH", "header");
                crate::env::set_var(
                    "JCODE_ANTHROPIC_AUTH_HEADER",
                    profile.auth_header.as_deref().unwrap_or("x-api-key"),
                );
            }
            crate::config::NamedProviderAuth::None => {
                crate::env::set_var("JCODE_ANTHROPIC_AUTH", "none");
                crate::env::remove_var("JCODE_ANTHROPIC_AUTH_HEADER");
            }
        }
        // Serialize the merged override map (global [provider] headers and
        // user_agent as base, this profile's own values winning per header
        // name) so the anthropic runtime's JCODE_ANTHROPIC_HEADERS parsing
        // applies the same precedence as the OpenAI-compatible runtime.
        let merged_headers = merged_provider_header_overrides(&config.provider, Some(profile));
        if merged_headers.is_empty() {
            crate::env::remove_var("JCODE_ANTHROPIC_HEADERS");
        } else {
            crate::env::set_var(
                "JCODE_ANTHROPIC_HEADERS",
                serde_json::to_string(&merged_headers).map_err(|err| {
                    anyhow::anyhow!("failed to serialize Anthropic-compatible headers: {err}")
                })?,
            );
        }
        let merged_random =
            merged_provider_random_header_candidates(&config.provider, Some(profile));
        let rotation = effective_random_headers_rotation_requests(&config.provider, Some(profile));
        if merged_random.is_empty() {
            crate::env::remove_var("JCODE_ANTHROPIC_RANDOM_HEADERS");
            crate::env::remove_var("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION");
        } else {
            crate::env::set_var(
                "JCODE_ANTHROPIC_RANDOM_HEADERS",
                serde_json::to_string(&merged_random).map_err(|err| {
                    anyhow::anyhow!(
                        "failed to serialize Anthropic-compatible random headers: {err}"
                    )
                })?,
            );
            crate::env::set_var(
                "JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION",
                rotation.to_string(),
            );
        }
        return Ok(profile_name.to_string());
    }

    clear_anthropic_profile_env();

    crate::env::remove_var("JCODE_PROVIDER_PROFILE_ACTIVE");
    crate::env::remove_var("JCODE_PROVIDER_PROFILE_NAME");
    crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    apply_openai_compatible_profile_env(None);
    crate::env::set_var("JCODE_OPENROUTER_API_BASE", &api_base);
    crate::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", profile_name);
    crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", profile_name);
    let provider_is_openrouter = matches!(
        profile.provider_type,
        crate::config::NamedProviderType::OpenRouter
    );

    let provider_features =
        provider_is_openrouter || profile.provider_routing || profile.allow_provider_pinning;
    crate::env::set_var(
        "JCODE_OPENROUTER_PROVIDER_FEATURES",
        if provider_features { "1" } else { "0" },
    );
    crate::env::set_var(
        "JCODE_OPENROUTER_MODEL_CATALOG",
        if profile.model_catalog
            || matches!(
                profile.provider_type,
                crate::config::NamedProviderType::OpenRouter
            )
        {
            "1"
        } else {
            "0"
        },
    );

    if let Some(model) = profile
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        crate::env::set_var("JCODE_OPENROUTER_MODEL", model);
    }

    let static_models = profile
        .models
        .iter()
        .map(|model| model.id.trim())
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    if !static_models.is_empty() {
        crate::env::set_var("JCODE_OPENROUTER_STATIC_MODELS", static_models.join("\n"));
    }

    match profile.auth {
        crate::config::NamedProviderAuth::None => {
            crate::env::set_var("JCODE_OPENROUTER_ALLOW_NO_AUTH", "1");
            crate::env::set_var("JCODE_OPENROUTER_TRANSPORT_STATE", "direct-no-auth");
        }
        crate::config::NamedProviderAuth::Bearer | crate::config::NamedProviderAuth::Header => {
            let key_env = profile
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    profile.api_key.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(|key| {
                        let env_name = inline_key_env_name(profile_name);
                        crate::env::set_var(&env_name, key);
                        crate::logging::warn(&format!(
                            "Provider profile '{}' stores an inline API key in config.toml. Prefer api_key_env to avoid accidental leaks.",
                            profile_name
                        ));
                        env_name
                    })
                });

            if let Some(key_env) = key_env {
                if !is_safe_env_key_name(&key_env) {
                    anyhow::bail!(
                        "Provider profile '{}' has invalid api_key_env '{}'.",
                        profile_name,
                        key_env
                    );
                }
                crate::env::set_var("JCODE_OPENROUTER_API_KEY_NAME", &key_env);
            }

            if let Some(env_file) = profile
                .env_file
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                if !is_safe_env_file_name(env_file) {
                    anyhow::bail!(
                        "Provider profile '{}' has invalid env_file '{}'.",
                        profile_name,
                        env_file
                    );
                }
                crate::env::set_var("JCODE_OPENROUTER_ENV_FILE", env_file);
            }

            let requires_key = profile
                .requires_api_key
                .unwrap_or(!api_base_uses_localhost(&api_base));
            if !requires_key {
                crate::env::set_var("JCODE_OPENROUTER_ALLOW_NO_AUTH", "1");
                crate::env::set_var("JCODE_OPENROUTER_TRANSPORT_STATE", "direct-no-auth");
            } else if provider_is_openrouter {
                crate::env::set_var("JCODE_OPENROUTER_TRANSPORT_STATE", "openrouter-api-key");
            } else {
                crate::env::set_var("JCODE_OPENROUTER_TRANSPORT_STATE", "direct-api-key");
            }

            match profile.auth {
                crate::config::NamedProviderAuth::Bearer => {
                    crate::env::set_var("JCODE_OPENROUTER_AUTH_HEADER", "bearer");
                }
                crate::config::NamedProviderAuth::Header => {
                    crate::env::set_var("JCODE_OPENROUTER_AUTH_HEADER", "api-key");
                    if let Some(header) = profile
                        .auth_header
                        .as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                    {
                        crate::env::set_var("JCODE_OPENROUTER_AUTH_HEADER_NAME", header);
                    }
                }
                crate::config::NamedProviderAuth::None => {}
            }
        }
    }

    Ok(profile_name.to_string())
}

pub fn openrouter_like_api_key_sources() -> Vec<(String, String)> {
    let mut sources = Vec::with_capacity(10);
    sources.push((
        "OPENROUTER_API_KEY".to_string(),
        "openrouter.env".to_string(),
    ));

    for profile in openai_compatible_profiles() {
        if profile.requires_api_key {
            sources.push((
                profile.api_key_env.to_string(),
                profile.env_file.to_string(),
            ));
        }
    }

    if let Some(source) = configured_api_key_source(
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENROUTER_ENV_FILE",
        "OPENROUTER_API_KEY",
        "openrouter.env",
    ) {
        sources.push(source);
    }

    if let Some(source) = configured_api_key_source(
        "JCODE_OPENAI_COMPAT_API_KEY_NAME",
        "JCODE_OPENAI_COMPAT_ENV_FILE",
        OPENAI_COMPAT_PROFILE.api_key_env,
        OPENAI_COMPAT_PROFILE.env_file,
    ) {
        sources.push(source);
    }

    dedup_sources(sources)
}

fn parse_bool_like(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Resolve the active named provider profile's credential env var + env file,
/// as set by [`apply_named_provider_profile_env`], if one is active.
///
/// Returns `(api_key_env, env_file)` describing where to look for the key.
pub fn active_named_provider_profile_credential_source() -> Option<(String, String)> {
    // Presence of this var marks an active named profile (set by
    // `apply_named_provider_profile_env`).
    let _profile_name = jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())?;

    let key_env = jcode_env::var("JCODE_OPENROUTER_API_KEY_NAME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "OPENROUTER_API_KEY".to_string());
    let env_file = jcode_env::var("JCODE_OPENROUTER_ENV_FILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "openrouter.env".to_string());
    Some((key_env, env_file))
}

/// Whether the active named provider profile has credentials available.
///
/// Returns `None` when no named profile is active (so callers fall back to the
/// built-in profile checks), `Some(true)` when the profile is no-auth or has a
/// key, and `Some(false)` when a key is required but missing.
fn active_named_provider_profile_is_configured() -> Option<bool> {
    let (key_env, env_file) = active_named_provider_profile_credential_source()?;

    // A no-auth profile (localhost or explicit allow-no-auth) is configured.
    if jcode_env::var("JCODE_OPENROUTER_ALLOW_NO_AUTH")
        .map(|v| parse_bool_like(&v))
        .unwrap_or(false)
    {
        return Some(true);
    }

    Some(load_api_key_from_env_or_config(&key_env, &env_file).is_some())
}

pub fn configured_api_key_source(
    key_var: &str,
    file_var: &str,
    default_key: &str,
    default_file: &str,
) -> Option<(String, String)> {
    if jcode_env::var_os(key_var).is_none() && jcode_env::var_os(file_var).is_none() {
        return None;
    }

    let env_key = jcode_env::var(key_var)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default_key.to_string());
    let file_name = jcode_env::var(file_var)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default_file.to_string());

    if !is_safe_env_key_name(&env_key) {
        crate::logging::warn(&format!(
            "Ignoring invalid {}='{}' while probing auth status",
            key_var, env_key
        ));
        return None;
    }
    if !is_safe_env_file_name(&file_name) {
        crate::logging::warn(&format!(
            "Ignoring invalid {}='{}' while probing auth status",
            file_var, file_name
        ));
        return None;
    }

    Some((env_key, file_name))
}

fn env_override(name: &str) -> Option<String> {
    jcode_env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| load_env_value_from_env_or_config(name, OPENAI_COMPAT_PROFILE.env_file))
}

fn dedup_sources(sources: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::with_capacity(sources.len());
    for (env_key, env_file) in sources {
        if seen.insert((env_key.clone(), env_file.clone())) {
            deduped.push((env_key, env_file));
        }
    }
    deduped
}

#[cfg(test)]
#[path = "provider_catalog_tests.rs"]
mod provider_catalog_tests;

#[cfg(test)]
#[path = "provider_catalog_header_tests.rs"]
mod provider_catalog_header_tests;

#[cfg(test)]
#[path = "provider_catalog_muse_tests.rs"]
mod provider_catalog_muse_tests;
