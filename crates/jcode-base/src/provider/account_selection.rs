use super::*;

impl MultiProvider {
    pub(super) fn selected_account_email(&self) -> Option<String> {
        let runtime = match self.active_provider() {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            ActiveProvider::Copilot => self.copilot_provider(),
            ActiveProvider::Antigravity => self.antigravity_provider(),
            ActiveProvider::Gemini => self.gemini_provider(),
            ActiveProvider::Cursor => self.cursor_provider(),
            ActiveProvider::Bedrock => self.bedrock_provider().map(|p| p as Arc<dyn Provider>),
            ActiveProvider::OpenRouter => self.active_openrouter_execution_provider(),
        }?;
        runtime.active_oauth_account_email()
    }

    pub(super) fn account_runtime(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
    ) -> Option<Arc<dyn Provider>> {
        match kind {
            jcode_provider_core::AccountProviderKind::Claude => self.anthropic_provider(),
            jcode_provider_core::AccountProviderKind::OpenAi => self.openai_provider(),
        }
    }

    pub(super) fn bind_family_account(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
        pin: Option<jcode_provider_core::AccountPin>,
    ) -> Result<()> {
        let slot = match kind {
            jcode_provider_core::AccountProviderKind::Claude => &self.anthropic,
            jcode_provider_core::AccountProviderKind::OpenAi => &self.openai,
        };
        match self.account_runtime(kind) {
            Some(runtime) => {
                let selected = if runtime.credential_mode() == CredentialMode::ApiKey {
                    runtime
                } else {
                    runtime.fork()
                };
                selected.set_account_pin(kind, pin)?;
                self.bind_provider_session(selected.as_ref());
                *slot.write().unwrap_or_else(|p| p.into_inner()) = Some(selected);
            }
            None if pin.is_none() => {}
            None => anyhow::bail!("{} provider is not configured", kind.key()),
        }
        self.invalidate_routes_memo();
        Ok(())
    }

    pub(super) fn restore_family_account_pin(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
        pin: &jcode_provider_core::AccountPin,
    ) -> Result<()> {
        let (slot, key) = match kind {
            jcode_provider_core::AccountProviderKind::Claude => {
                (&self.anthropic, external::ANTHROPIC_RUNTIME)
            }
            jcode_provider_core::AccountProviderKind::OpenAi => {
                (&self.openai, external::OPENAI_RUNTIME)
            }
        };
        let runtime = self
            .account_runtime(kind)
            .or_else(|| external::instantiate_expected_external_provider(key))
            .ok_or_else(|| anyhow!("{} provider is not configured", kind.key()))?;
        if runtime.oauth_account_pin().as_ref() == Some(pin) {
            return Ok(());
        }
        // A detached refresh retains its old cache; API metadata keeps its current socket.
        let selected = if runtime.credential_mode() == CredentialMode::ApiKey {
            runtime
        } else {
            runtime.fork()
        };
        selected.restore_account_pin(kind, pin)?;
        self.bind_provider_session(selected.as_ref());
        *slot.write().unwrap_or_else(|p| p.into_inner()) = Some(selected);
        self.invalidate_routes_memo();
        Ok(())
    }

    /// Auto prefers saved subscriptions, but provider-level Auto can silently
    /// fall back to an API key when refresh fails. Bind the subscription before
    /// sending anything so only the pool/countdown router may change billing.
    pub(super) fn bind_auto_account_for_request(&self, target: ActiveProvider) -> Result<()> {
        let runtime = match target {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => return Ok(()),
        };
        let Some(runtime) = runtime else {
            return Ok(());
        };
        // A generic `*-oauth:model` pins the billing method, not the login.
        // OpenAI can still hold a different login than today's global default.
        // Never attribute an unidentified external credential to a saved user.
        let implicit = match runtime.credential_mode() {
            CredentialMode::Auto => false,
            CredentialMode::OAuth if runtime.oauth_account_label().is_none() => true,
            _ => return Ok(()),
        };
        let scope = runtime.oauth_account_scope();
        if !implicit
            && scope == jcode_provider_core::AccountScope::Legacy
            && target == ActiveProvider::Claude
            && jcode_env::var("CLAUDE_CODE_OAUTH_TOKEN").is_ok_and(|token| !token.trim().is_empty())
        {
            return Ok(());
        }
        let key = Self::provider_key(target);
        let mut routed = None;
        let replacement = if let Some(pin) = runtime.oauth_account_pin().filter(|_| !implicit) {
            let replacement = runtime.fork();
            replacement.set_oauth_account_pin(&pin)?;
            replacement
        } else {
            let follows_default = scope == jcode_provider_core::AccountScope::Default;
            let source = if implicit {
                runtime.implicit_oauth_account_label()
            } else if follows_default {
                match default_subscription_label(target) {
                    Ok(label) => label,
                    Err(error) => {
                        crate::logging::debug(&format!(
                            "Auto has no default subscription: {error:#}"
                        ));
                        return Ok(());
                    }
                }
            } else if target == ActiveProvider::Claude {
                runtime.implicit_oauth_account_label()
            } else {
                active_account_label_for_provider(target)
            };
            let Some(label) = source else {
                // An unsaved default subscription still keeps the request off API billing.
                if !follows_default || implicit {
                    return Ok(());
                }
                return self.install_subscription_runtime(target, &runtime, runtime.fork(), None);
            };
            let spent = models::request_unavailability(key, Some(&label)).is_some()
                || account_failover::multi_account_provider_kind(target)
                    .is_some_and(|kind| crate::usage::request_account_exhausted(kind, &label));
            if implicit && !spent {
                return Ok(());
            }
            let labels: Vec<_> = match target {
                ActiveProvider::Claude => crate::auth::claude::list_accounts()?
                    .into_iter()
                    .map(|a| a.label)
                    .collect(),
                ActiveProvider::OpenAI => crate::auth::codex::list_accounts()?
                    .into_iter()
                    .map(|a| a.label)
                    .collect(),
                _ => unreachable!(),
            };
            if !labels.contains(&label) {
                return Ok(());
            }
            // A freshly spawned session inherits the process-wide account. If that
            // login is known to be spent (local cooldown or cached quota, no network
            // IO), start on the next ready pool member instead of failing the first
            // request. Use the same exact-account usage check as the request guard:
            // usage reports can establish exhaustion before a request records 429.
            let mut selected = label.clone();
            if spent && same_provider_account_failover_enabled() {
                let pool = crate::auth::account_pool::AccountPool::load();
                let model = runtime.model();
                if pool.is_member(
                    &crate::auth::account_pool::account_key(key, Some(&label)),
                    true,
                ) && let Some(next) =
                    pool.rotation(key, Some(&label), &labels)
                        .into_iter()
                        .find(|next| {
                            Self::is_failover_route_pool_approved(&format!(
                                "{key}-oauth@{next}:{model}"
                            ))
                        })
                {
                    selected = next;
                }
            }
            let replacement = runtime.fork();
            if !follows_default || selected != label {
                replacement.set_oauth_account(Some(&selected))?;
            }
            if selected != label {
                routed = Some((label, selected));
            }
            replacement
        };
        self.install_subscription_runtime(target, &runtime, replacement, routed)
    }

    fn install_subscription_runtime(
        &self,
        target: ActiveProvider,
        runtime: &Arc<dyn Provider>,
        replacement: Arc<dyn Provider>,
        routed: Option<(String, String)>,
    ) -> Result<()> {
        replacement.set_credential_mode(CredentialMode::OAuth)?;
        let slot = match target {
            ActiveProvider::Claude => &self.anthropic,
            ActiveProvider::OpenAI => &self.openai,
            _ => unreachable!(),
        };
        let mut current = slot.write().unwrap_or_else(|p| p.into_inner());
        if current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, runtime))
        {
            *current = Some(replacement);
            drop(current);
            self.invalidate_routes_memo();
            if let Some((label, selected)) = routed {
                let key = Self::provider_key(target);
                self.startup_notices
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(format!(
                        "⚡ Routed {} account: **{}** -> **{}** (previous account unavailable)",
                        Self::provider_label(target),
                        crate::auth::account_store::provider_account_name(key, &label),
                        crate::auth::account_store::provider_account_name(key, &selected)
                    ));
            }
        }
        Ok(())
    }

    /// Select a saved login without rewriting the process-wide account preference.
    /// Build the replacement off to the side so validation errors leave the old
    /// runtime, model and account untouched.
    pub(super) fn set_model_on_saved_account(
        &self,
        method: &str,
        label: &str,
        model: &str,
    ) -> Result<()> {
        if label.is_empty() || model.trim().is_empty() {
            anyhow::bail!("Account label and model cannot be empty");
        }
        let target = if method == "claude-oauth" {
            if !crate::auth::claude::list_accounts()?
                .iter()
                .any(|account| account.label == label)
            {
                anyhow::bail!("No Claude account with label '{}' found", label);
            }
            ActiveProvider::Claude
        } else {
            if !crate::auth::codex::list_accounts()?
                .iter()
                .any(|account| account.label == label)
            {
                anyhow::bail!("No OpenAI account with label '{}' found", label);
            }
            ActiveProvider::OpenAI
        };
        self.set_model_on_oauth_account(target, Some(label), model, None, None)
    }

    pub(super) fn set_model_on_oauth_account(
        &self,
        target: ActiveProvider,
        account: Option<&str>,
        model: &str,
        fingerprint: Option<&str>,
        captured_pin: Option<&jcode_provider_core::AccountPin>,
    ) -> Result<()> {
        self.reconcile_auth_if_provider_missing(target);
        let runtime = match target {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => unreachable!(),
        }
        .ok_or_else(|| anyhow!("{} runtime is not configured", Self::provider_label(target)))?;
        let replacement = runtime.fork();
        if let Some(pin) = captured_pin {
            replacement.set_oauth_account_pin(pin)?;
        } else if account.is_none()
            && fingerprint.is_none()
            && let Some(pin) = runtime.oauth_account_pin()
        {
            replacement.set_oauth_account_pin(&pin)?;
        } else {
            replacement.set_oauth_account(account)?;
        }
        replacement.set_credential_mode(CredentialMode::OAuth)?;
        let model = model_name_for_provider(target, model.trim());
        if let Some(fingerprint) = fingerprint {
            replacement.set_route_selection_verified(
                &RouteSelection {
                    model: model.into_owned(),
                    runtime_key: RuntimeKey::ClaudeOAuth,
                    api_method: "claude-oauth".into(),
                    provider_label: "Claude".into(),
                    detail: String::new(),
                },
                fingerprint,
            )?;
        } else {
            replacement.set_model(&model)?;
        }
        if let Some(pin) = captured_pin {
            replacement.set_oauth_account_pin(pin)?;
        }
        let slot = match target {
            ActiveProvider::Claude => &self.anthropic,
            ActiveProvider::OpenAI => &self.openai,
            _ => unreachable!(),
        };
        *slot.write().unwrap_or_else(|p| p.into_inner()) = Some(replacement);
        self.set_active_provider(target);
        self.invalidate_routes_memo();
        Ok(())
    }

    pub(super) fn selected_account_for_provider(&self, target: ActiveProvider) -> Option<String> {
        let runtime = match target {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => None,
        }?;
        if runtime.credential_mode() != CredentialMode::OAuth {
            return None;
        }
        runtime.oauth_account_label()
    }

    pub(super) fn follows_default_account(&self, target: ActiveProvider) -> bool {
        jcode_provider_core::AccountProviderKind::from_key(Self::provider_key(target))
            .and_then(|kind| self.account_runtime(kind))
            .is_some_and(|runtime| {
                runtime.oauth_account_scope() == jcode_provider_core::AccountScope::Default
            })
    }

    pub(super) fn default_credential_cooldown_scope(
        &self,
        target: ActiveProvider,
    ) -> Result<Option<String>> {
        if !self.follows_default_account(target) || !self.provider_uses_oauth_accounts(target) {
            return Ok(None);
        }
        let access = match target {
            ActiveProvider::Claude => crate::auth::claude::load_default_credentials()?.access_token,
            ActiveProvider::OpenAI => {
                crate::auth::codex::load_default_oauth_credentials()?.access_token
            }
            _ => return Ok(None),
        };
        anyhow::ensure!(
            !access.is_empty(),
            "Default subscription credential is empty"
        );
        use sha2::{Digest, Sha256};
        Ok(Some(format!(
            "external::{:x}",
            Sha256::digest(access.as_bytes())
        )))
    }

    pub(super) fn request_account_for_provider(&self, target: ActiveProvider) -> Option<String> {
        if !self.provider_uses_oauth_accounts(target) {
            return None;
        }
        if self.follows_default_account(target) {
            let runtime = match target {
                ActiveProvider::Claude => self.anthropic_provider(),
                ActiveProvider::OpenAI => self.openai_provider(),
                _ => None,
            }?;
            if let Some(label) = runtime.serving_oauth_account_label() {
                return Some(label);
            }
            return match default_subscription_label(target) {
                Ok(label) => label,
                Err(error) => {
                    crate::logging::debug(&format!(
                        "Cannot identify the default subscription: {error:#}"
                    ));
                    None
                }
            };
        }
        self.selected_account_for_provider(target)
            .or_else(|| active_account_label_for_provider(target))
    }
}

impl MultiProvider {
    pub(super) fn select_saved_oauth_account(&self, label: Option<&str>) -> Result<()> {
        let active = self.active_provider();
        if let Some(label) = label {
            let method = match active {
                ActiveProvider::Claude => "claude-oauth",
                ActiveProvider::OpenAI => "openai-oauth",
                _ => anyhow::bail!("This provider does not support saved OAuth accounts"),
            };
            return self.set_model_on_saved_account(method, label, &self.model());
        }
        let runtime = match active {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => None,
        };
        if let Some(runtime) = runtime {
            runtime.set_oauth_account(None)?;
        }
        self.invalidate_routes_memo();
        Ok(())
    }
}

impl MultiProvider {
    pub(super) fn fork_model_switch_request(
        &self,
        active: ActiveProvider,
        current_model: &str,
    ) -> String {
        let follows_default = self.follows_default_account(active);
        if !follows_default && let Some(label) = self.selected_account_for_provider(active) {
            let method = if active == ActiveProvider::Claude {
                "claude-oauth"
            } else {
                "openai-oauth"
            };
            return format!("{method}@{label}:{current_model}");
        }
        let prefix = match active {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    // OAuth/ApiKey emit their canonical model prefix; Auto keeps
                    // the bare provider key (route without pinning a credential).
                    anthropic
                        .credential_mode()
                        .auth_route(jcode_provider_core::DualAuthProvider::Anthropic)
                        .map(|route| route.model_prefix())
                        .unwrap_or("claude")
                } else {
                    "claude"
                }
            }
            ActiveProvider::OpenAI => {
                if let Some(openai) = self.openai_provider() {
                    openai
                        .credential_mode()
                        .auth_route(jcode_provider_core::DualAuthProvider::OpenAI)
                        .map(|route| route.model_prefix())
                        .unwrap_or("openai")
                } else {
                    "openai"
                }
            }
            ActiveProvider::Copilot => "copilot",
            ActiveProvider::Antigravity => "antigravity",
            ActiveProvider::Gemini => "gemini",
            ActiveProvider::Cursor => "cursor",
            ActiveProvider::Bedrock => "bedrock",
            ActiveProvider::OpenRouter => {
                if ProviderRegistry::new(self)
                    .active_compatible_profile_id()
                    .as_deref()
                    == Some(GROK_BUILD_PROFILE_ID)
                {
                    return grok_build_model_spec(current_model);
                }
                if let Some(openrouter) = self.active_openrouter_execution_provider()
                    && let Some((_provider, api_method, _detail)) =
                        openrouter.direct_openai_compatible_route_parts()
                    && let Some(profile_id) = api_method
                        .strip_prefix("openai-compatible:")
                        .map(str::trim)
                        .filter(|profile_id| !profile_id.is_empty())
                {
                    return format!("{profile_id}:{current_model}");
                }
                if let Some(openrouter) = self.openrouter_provider()
                    && let Some(provider_pin) = openrouter.explicit_provider_pin_for_current_model()
                {
                    return format!("openrouter:{current_model}@{provider_pin}");
                }
                "openrouter"
            }
        };
        format!("{prefix}:{current_model}")
    }
}

fn default_subscription_label(target: ActiveProvider) -> Result<Option<String>> {
    match target {
        ActiveProvider::Claude => {
            let credentials = crate::auth::claude::load_default_credentials()?;
            Ok(crate::auth::claude::list_accounts()?
                .into_iter()
                .find(|account| {
                    (!credentials.access_token.is_empty()
                        && account.access == credentials.access_token)
                        || (!credentials.refresh_token.is_empty()
                            && account.refresh == credentials.refresh_token)
                })
                .map(|account| account.label))
        }
        ActiveProvider::OpenAI => {
            let credentials = crate::auth::codex::load_default_oauth_credentials()?;
            Ok(crate::auth::codex::list_accounts()?
                .into_iter()
                .find(|account| {
                    (!credentials.access_token.is_empty()
                        && account.access_token == credentials.access_token)
                        || (!credentials.refresh_token.is_empty()
                            && account.refresh_token == credentials.refresh_token)
                })
                .map(|account| account.label))
        }
        _ => Ok(None),
    }
}
