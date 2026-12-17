use super::pricing::{cheapness_for_route, openrouter_pricing_from_model_pricing};
use super::{ModelRoute, RouteCostConfidence, RouteCostSource, provider_for_model};
use std::collections::{BTreeSet, HashMap};

pub fn is_listable_model_name(model: &str) -> bool {
    let trimmed = model.trim();
    !trimmed.is_empty()
        && !matches!(trimmed, "copilot models" | "openrouter models")
        && !model_name_is_likely_non_chat(trimmed)
}

/// Label for one named-provider model id from `[providers.<profile>.models]`.
/// `None` for missing or unnamed models, which keep their raw id.
pub fn named_profile_model_label(profile_id: &str, model_id: &str) -> Option<String> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return None;
    }
    let profile = crate::config::config().providers.get(profile_id)?;
    profile
        .models
        .iter()
        .find(|model| model.id.trim() == model_id)
        .and_then(|model| model.display_name.as_deref().or(model.name.as_deref()))
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(ToString::to_string)
}

/// Every named-provider model label keyed by profile id and wire id.
/// Collected once per picker render instead of re-reading config per row.
pub fn named_profile_model_labels() -> HashMap<(String, String), String> {
    let mut labels = HashMap::new();
    for (profile_id, profile) in crate::config::config().providers.iter() {
        for model in &profile.models {
            let Some(label) = model
                .display_name
                .as_deref()
                .or(model.name.as_deref())
                .map(str::trim)
                .filter(|l| !l.is_empty())
            else {
                continue;
            };
            let id = model.id.trim();
            if id.is_empty() {
                continue;
            }
            labels.insert((profile_id.clone(), id.to_string()), label.to_string());
        }
    }
    labels
}

/// Config profile ids that could own the routes currently on screen.
/// `apply_named_provider_profile_env` stamps the active profile's config key
/// into these env vars, so other profiles' labels never apply.
pub fn active_named_profile_ids() -> Vec<String> {
    let mut ids = Vec::new();
    for env_name in [
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
    ] {
        let Some(value) = jcode_env::var(env_name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        if !ids.contains(&value) {
            ids.push(value);
        }
    }
    ids
}

/// Heuristic to keep obviously non-chat models (embeddings, speech, image,
/// rerankers, etc.) out of the chat model picker. OpenAI-compatible profiles
/// (e.g. NVIDIA NIM, FPT, Chutes, Groq) and Bedrock expose their *entire*
/// catalog, which otherwise floods the picker with hundreds of models that
/// can't be used for chat. The match is conservative and token-boundary aware
/// so it won't drop a legitimately named chat model.
pub fn model_name_is_likely_non_chat(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    // Strip any provider/path prefix so "01-ai/yi-large" -> matches on the full
    // string but boundary tokens still work across '/', '.', '-', '_' and ':'.
    let tokens: Vec<&str> = lower
        .split(|c: char| !(c.is_ascii_alphanumeric()))
        .filter(|t| !t.is_empty())
        .collect();

    // Substring markers that are unambiguous regardless of token boundaries.
    const SUBSTRING_MARKERS: &[&str] = &[
        "embed",
        "embedding",
        "rerank",
        "reranker",
        "whisper",
        "speech",
        "tts",
        "stt",
        "transcribe",
        "voxtral",
        "moderation",
        "guard",
        "upscale",
        "outpaint",
        "nemoretriever",
        "riva-translate",
        "gpt-audio",
        "style-transfer",
        "video-detector",
        "dall-e",
    ];
    if SUBSTRING_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }

    // Whole-token markers (avoid false positives like "vits" inside a word).
    const TOKEN_MARKERS: &[&str] = &[
        "vits",
        "pegasus",
        "asr",
        "ocr",
        "kie",
        "vad",
        "diffusion",
        "image",
        "vision",
        "bge",
        "gte",
        "e5",
        "nvclip",
        "orpheus",
        "lyria",
        "deplot",
        "parse",
        "gliner",
        "fuyu",
        "kosmos",
        "neva",
        "vila",
        "nvembed",
        "reward",
        "sora",
        "dalle",
        "realtime",
        "audio",
        "video",
    ];
    // Vision-language chat is legitimate, but a vision/chat marker must not
    // rescue an independently disqualifying media token (such as Sora).
    let vision_chat = tokens.contains(&"instruct")
        || tokens.contains(&"chat")
        || tokens.contains(&"vl")
        || tokens.contains(&"deepseek");
    tokens
        .iter()
        .any(|t| TOKEN_MARKERS.contains(t) && !(*t == "vision" && vision_chat))
}

pub fn openrouter_catalog_model_id(model: &str) -> Option<String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return None;
    }

    // A pinned spec (base@provider) means the base is what the catalog lists.
    // Map the base to its catalog id and keep the pin verbatim, otherwise a
    // '@'-containing name falls into the openrouter arm below and callers
    // like default_model_selection_from_route re-append the same pin.
    if let Some((base, pin)) = trimmed.rsplit_once('@')
        && !pin.trim().is_empty()
    {
        let base_id = openrouter_catalog_model_id(base)?;
        return Some(format!("{}@{}", base_id, pin));
    }

    match provider_for_model(trimmed) {
        Some("claude") => Some(format!("anthropic/{}", trimmed)),
        Some("openai") => Some(format!("openai/{}", trimmed)),
        Some("openrouter") => Some(trimmed.to_string()),
        _ => None,
    }
}

pub fn listable_model_names_from_routes(routes: &[ModelRoute]) -> Vec<String> {
    let mut models = Vec::new();
    let mut seen = BTreeSet::new();
    for route in routes {
        if is_listable_model_name(&route.model) && seen.insert(route.model.clone()) {
            models.push(route.model.clone());
        }
    }
    models
}

pub fn build_anthropic_oauth_route(
    model: &str,
    available: bool,
    detail: impl Into<String>,
) -> ModelRoute {
    ModelRoute {
        model: model.to_string(),
        provider: "Anthropic".to_string(),
        api_method: "claude-oauth".to_string(),
        available,
        detail: detail.into(),
        usage: None,
        cheapness: cheapness_for_route(model, "Anthropic", "claude-oauth"),
    }
}

pub fn build_openai_oauth_route(
    model: &str,
    available: bool,
    detail: impl Into<String>,
) -> ModelRoute {
    build_openai_route(model, "openai-oauth", available, detail)
}

pub fn build_openai_api_key_route(
    model: &str,
    available: bool,
    detail: impl Into<String>,
) -> ModelRoute {
    build_openai_route(model, "openai-api-key", available, detail)
}

pub fn build_chatgpt_web_route() -> ModelRoute {
    ModelRoute {
        model: super::CHATGPT_WEB_MODEL.to_string(),
        provider: "OpenAI".to_string(),
        api_method: "chatgpt-web".to_string(),
        available: true,
        detail: "logged-in Firefox ChatGPT session".to_string(),
        usage: None,
        cheapness: None,
    }
}

fn build_openai_route(
    model: &str,
    api_method: &str,
    available: bool,
    detail: impl Into<String>,
) -> ModelRoute {
    ModelRoute {
        model: model.to_string(),
        provider: "OpenAI".to_string(),
        api_method: api_method.to_string(),
        available,
        detail: detail.into(),
        usage: None,
        cheapness: cheapness_for_route(model, "OpenAI", api_method),
    }
}

pub fn build_copilot_route(model: &str, available: bool, detail: impl Into<String>) -> ModelRoute {
    ModelRoute {
        model: model.to_string(),
        provider: "Copilot".to_string(),
        api_method: "copilot".to_string(),
        available,
        detail: detail.into(),
        usage: None,
        cheapness: cheapness_for_route(model, "Copilot", "copilot"),
    }
}

pub fn build_openrouter_auto_route(
    model: &str,
    available: bool,
    auto_detail: impl Into<String>,
) -> ModelRoute {
    ModelRoute {
        model: model.to_string(),
        provider: "auto".to_string(),
        api_method: "openrouter".to_string(),
        available,
        detail: auto_detail.into(),
        usage: None,
        cheapness: cheapness_for_route(model, "auto", "openrouter"),
    }
}

pub fn build_openrouter_endpoint_route(
    model: &str,
    endpoint: &crate::provider::openrouter::EndpointInfo,
    available: bool,
    age_suffix: Option<&str>,
) -> ModelRoute {
    let mut detail = endpoint.detail_string();
    if let Some(age_suffix) = age_suffix.map(str::trim).filter(|value| !value.is_empty()) {
        if !detail.is_empty() {
            detail = format!("{}, {}", detail, age_suffix);
        } else {
            detail = age_suffix.to_string();
        }
    }

    ModelRoute {
        model: model.to_string(),
        provider: endpoint.provider_name.clone(),
        api_method: "openrouter".to_string(),
        available,
        detail,
        usage: None,
        cheapness: openrouter_pricing_from_model_pricing(
            &endpoint.pricing,
            RouteCostSource::OpenRouterEndpoint,
            RouteCostConfidence::High,
            Some(format!(
                "OpenRouter endpoint pricing for {}",
                endpoint.provider_name
            )),
        ),
    }
}

pub fn build_openrouter_fallback_provider_route(
    display_model: &str,
    catalog_model: &str,
    provider: &str,
) -> ModelRoute {
    ModelRoute {
        model: display_model.to_string(),
        provider: provider.to_string(),
        api_method: "openrouter".to_string(),
        available: true,
        detail: String::new(),
        usage: None,
        cheapness: cheapness_for_route(catalog_model, provider, "openrouter"),
    }
}

#[cfg(test)]
mod listable_tests {
    use super::{is_listable_model_name, model_name_is_likely_non_chat};

    #[test]
    fn keeps_real_chat_models() {
        for model in [
            "claude-opus-4-8",
            "gpt-5.5",
            "gemini-3.1-pro",
            "MiniMax-M2.5",
            "Qwen/Qwen3-235B-A22B-Thinking-2507",
            "Llama-3.3-70B-Instruct",
            "Qwen2.5-VL-7B-Instruct",
            "01-ai/yi-large",
            "anthropic/claude-opus-4.8",
            "deepseek-chat",
            "deepseek-v4-flash-vision-exp",
            "deepseek/deepseek-v4-flash-vision-exp",
            "a6api:deepseek-future-vision-preview",
            "kimi-k2",
        ] {
            assert!(
                is_listable_model_name(model),
                "expected chat model to be listable: {model}"
            );
        }
    }

    #[test]
    fn drops_non_chat_models() {
        for model in [
            "amazon.titan-embed-text-v2:0",
            "cohere.embed-v4:0",
            "Vietnamese_Embedding",
            "text-embedding-3-large",
            "FPT.AI-whisper-large-v3-turbo",
            "FPT.AI-whisper-medium",
            "FPT.AI-VITs",
            "FPT.AI-KIE-v1.7",
            "twelvelabs.pegasus-1-2-v1:0",
            "whisper-large-v3",
            "voxtral-small",
            "BAAI/bge-reranker-v2-m3",
            "llama-guard-3-8b",
            "omni-moderation-latest",
            "baai/bge-m3",
            "multilingual-e5-large",
            "gte-qwen2-7b",
            "nvidia/nvclip",
            "canopylabs/orpheus-v1-english",
            "google/lyria-3-pro-preview",
            "google/deplot",
            "nvidia/nemoretriever-parse",
            "nvidia/riva-translate-4b-instruct",
            "us.stability.stable-fast-upscale-v1:0",
            "us.stability.stable-outpaint-v1:0",
            "adept/fuyu-8b",
            "microsoft/kosmos-2",
            "nvidia/gliner-pii",
            "openai/gpt-audio",
            "openai/gpt-audio-mini",
            "us.stability.stable-style-transfer-v1:0",
            "nvidia/nemotron-4-340b-reward",
            "nvidia/ai-synthetic-video-detector",
            "sora-2-pro",
            "openai/sora-2",
            "dall-e-3",
            "gpt-image-1",
            "gpt-4o-audio-preview",
            "gpt-4o-realtime-preview",
            "gpt-realtime",
            "sora-2-vision-chat",
            "deepseek-image-vision",
        ] {
            assert!(
                model_name_is_likely_non_chat(model),
                "expected non-chat model to be filtered: {model}"
            );
            assert!(!is_listable_model_name(model));
        }
    }

    #[test]
    fn empty_and_sentinels_filtered() {
        assert!(!is_listable_model_name(""));
        assert!(!is_listable_model_name("   "));
        assert!(!is_listable_model_name("copilot models"));
        assert!(!is_listable_model_name("openrouter models"));
    }
}
