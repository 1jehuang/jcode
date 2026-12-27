use super::OpenRouterProvider;

impl OpenRouterProvider {
    pub(super) fn profile_supports_reasoning_effort(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("deepseek"))
    }

    pub(super) fn profile_supports_openai_reasoning_effort(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("zai"))
    }

    /// DeepSeek-family models accept the DeepSeek-style top-level
    /// `reasoning_effort` request field regardless of which OpenAI-compatible
    /// gateway serves them (issue #352: profiles like opencode-go serve
    /// DeepSeek V4 but were rejected by the profile-id-only check).
    pub(super) fn model_is_deepseek_family(model: &str) -> bool {
        model.trim().to_ascii_lowercase().contains("deepseek")
    }

    /// Does this runtime accept the DeepSeek-style `reasoning_effort` field?
    /// Priority: explicit named-profile config override, then the dedicated
    /// deepseek profile, then the active model family for direct compat
    /// endpoints (never for real OpenRouter, which uses unified reasoning).
    pub(crate) fn supports_deepseek_reasoning_effort(&self) -> bool {
        if self.model_reasoning_support() == Some(false) {
            return false;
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
            && Self::model_is_deepseek_family(&self.model_snapshot())
    }

    /// GPT-family reasoning models (gpt-5.x, codex variants, o-series) accept
    /// the standard OpenAI `reasoning_effort` request field on any
    /// OpenAI-compatible gateway that proxies them (e.g. OpenCode Zen serving
    /// `gpt-5.3-codex-spark`). Real OpenRouter uses unified reasoning instead.
    pub(super) fn model_is_openai_reasoning_family(model: &str) -> bool {
        let model = model.trim().to_ascii_lowercase();
        model.starts_with("gpt-5")
            || model == "gpt-6.1-sol"
            || model.contains("codex")
            || model.starts_with("o1")
            || model.starts_with("o3")
            || model.starts_with("o4")
            || model.starts_with("o5")
    }

    /// Does this runtime accept the OpenAI-style `reasoning_effort` field for
    /// the active model? Only for direct compat endpoints serving GPT-family
    /// reasoning models, and only when no explicit config override or
    /// DeepSeek-style support already applies.
    pub(crate) fn supports_openai_reasoning_effort(&self) -> bool {
        if let Some(explicit) = self.model_reasoning_support() {
            return explicit;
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
            && Self::model_is_openai_reasoning_family(&self.model_snapshot())
    }

    pub(super) fn profile_supports_unified_reasoning(
        profile_id: Option<&str>,
        send_openrouter_headers: bool,
    ) -> bool {
        // Real OpenRouter uses unified reasoning. The runtime may carry either
        // no profile id or the "openrouter" doctor-profile id (assigned when
        // the default api base matches the OpenRouter OpenAI-compat profile),
        // so both must qualify (issue: effort rejected on plain OpenRouter).
        (send_openrouter_headers
            && profile_id.is_none_or(|id| id.eq_ignore_ascii_case("openrouter")))
            || profile_id.is_some_and(|id| id.eq_ignore_ascii_case("conifer"))
    }
}
