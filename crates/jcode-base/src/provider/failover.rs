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
        // Preserve the top-level provider classification, except that a stop
        // anywhere in its source chain precludes a fresh request or reset.
        if jcode_provider_core::recovery::turn_stop(&format!("{err:#}")).is_some() {
            return FailoverDecision::None;
        }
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
    /// than that slot or the slot is backed by the public aggregator or the
    /// jcode subscription runtime.
    ///
    /// The slot multiplexes real OpenRouter, the jcode subscription runtime and
    /// every direct OpenAI-compatible profile, so the public `OpenRouter` label
    /// alone cannot say which of them actually served the request.
    ///
    /// The registry slot is set whenever a profile is selected at runtime and
    /// cleared whenever the slot is handed back to the aggregator or the
    /// subscription runtime, so it is the cheapest identity to ask first.
    ///
    /// It stays empty for a profile chosen at startup (`default_provider =
    /// "deepseek"`, or a named `[providers.<name>]` block): startup applies the
    /// profile environment and installs the runtime directly in the slot, and
    /// no `set_model` call fills the registry slot afterwards. Asking only the
    /// registry therefore left those setups reported as `OpenRouter`. For them
    /// the runtime's own display name is the identity, minus the two non-profile
    /// runtimes that share the slot: the public aggregator and the jcode
    /// subscription. Naming either as a direct endpoint would repeat the
    /// mistake this label exists to fix.
    fn direct_compat_profile_label(&self) -> Option<String> {
        if self.active_provider() != ActiveProvider::OpenRouter {
            return None;
        }
        let registry = ProviderRegistry::new(self);
        if let Some(profile_id) = registry.active_compatible_profile_id() {
            return Some(
                crate::provider_catalog::openai_compatible_profile_by_id(&profile_id)
                    .map(|profile| profile.display_name.to_string())
                    .unwrap_or(profile_id),
            );
        }
        let execution = registry.active_openrouter_execution()?;
        let label = execution.runtime_display_name();
        (label != Self::provider_label(ActiveProvider::OpenRouter)
            && label != crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME)
            .then_some(label)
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
            // failover order never visits another OpenAI-compatible endpoint, so
            // name the endpoint that failed and say how to move off it.
            Some(label) => format!(
                "No usable provider right now: {label} failed. Automatic failover never switches between OpenAI-compatible endpoints, so nothing else was tried."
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
