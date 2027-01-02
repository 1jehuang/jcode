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
    pub(super) fn model_key_is_deepseek_family(model_key: &str) -> bool {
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
    pub(super) fn model_key_is_openai_reasoning_family(model_key: &str) -> bool {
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
