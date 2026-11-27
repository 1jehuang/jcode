//! Read-only reasoning metadata for the two-step model picker. This must not
//! instantiate a provider, change credentials, or refresh a remote catalog.

use super::*;
use jcode_provider_core::{
    DEEPSEEK_SELECTABLE_EFFORTS, OPENAI_SELECTABLE_EFFORTS, OPENROUTER_SELECTABLE_EFFORTS,
    RouteReasoningOptions,
};

impl MultiProvider {
    pub(super) fn picker_reasoning_options(&self, route: &RouteSelection) -> RouteReasoningOptions {
        use ModelRouteApiMethod as Method;
        let config = crate::config::config();
        let native_openai_default = config.provider.openai_reasoning_effort.as_deref();
        let model = jcode_provider_core::model_id::canonical(&route.model);
        match ModelRouteApiMethod::parse(&route.api_method) {
            Method::ClaudeOAuth | Method::AnthropicApiKey => RouteReasoningOptions::new(
                jcode_provider_core::inferred_reasoning_efforts(Some("anthropic"), Some(&model)),
                config.provider.anthropic_reasoning_effort.as_deref(),
            ),
            Method::OpenAIOAuth | Method::OpenAIApiKey => {
                let levels = models::cached_openai_reasoning_efforts_for_route(route);
                RouteReasoningOptions::new(levels.iter().map(String::as_str), native_openai_default)
            }
            Method::Copilot => self.copilot_provider().map_or_else(
                RouteReasoningOptions::default,
                |provider| provider.route_reasoning_options(route),
            ),
            Method::OpenRouter => {
                let model = crate::provider::openrouter_catalog_model_id(&route.model);
                if model.as_deref().is_some_and(|model| {
                    openrouter::catalog_route_supports_reasoning(model, &route.provider_label)
                }) {
                    RouteReasoningOptions::new(
                        OPENROUTER_SELECTABLE_EFFORTS.iter().copied(),
                        native_openai_default,
                    )
                } else {
                    RouteReasoningOptions::default()
                }
            }
            Method::OpenAiCompatible { profile_id } => {
                let profile_id = profile_id.as_deref().unwrap_or(&route.provider_label);
                let named = config.providers.get(profile_id);
                let declaration = named.and_then(|profile| {
                    profile.models.iter().find(|m| m.id.eq_ignore_ascii_case(&route.model))
                });
                let (model_support, profile_support) = (
                    declaration.and_then(|m| m.reasoning),
                    named.and_then(|p| p.supports_reasoning_effort),
                );
                let builtin_deepseek = profile_id.eq_ignore_ascii_case("deepseek");
                let builtin_openai = matches!(profile_id, "zai" | "azure");
                let allow_heuristics = !named.is_some_and(|p| p.disable_reasoning_heuristics);
                // Keep the transport's precedence, including the different
                // vocabularies for model- and profile-level declarations.
                let deepseek = model_support != Some(false)
                    && profile_support.unwrap_or(builtin_deepseek || (allow_heuristics && model.contains("deepseek")));
                let openai = model_support.unwrap_or(profile_support != Some(false) && builtin_openai);
                let levels = if deepseek {
                    DEEPSEEK_SELECTABLE_EFFORTS
                } else if openai {
                    OPENAI_SELECTABLE_EFFORTS
                } else {
                    &[]
                };
                let recommended = declaration.and_then(|m| m.reasoning_effort.as_deref()).or(native_openai_default);
                RouteReasoningOptions::new(levels.iter().copied(), recommended)
            }
            _ => RouteReasoningOptions::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route_selection(model: &str, provider: &str, api_method: &str) -> RouteSelection {
        RouteSelection::from_model_route(&ModelRoute {
            model: model.to_string(),
            provider: provider.to_string(),
            api_method: api_method.to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        })
    }

    #[test]
    fn picker_reasoning_options_respects_model_and_route_capabilities() {
        let provider = MultiProvider::from_auth_status(auth::AuthStatus::default());

        // Anthropic: model-specific capabilities, never exposing swarm sentinel.
        let opus47 = provider.picker_reasoning_options(&route_selection(
            "claude-opus-4-7",
            "Anthropic",
            "claude-oauth",
        ));
        assert!(opus47.levels.contains(&"xhigh".to_string()));
        assert!(opus47.levels.contains(&"max".to_string()));
        assert!(!opus47.levels.contains(&"swarm".to_string()));

        let sonnet46 = provider.picker_reasoning_options(&route_selection(
            "claude-sonnet-4-6",
            "Anthropic",
            "claude-oauth",
        ));
        assert!(!sonnet46.levels.contains(&"xhigh".to_string()));
        assert!(sonnet46.levels.contains(&"max".to_string()));

        let haiku45 = provider.picker_reasoning_options(&route_selection(
            "claude-haiku-4-5",
            "Anthropic",
            "claude-oauth",
        ));
        assert!(haiku45.levels.is_empty());

        // OpenAI API-only Pro models have fixed exact ladders.
        let gpt5_pro = provider.picker_reasoning_options(&route_selection(
            "gpt-5-pro",
            "OpenAI",
            "openai-api-key",
        ));
        assert_eq!(gpt5_pro.levels, ["high"]);

        let gpt56_pro = provider.picker_reasoning_options(&route_selection(
            "gpt-5.6-pro",
            "OpenAI",
            "openai-api-key",
        ));
        assert_eq!(gpt56_pro.levels, ["medium", "high", "xhigh"]);

        // OpenAI-compatible built-ins keep distinct vocabularies.
        let deepseek = provider.picker_reasoning_options(&route_selection(
            "deepseek-reasoner",
            "DeepSeek",
            "openai-compatible:deepseek",
        ));
        assert_eq!(deepseek.levels, ["none", "low", "medium", "high", "max"]);

        let zai = provider.picker_reasoning_options(&route_selection(
            "glm-5",
            "Z.AI",
            "openai-compatible:zai",
        ));
        assert_eq!(
            zai.levels,
            ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        );

        // Unsupported routes do not invent effort levels.
        for method in ["bedrock", "cursor", "grok-build", "current", "remote-catalog"] {
            let opts = provider.picker_reasoning_options(&route_selection(
                "claude-opus-4-7",
                "Test",
                method,
            ));
            assert!(
                opts.levels.is_empty(),
                "{method} should not invent effort levels"
            );
        }
    }
}
