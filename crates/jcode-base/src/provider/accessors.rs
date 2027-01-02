use super::*;

impl MultiProvider {
    /// Bind one route for reverse inference. The session owns this runtime,
    /// not the catalog or a router that can fail over onto another account.
    pub fn bind_worker_route(
        &self,
        choice: &RouteSelection,
        onboarding: bool,
    ) -> Result<Arc<dyn Provider>> {
        let fork = self.fork_runtimes();
        match &choice.runtime_key {
            // A model name alone is ambiguous across Gemini, Antigravity,
            // custom profiles and the OpenRouter aggregator.
            RuntimeKey::Gemini | RuntimeKey::CodeAssistOAuth => {
                fork.set_model_on_provider(ActiveProvider::Gemini, &choice.model)?;
            }
            RuntimeKey::OpenRouter => {
                let runtime = match fork.openrouter_provider() {
                    // Direct transports can share a historical method with
                    // the aggregator. Keep their endpoint and opaque ID.
                    Some(p)
                        if p.direct_openai_compatible_route_parts()
                            .is_some_and(|(_, method, _)| method == choice.api_method) =>
                    {
                        p.set_model(&choice.model)?;
                        return Ok(p);
                    }
                    Some(p) if p.supports_provider_routing_features() => p,
                    _ => external::instantiate_openrouter_runtime(
                        external::OpenRouterRuntimeSpec::OpenRouterApiKey,
                    )?,
                };
                runtime.set_model(&choice.routed_model_spec())?;
                return Ok(runtime);
            }
            RuntimeKey::OpenAiCompatible { profile_id: None } => {
                let runtime = fork
                    .openrouter_provider()
                    .filter(|p| {
                        !p.supports_provider_routing_features()
                            && p.direct_openai_compatible_route_parts()
                                .is_none_or(|(_, method, _)| method == choice.api_method)
                    })
                    .context("No configured local endpoint for this model")?;
                runtime.set_model(&choice.model)?;
                return Ok(runtime);
            }
            _ if onboarding => fork.set_onboarding_route(choice)?,
            _ => fork.set_route_selection(choice)?,
        }
        // An Anthropic-compatible named profile is a private endpoint, not
        // the native Claude credential selected by a model name heuristic.
        let named_anthropic = matches!(
            &choice.runtime_key,
            RuntimeKey::OpenAiCompatible { profile_id: Some(id) }
                if crate::config::config().providers.get(id).is_some_and(|p|
                    matches!(p.provider_type, crate::config::NamedProviderType::AnthropicCompatible))
        );
        anyhow::ensure!(
            !matches!(
                fork.active_provider(),
                ActiveProvider::OpenAI | ActiveProvider::Claude
            ) || (fork.active_provider() == ActiveProvider::Claude && named_anthropic),
            "A native account cannot be substituted for a desktop route"
        );
        fork.active_execution_provider()
            .context("The selected desktop provider is unavailable")
    }

    /// Resolve the concrete runtime, including a named profile occupying the
    /// OpenRouter slot, so media checks and prewarming use the same route.
    pub(super) fn active_execution_provider(&self) -> Option<Arc<dyn Provider>> {
        match self.active_provider() {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            ActiveProvider::Copilot => self.copilot_provider(),
            ActiveProvider::Antigravity => self.antigravity_provider(),
            ActiveProvider::Gemini => self.gemini_provider(),
            ActiveProvider::Cursor => self.cursor_provider(),
            ActiveProvider::Bedrock => self.bedrock_provider().map(|p| p as Arc<dyn Provider>),
            ActiveProvider::OpenRouter => self.active_openrouter_execution_provider(),
        }
    }

    pub(super) fn anthropic_provider(&self) -> Option<Arc<dyn Provider>> {
        self.anthropic
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn openai_provider(&self) -> Option<Arc<dyn Provider>> {
        self.openai
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn antigravity_provider(&self) -> Option<Arc<dyn Provider>> {
        self.antigravity
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn gemini_provider(&self) -> Option<Arc<dyn Provider>> {
        self.gemini
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn copilot_provider(&self) -> Option<Arc<dyn Provider>> {
        self.copilot_api
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn cursor_provider(&self) -> Option<Arc<dyn Provider>> {
        self.cursor
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn bedrock_provider(&self) -> Option<Arc<bedrock::BedrockProvider>> {
        self.bedrock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn openrouter_provider(&self) -> Option<Arc<dyn Provider>> {
        ProviderRegistry::new(self).real_openrouter()
    }

    pub(super) fn active_openrouter_execution_provider(&self) -> Option<Arc<dyn Provider>> {
        ProviderRegistry::new(self).active_openrouter_execution()
    }

    /// The key runtime image-input capability records (rejections *and*
    /// lookups) use for `provider`'s active runtime.
    ///
    /// Providers other than OpenRouter have one runtime per slot, so the
    /// stable slot key identifies them. The OpenRouter slot multiplexes
    /// several distinct endpoints (real OpenRouter, named OpenAI-compatible
    /// profiles, direct endpoints) behind one `name()`, and two of those
    /// endpoints can serve the same model name with *different* image
    /// capabilities, so the record/lookup key must be the concrete runtime's
    /// [`Provider::capability_scope`] (profile id or endpoint base) instead
    /// of the bare slot key. Falls back to the slot key when no runtime is
    /// installed or the runtime offers no scope.
    pub(super) fn capability_key_for(&self, provider: ActiveProvider) -> String {
        if provider == ActiveProvider::OpenRouter
            && let Some(scope) = self
                .active_openrouter_execution_provider()
                .and_then(|runtime| runtime.capability_scope())
        {
            return scope;
        }
        Self::provider_key(provider).to_string()
    }

    /// The model string the runtime for `provider` is currently serving, used
    /// to scope image-input rejection records to the same (key, model) pair
    /// the lookup side checks. Empty when no runtime is installed; the
    /// recording is then skipped harmlessly.
    pub(super) fn provider_model_for(&self, provider: ActiveProvider) -> String {
        let runtime: Option<Arc<dyn Provider>> = match provider {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            ActiveProvider::Copilot => self.copilot_provider(),
            ActiveProvider::Antigravity => self.antigravity_provider(),
            ActiveProvider::Gemini => self.gemini_provider(),
            ActiveProvider::Cursor => self.cursor_provider(),
            ActiveProvider::Bedrock => self
                .bedrock_provider()
                .map(|runtime| runtime as Arc<dyn Provider>),
            ActiveProvider::OpenRouter => self.active_openrouter_execution_provider(),
        };
        match runtime {
            Some(runtime) => runtime.model(),
            None => String::new(),
        }
    }

    pub(super) fn clear_active_openai_compatible_profile(&self) {
        ProviderRegistry::new(self).clear_active_compatible_profile();
    }

    pub(super) fn has_claude_runtime(&self) -> bool {
        self.anthropic_provider().is_some()
    }

    pub(super) fn provider_slot_available(&self, provider: ActiveProvider) -> bool {
        match provider {
            ActiveProvider::Claude => self.has_claude_runtime(),
            ActiveProvider::OpenAI => self.openai_provider().is_some(),
            ActiveProvider::Copilot => self.copilot_provider().is_some(),
            ActiveProvider::Antigravity => self.antigravity_provider().is_some(),
            ActiveProvider::Gemini => self.gemini_provider().is_some(),
            ActiveProvider::Cursor => self.cursor_provider().is_some(),
            ActiveProvider::Bedrock => self.bedrock_provider().is_some(),
            // The OpenRouter slot executes through the *active* runtime: a
            // direct OpenAI-compatible profile when one is active, else real
            // OpenRouter. Checking only the real slot here made dispatch treat
            // an active compat profile (e.g. minimax) as "not configured"
            // whenever no OPENROUTER_API_KEY existed, and the failover loop
            // then silently rerouted the request to another provider such as
            // OpenAI (issue #358).
            ActiveProvider::OpenRouter => self.active_openrouter_execution_provider().is_some(),
        }
    }

    pub(super) fn reconcile_auth_if_provider_missing(&self, provider: ActiveProvider) -> bool {
        if self.provider_slot_available(provider) {
            return true;
        }

        crate::logging::info(&format!(
            "Provider {} missing at use site; reconciling auth from disk",
            Self::provider_label(provider)
        ));
        Provider::on_auth_changed(self);
        self.provider_slot_available(provider)
    }
}
