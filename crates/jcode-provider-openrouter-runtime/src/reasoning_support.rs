use super::OpenRouterProvider;

impl OpenRouterProvider {
    pub(super) fn profile_supports_reasoning_effort(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("deepseek"))
    }

    pub(super) fn profile_supports_openai_reasoning_effort(profile_id: Option<&str>) -> bool {
        matches!(profile_id, Some(id) if id.eq_ignore_ascii_case("zai"))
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
