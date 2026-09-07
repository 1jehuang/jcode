//! Shared reasoning-effort ladders.
//!
//! Keep these in provider-core so provider runtimes and UI clients expose the
//! same ordered values. `swarm` and `swarm-deep` are Jcode UI sentinels rather
//! than wire-level provider values, but they belong in the selectable ladder.

/// OpenAI Responses API effort levels, followed by Jcode's swarm modes.
pub const OPENAI_SELECTABLE_EFFORTS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "swarm",
    "swarm-deep",
];

/// OpenRouter's unified reasoning effort levels.
///
/// OpenRouter currently treats `max` as an alias for `xhigh`, so it is not a
/// separate rung in this ladder.
pub const OPENROUTER_SELECTABLE_EFFORTS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "swarm",
    "swarm-deep",
];

/// Direct DeepSeek effort levels, followed by Jcode's swarm modes.
pub const DEEPSEEK_SELECTABLE_EFFORTS: &[&str] = &[
    "none",
    "low",
    "medium",
    "high",
    "max",
    "swarm",
    "swarm-deep",
];

/// https://dev.meta.ai/docs/reasoning.md: all Spark models support
/// minimal through xhigh. Only Standard-tier 1.3 additionally supports max.
/// `none` is rejected by Meta. Swarm entries are local orchestration modes.
pub fn meta_muse_efforts(model: &str) -> &'static [&'static str] {
    let model = model.trim().to_ascii_lowercase();
    if model == "muse-spark-1.3" {
        &[
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "swarm",
            "swarm-deep",
        ]
    } else if model.starts_with("muse-spark-") {
        &[
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "swarm",
            "swarm-deep",
        ]
    } else {
        &[]
    }
}

/// Convert a provider-advertised OpenAI/OpenRouter effort into the canonical
/// static value used by the provider trait.
pub fn canonical_reasoning_effort(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

/// Infer the selectable effort ladder when only provider/model identity is
/// available, such as in a remote TUI session.
pub fn inferred_reasoning_efforts(
    provider_name: Option<&str>,
    model_name: Option<&str>,
) -> Vec<&'static str> {
    let provider = provider_name.unwrap_or_default().to_ascii_lowercase();
    let model = model_name.unwrap_or_default().to_ascii_lowercase();

    // Provider identity alone is not evidence of reasoning support. In
    // particular, the platform catalog also contains realtime/audio/image
    // models and legacy GPT chat models. Do not invent effort variants for
    // those, including when they are exposed through a gateway.
    let base = model.rsplit('/').next().unwrap_or(&model);
    if base.starts_with("gpt-realtime")
        || base.starts_with("gpt-audio")
        || base.starts_with("gpt-image")
        || base.starts_with("gpt-4")
        || base.starts_with("gpt-3")
        || base.starts_with("chatgpt-4o")
        || base.starts_with("text-embedding-")
        || base.starts_with("whisper-")
        || base.starts_with("tts-")
        || base.starts_with("dall-e-")
        || base.starts_with("omni-moderation-")
        || base.starts_with("text-moderation-")
    {
        return Vec::new();
    }

    if provider.contains("openrouter") || model.starts_with("openrouter:") {
        return OPENROUTER_SELECTABLE_EFFORTS.to_vec();
    }

    let muse_model = model.rsplit(':').next().unwrap_or(&model);
    if muse_model.starts_with("muse-spark-") {
        return meta_muse_efforts(muse_model).to_vec();
    }

    if provider.contains("deepseek") || model.contains("deepseek") {
        return DEEPSEEK_SELECTABLE_EFFORTS.to_vec();
    }

    if provider.contains("z.ai") || provider == "zai" || model.starts_with("glm-") {
        return OPENAI_SELECTABLE_EFFORTS.to_vec();
    }

    let is_openai_model = model.starts_with("gpt-")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
        || model.starts_with("o5");
    if provider.contains("openai-compatible") {
        return if is_openai_model {
            OPENAI_SELECTABLE_EFFORTS.to_vec()
        } else {
            Vec::new()
        };
    }

    let is_anthropic = provider.contains("anthropic")
        || provider.contains("claude")
        || model.starts_with("claude-");
    if is_anthropic {
        let caps = crate::anthropic_reasoning_caps(&model);
        if !caps.supports_reasoning_effort() {
            return Vec::new();
        }
        let mut efforts = vec!["none", "low", "medium", "high"];
        if caps.xhigh_effort {
            efforts.push("xhigh");
        }
        if caps.max_effort {
            efforts.push("max");
        }
        efforts.extend(["swarm", "swarm-deep"]);
        return efforts;
    }

    let is_openai = provider.contains("openai") || provider.contains("codex") || is_openai_model;
    if is_openai {
        return OPENAI_SELECTABLE_EFFORTS.to_vec();
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_remote_picker_matches_model_specific_meta_efforts() {
        for provider in [
            "meta-muse",
            "muse",
            "Meta Model API",
            "openai-compatible:meta-muse",
            "Jcode",
        ] {
            for model in [
                "muse-spark-1.3",
                "muse-spark-1.3-contributor",
                "muse-spark-1.2",
                "muse-spark-1.2-contributor",
                "muse-spark-1.1",
            ] {
                let mut expected = vec!["minimal", "low", "medium", "high", "xhigh"];
                if model == "muse-spark-1.3" {
                    expected.push("max");
                }
                expected.extend(["swarm", "swarm-deep"]);
                assert_eq!(
                    inferred_reasoning_efforts(Some(provider), Some(model)),
                    expected,
                    "{provider}/{model}"
                );
                assert_eq!(
                    inferred_reasoning_efforts(Some(provider), Some(&format!("meta-muse:{model}"))),
                    expected
                );
            }
        }
        assert_eq!(
            inferred_reasoning_efforts(Some("openrouter"), Some("meta/muse-spark-1.3")),
            OPENROUTER_SELECTABLE_EFFORTS
        );
        assert!(meta_muse_efforts("muse-image").is_empty());
    }

    #[test]
    fn non_reasoning_models_do_not_inherit_provider_effort_ladders() {
        for provider in ["openai-api-key", "openrouter", "openai-compatible:custom"] {
            for model in [
                "gpt-realtime-translate",
                "gpt-audio",
                "gpt-image-1",
                "gpt-4.1",
                "gpt-4o-audio-preview",
                "gpt-3.5-turbo",
                "openai/gpt-4o",
                "text-embedding-3-large",
                "whisper-1",
                "tts-1",
                "dall-e-3",
                "omni-moderation-latest",
            ] {
                assert!(
                    inferred_reasoning_efforts(Some(provider), Some(model)).is_empty(),
                    "{provider}/{model} must not advertise inferred effort levels"
                );
            }
        }
    }

    #[test]
    fn provider_ladders_preserve_distinct_max_semantics() {
        assert_eq!(
            inferred_reasoning_efforts(Some("openai"), Some("gpt-5.4")),
            OPENAI_SELECTABLE_EFFORTS
        );
        assert!(OPENAI_SELECTABLE_EFFORTS.contains(&"max"));
        assert!(OPENAI_SELECTABLE_EFFORTS.contains(&"minimal"));
        assert!(OPENROUTER_SELECTABLE_EFFORTS.contains(&"minimal"));
        assert!(!OPENROUTER_SELECTABLE_EFFORTS.contains(&"max"));
        assert!(DEEPSEEK_SELECTABLE_EFFORTS.contains(&"max"));
        assert_eq!(
            inferred_reasoning_efforts(Some("openai-compatible:custom"), Some("gpt-5.6")),
            OPENAI_SELECTABLE_EFFORTS,
            "direct OpenAI-compatible runtimes use the OpenAI reasoning_effort vocabulary"
        );
    }

    #[test]
    fn zai_and_glm_identities_expose_openai_efforts() {
        assert_eq!(
            inferred_reasoning_efforts(Some("Z.AI"), Some("glm-5.3")),
            OPENAI_SELECTABLE_EFFORTS
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("openai-compatible:zai"), Some("glm-5.3-flash")),
            OPENAI_SELECTABLE_EFFORTS
        );
    }

    #[test]
    fn anthropic_ladder_comes_from_model_capabilities() {
        assert_eq!(
            inferred_reasoning_efforts(Some("anthropic"), Some("claude-sonnet-4-6")),
            vec![
                "none",
                "low",
                "medium",
                "high",
                "max",
                "swarm",
                "swarm-deep"
            ]
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("anthropic"), Some("claude-opus-4-7")),
            vec![
                "none",
                "low",
                "medium",
                "high",
                "xhigh",
                "max",
                "swarm",
                "swarm-deep"
            ]
        );
    }
}
