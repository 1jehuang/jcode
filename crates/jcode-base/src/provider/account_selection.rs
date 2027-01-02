use super::*;

impl MultiProvider {
    /// Auto prefers saved subscriptions, but provider-level Auto can silently
    /// fall back to an API key when refresh fails. Bind the subscription before
    /// sending anything so only the pool/countdown router may change billing.
    pub(super) fn bind_auto_account_for_request(&self, target: ActiveProvider) -> Result<()> {
        if target == ActiveProvider::Claude
            && jcode_env::var("CLAUDE_CODE_OAUTH_TOKEN").is_ok_and(|token| !token.trim().is_empty())
        {
            // External OAuth tokens retain their existing precedence and identity.
            return Ok(());
        }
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
        let source = if implicit || target == ActiveProvider::Claude {
            runtime.implicit_oauth_account_label()
        } else {
            active_account_label_for_provider(target)
        };
        let Some(label) = source else {
            return Ok(());
        };
        let key = Self::provider_key(target);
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
        replacement.set_oauth_account(Some(&selected))?;
        replacement.set_credential_mode(CredentialMode::OAuth)?;
        let slot = match target {
            ActiveProvider::Claude => &self.anthropic,
            ActiveProvider::OpenAI => &self.openai,
            _ => unreachable!(),
        };
        let mut current = slot.write().unwrap_or_else(|p| p.into_inner());
        if current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &runtime))
        {
            *current = Some(replacement);
            drop(current);
            self.invalidate_routes_memo();
            if selected != label {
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
        self.set_model_on_oauth_account(target, Some(label), model, None)
    }

    pub(super) fn set_model_on_oauth_account(
        &self,
        target: ActiveProvider,
        account: Option<&str>,
        model: &str,
        fingerprint: Option<&str>,
    ) -> Result<()> {
        self.reconcile_auth_if_provider_missing(target);
        let runtime = match target {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => unreachable!(),
        }
        .ok_or_else(|| anyhow!("{} runtime is not configured", Self::provider_label(target)))?;
        let replacement = runtime.fork();
        replacement.set_oauth_account(account)?;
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
        (runtime.credential_mode() == CredentialMode::OAuth)
            .then(|| runtime.oauth_account_label())
            .flatten()
    }
}
