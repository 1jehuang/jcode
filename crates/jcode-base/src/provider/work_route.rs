use super::*;

impl MultiProvider {
    pub(super) fn isolated_work_router(&self) -> Self {
        let fork = |provider: Option<Arc<dyn Provider>>| {
            RwLock::new(provider.map(|runtime| runtime.fork_for_work_mode()))
        };
        let profiles = self
            .openai_compatible_profiles
            .read()
            .unwrap_or_else(|p| p.into_inner());
        Self {
            anthropic: fork(self.anthropic_provider()),
            openai: fork(self.openai_provider()),
            copilot_api: fork(self.copilot_provider()),
            antigravity: fork(self.antigravity_provider()),
            gemini: fork(self.gemini_provider()),
            cursor: fork(self.cursor_provider()),
            bedrock: RwLock::new(
                self.bedrock_provider()
                    .map(|_| Arc::new(new_bedrock_provider())),
            ),
            openrouter: fork(self.openrouter_provider()),
            openai_compatible_profiles: RwLock::new(
                profiles
                    .iter()
                    .map(|(id, runtime)| (id.clone(), runtime.fork_for_work_mode()))
                    .collect(),
            ),
            active_openai_compatible_profile: RwLock::new(
                self.active_openai_compatible_profile
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            ),
            session_id: RwLock::new(None),
            active: RwLock::new(self.active_provider()),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: self.initial_provider,
            catalog_scope: next_catalog_scope(),
            routes_memo: Mutex::new(None),
            post_auth_refreshes_pending: Arc::default(),
        }
    }

    pub(super) fn set_pinned_work_route(&self, selection: &RouteSelection) -> Result<()> {
        let model = selection.model.trim();
        anyhow::ensure!(!model.is_empty(), "Pinned route requires a model");
        let (active, runtime, credential_mode) = match &selection.runtime_key {
            RuntimeKey::ClaudeOAuth => (
                ActiveProvider::Claude,
                self.anthropic_provider(),
                Some(CredentialMode::OAuth),
            ),
            RuntimeKey::AnthropicApiKey => (
                ActiveProvider::Claude,
                self.anthropic_provider(),
                Some(CredentialMode::ApiKey),
            ),
            RuntimeKey::OpenAIOAuth => (
                ActiveProvider::OpenAI,
                self.openai_provider(),
                Some(CredentialMode::OAuth),
            ),
            RuntimeKey::OpenAIApiKey => (
                ActiveProvider::OpenAI,
                self.openai_provider(),
                Some(CredentialMode::ApiKey),
            ),
            RuntimeKey::Copilot => (ActiveProvider::Copilot, self.copilot_provider(), None),
            RuntimeKey::Antigravity => (
                ActiveProvider::Antigravity,
                self.antigravity_provider(),
                None,
            ),
            RuntimeKey::CodeAssistOAuth => (ActiveProvider::Gemini, self.gemini_provider(), None),
            RuntimeKey::Cursor => (ActiveProvider::Cursor, self.cursor_provider(), None),
            RuntimeKey::Bedrock => (
                ActiveProvider::Bedrock,
                self.bedrock_provider().map(|p| p as Arc<dyn Provider>),
                None,
            ),
            RuntimeKey::GrokBuild => return self.set_model(&selection.routed_model_spec()),
            RuntimeKey::OpenRouter => {
                let runtime = self
                    .openrouter_provider()
                    .filter(|p| p.supports_provider_routing_features())
                    .map(Ok)
                    .unwrap_or_else(|| {
                        external::instantiate_openrouter_runtime(
                            external::OpenRouterRuntimeSpec::OpenRouterApiKey,
                        )
                    })?;
                runtime.set_model(&selection.routed_model_spec())?;
                anyhow::ensure!(
                    runtime.explicit_provider_pin_for_current_model().is_some(),
                    "Pinned OpenRouter route requires an exact upstream provider"
                );
                *self.openrouter.write().unwrap_or_else(|p| p.into_inner()) = Some(runtime);
                self.clear_active_openai_compatible_profile();
                self.set_active_provider(ActiveProvider::OpenRouter);
                return Ok(());
            }
            RuntimeKey::JcodeSubscription => {
                // Do not activate the subscription through process-wide env.
                models::ensure_model_allowed_for_subscription(model)?;
                let runtime = self.openrouter_provider().filter(|p| {
                    p.direct_openai_compatible_route_parts()
                        .is_some_and(|(_, method, _)| method == "jcode-subscription")
                });
                self.clear_active_openai_compatible_profile();
                (ActiveProvider::OpenRouter, runtime, None)
            }
            RuntimeKey::OpenAiCompatible {
                profile_id: Some(id),
            } => {
                if let Some(runtime) = self.active_openrouter_execution_provider().filter(|p| {
                    p.direct_openai_compatible_route_parts()
                        .is_some_and(|(_, method, _)| method == selection.api_method)
                }) {
                    runtime.set_model(model)?;
                    self.set_active_provider(ActiveProvider::OpenRouter);
                    return Ok(());
                }
                if let Some(profile) = crate::provider_catalog::openai_compatible_profile_by_id(id)
                {
                    return self.set_model_on_openai_compatible_profile(profile, model);
                }
                if crate::config::config().providers.get(id).is_some_and(|p| {
                    !matches!(
                        p.provider_type,
                        crate::config::NamedProviderType::AnthropicCompatible
                    )
                }) {
                    return self.set_model_on_named_provider_profile(id, model);
                }
                anyhow::bail!("Cannot bind exact compatible endpoint '{id}' for pinned completion");
            }
            _ => anyhow::bail!(
                "Route '{}' does not identify a supported exact runtime",
                selection.runtime_key.stable_id()
            ),
        };
        let runtime = runtime.ok_or_else(|| {
            anyhow!(
                "Pinned {} runtime is not configured",
                Self::provider_label(active)
            )
        })?;
        if let Some(mode) = credential_mode {
            let label = if mode == CredentialMode::OAuth {
                Some(
                    selection
                        .account_label()
                        .map(str::to_owned)
                        .or_else(|| runtime.serving_oauth_account_label())
                        .or_else(|| active_account_label_for_provider(active))
                        .ok_or_else(|| anyhow!("Pinned OAuth route requires a saved account"))?,
                )
            } else {
                None
            };
            runtime.set_oauth_account(label.as_deref())?;
            runtime.set_credential_mode(mode)?;
        }
        runtime.set_model(&model_name_for_provider(active, model))?;
        if let Some(mode) = credential_mode {
            anyhow::ensure!(
                runtime.credential_mode() == mode,
                "Pinned model changed its credential mode"
            );
        }
        self.set_active_provider(active);
        self.validate_pinned_account(active)
    }

    pub(super) fn validate_pinned_account(&self, active: ActiveProvider) -> Result<()> {
        let Some(kind) = account_failover::multi_account_provider_kind(active) else {
            return Ok(());
        };
        match self.credential_mode() {
            CredentialMode::ApiKey => return Ok(()),
            CredentialMode::Auto => {
                anyhow::bail!("Pinned completion requires an explicit credential mode")
            }
            CredentialMode::OAuth => {}
        }
        let label = self
            .selected_account_for_provider(active)
            .ok_or_else(|| anyhow!("Pinned OAuth route requires a saved account"))?;
        let exists = match active {
            ActiveProvider::OpenAI => auth::codex::list_accounts()?
                .iter()
                .any(|a| a.label == label),
            ActiveProvider::Claude => auth::claude::list_accounts()?
                .iter()
                .any(|a| a.label == label),
            _ => false,
        };
        anyhow::ensure!(exists, "Pinned account '{label}' no longer exists");
        anyhow::ensure!(
            !crate::usage::account_known_exhausted(kind, &label),
            "Pinned account '{label}' has exhausted its OAuth usage"
        );
        if let Some(reason) = models::provider_unavailability_detail_for_account_label(
            Self::provider_key(active),
            Some(&label),
        ) {
            anyhow::bail!("Pinned account '{label}' is unavailable: {reason}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Stub {
        model: RwLock<String>,
        calls: Arc<AtomicUsize>,
        fail: bool,
    }

    #[async_trait]
    impl Provider for Stub {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<EventStream> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                anyhow::bail!("HTTP 429: quota exhausted");
            }
            Ok(Box::pin(futures::stream::empty()))
        }

        fn name(&self) -> &str {
            "stub"
        }
        fn model(&self) -> String {
            self.model.read().unwrap().clone()
        }
        fn set_model(&self, model: &str) -> Result<()> {
            *self.model.write().unwrap() = model.to_owned();
            Ok(())
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                model: RwLock::new(self.model()),
                calls: self.calls.clone(),
                fail: self.fail,
            })
        }
    }

    #[tokio::test]
    async fn pinned_work_route_is_isolated_and_never_fails_over() {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let alternate_calls = Arc::new(AtomicUsize::new(0));
        let provider = MultiProvider {
            anthropic: RwLock::new(None),
            openai: RwLock::new(None),
            copilot_api: RwLock::new(Some(Arc::new(Stub {
                model: RwLock::new("parent".into()),
                calls: primary_calls.clone(),
                fail: true,
            }))),
            antigravity: RwLock::new(Some(Arc::new(Stub {
                model: RwLock::new("other".into()),
                calls: alternate_calls.clone(),
                fail: false,
            }))),
            gemini: RwLock::new(None),
            cursor: RwLock::new(None),
            bedrock: RwLock::new(None),
            openrouter: RwLock::new(None),
            openai_compatible_profiles: RwLock::new(HashMap::new()),
            active_openai_compatible_profile: RwLock::new(None),
            session_id: RwLock::new(None),
            active: RwLock::new(ActiveProvider::Copilot),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: None,
            catalog_scope: next_catalog_scope(),
            routes_memo: Mutex::new(None),
            post_auth_refreshes_pending: Arc::default(),
        };
        let worker = provider.fork_for_work_mode();
        jcode_provider_core::with_pinned_route(async {
            worker
                .set_route_selection(&RouteSelection {
                    model: "worker".into(),
                    runtime_key: RuntimeKey::Copilot,
                    api_method: "copilot".into(),
                    provider_label: "Copilot".into(),
                    detail: String::new(),
                })
                .unwrap();
            assert_eq!(worker.model(), "worker");
            assert_eq!(provider.model(), "parent");
            let Err(error) = worker.complete(&[], &[], "", None).await else {
                panic!("pinned call should return its own error")
            };
            assert_eq!(error.to_string(), "HTTP 429: quota exhausted");
            let Err(error) = worker.complete_split(&[], &[], "", "", None).await else {
                panic!("pinned split call should return its own error")
            };
            assert_eq!(error.to_string(), "HTTP 429: quota exhausted");
            assert_eq!(worker.model(), "worker");
        })
        .await;
        assert_eq!(primary_calls.load(Ordering::Relaxed), 2);
        assert_eq!(alternate_calls.load(Ordering::Relaxed), 0);
        assert!(!jcode_provider_core::pinned_route_required());
    }
}
