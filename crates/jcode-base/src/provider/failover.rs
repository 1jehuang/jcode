use super::registry::ProviderRegistry;
use super::*;
use jcode_provider_core::{FailoverDecision, ProviderFailoverPrompt};

impl MultiProvider {
    pub(super) fn provider_is_configured(&self, provider: ActiveProvider) -> bool {
        self.reconcile_auth_if_provider_missing(provider)
    }

    pub(super) fn provider_precheck_unavailable_reason(
        &self,
        provider: ActiveProvider,
    ) -> Option<String> {
        match provider {
            ActiveProvider::Claude
                if self.provider_uses_oauth_accounts(provider)
                    && self.is_claude_usage_exhausted() =>
            {
                Some("OAuth usage exhausted".to_string())
            }
            _ => None,
        }
    }

    pub(super) fn build_failover_prompt(
        &self,
        from: ActiveProvider,
        to: ActiveProvider,
        reason: String,
        estimated_input_chars: usize,
        estimated_input_tokens: usize,
    ) -> ProviderFailoverPrompt {
        ProviderFailoverPrompt {
            from_provider: Self::provider_key(from).to_string(),
            from_label: Self::provider_label(from).to_string(),
            to_provider: Self::provider_key(to).to_string(),
            to_label: Self::provider_label(to).to_string(),
            target_route: None,
            reason,
            estimated_input_chars,
            estimated_input_tokens,
        }
    }

    pub(super) fn fallback_sequence(active: ActiveProvider) -> Vec<ActiveProvider> {
        jcode_provider_core::fallback_sequence(active)
    }

    pub(super) fn summarize_error(err: &anyhow::Error) -> String {
        err.to_string()
            .lines()
            .next()
            .unwrap_or("unknown error")
            .trim()
            .to_string()
    }

    pub(super) fn classify_failover_error(err: &anyhow::Error) -> FailoverDecision {
        jcode_provider_core::classify_failover_error_message(&err.to_string())
    }

    pub(super) fn additional_no_provider_guidance(&self) -> Vec<String> {
        [ActiveProvider::Claude, ActiveProvider::OpenAI]
            .into_iter()
            .filter_map(crate::provider::account_failover::account_switch_guidance)
            .collect()
    }

    /// The label of the direct OpenAI-compatible profile currently behind the
    /// OpenRouter slot, or `None` when the active provider is anything other
    /// than that slot or the slot is backed by the public aggregator.
    ///
    /// The slot multiplexes real OpenRouter, the jcode subscription runtime and
    /// every direct OpenAI-compatible profile, so the public `OpenRouter` label
    /// alone cannot say which of them actually served the request.
    ///
    /// Resolved from the registry slot rather than from
    /// `active_openrouter_execution_provider().runtime_display_name()` (the
    /// approach used for provider-activity keys) for two reasons: the notes are
    /// also produced on the "slot not configured" path, where no runtime is
    /// installed to ask, and the subscription runtime shares this slot but is not
    /// a profile, so naming it as one would repeat the mistake being fixed. The
    /// registry slot is set when a profile is selected and cleared whenever the
    /// slot is handed back to the aggregator or the subscription runtime.
    fn direct_compat_profile_label(&self) -> Option<String> {
        if self.active_provider() != ActiveProvider::OpenRouter {
            return None;
        }
        let profile_id = ProviderRegistry::new(self).active_compatible_profile_id()?;
        Some(
            crate::provider_catalog::openai_compatible_profile_by_id(&profile_id)
                .map(|profile| profile.display_name.to_string())
                .unwrap_or(profile_id),
        )
    }

    /// Label to show the user for a failover note about `provider`.
    ///
    /// Reports the profile that really served the request instead of the slot it
    /// came through. A dead profile described as "OpenRouter" sends users looking
    /// for an aggregator problem they do not have.
    pub(super) fn failover_note_label(&self, provider: ActiveProvider) -> String {
        if provider != ActiveProvider::OpenRouter {
            return Self::provider_label(provider).to_string();
        }
        self.direct_compat_profile_label()
            .unwrap_or_else(|| Self::provider_label(provider).to_string())
    }

    pub(super) fn no_provider_available_error(&self, notes: &[String]) -> anyhow::Error {
        let compat_profile = self.direct_compat_profile_label();
        let mut msg = match &compat_profile {
            // A profile failure is not an Anthropic/OpenAI/Copilot story: the
            // failover order never visits another OpenAI-compatible profile, so
            // name the profile that failed and say how to move off it.
            Some(label) => format!(
                "No usable provider right now: {label} failed. OpenAI-compatible profiles are not part of the cross-provider failover order, so no other provider was tried."
            ),
            None => "No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable.".to_string(),
        };
        if !notes.is_empty() {
            msg.push_str(" Details: ");
            msg.push_str(&notes.join(" | "));
        }
        let extra_guidance = self.additional_no_provider_guidance();
        if !extra_guidance.is_empty() {
            msg.push(' ');
            msg.push_str(&extra_guidance.join(" "));
        }
        if compat_profile.is_some() {
            msg.push_str(" Switch to another provider or model with `/model`.");
        }
        msg.push_str(" Use `/usage` to check limits and `/login <provider>` to re-authenticate.");
        anyhow::anyhow!(msg)
    }
}
