use super::*;

impl AnthropicProvider {
    pub fn new_for_session() -> Self {
        Self::new_with_account_scope(jcode_provider_core::AccountScope::Default)
    }

    pub(super) fn bind_account_pin(
        &self,
        pin: Option<jcode_provider_core::AccountPin>,
    ) -> Result<()> {
        anyhow::ensure!(self.tenant.is_none(), "tenant account is vault-managed");
        let pin = pin
            .as_ref()
            .map(auth::account_pins::normalize_claude_pin)
            .transpose()?;
        if let Some(pin) = &pin {
            auth::account_pins::load_claude(pin)?;
        }
        self.apply_account_scope(jcode_provider_core::AccountScope::from_pin(pin))
    }

    pub(super) fn restore_account_binding(
        &self,
        pin: &jcode_provider_core::AccountPin,
    ) -> Result<()> {
        anyhow::ensure!(self.tenant.is_none(), "tenant account is vault-managed");
        let scope = jcode_provider_core::AccountScope::Pinned(pin.clone());
        if self.oauth_account_scope() == scope {
            return Ok(());
        }
        self.apply_account_scope(scope)
    }

    fn apply_account_scope(&self, scope: jcode_provider_core::AccountScope) -> Result<()> {
        if self.credential_mode_snapshot() == AnthropicCredentialMode::ApiKey {
            *self
                .oauth_account
                .write()
                .unwrap_or_else(|p| p.into_inner()) = scope;
            return Ok(());
        }
        let mut cached = self.credentials.try_write().map_err(|_| {
            anyhow::anyhow!("Cannot change Claude account while credentials are in use")
        })?;
        *self
            .oauth_account
            .write()
            .unwrap_or_else(|p| p.into_inner()) = scope;
        *cached = None;
        self.request_credential.store(0, Ordering::Release);
        self.oauth_preflight_done.store(false, Ordering::Release);
        Ok(())
    }
}

/// The model forced by the environment or by an exhausted account, if any.
pub(super) fn override_model(scope: &jcode_provider_core::AccountScope) -> Option<String> {
    jcode_env::var("JCODE_ANTHROPIC_MODEL").ok().or_else(|| {
        let exhausted = if matches!(scope, jcode_provider_core::AccountScope::Legacy) {
            jcode_base::usage::active_claude_usage_exhausted_sync()
        } else if AnthropicCredentialMode::from_runtime_env(
            jcode_provider_core::DualAuthProvider::Anthropic,
        ) == AnthropicCredentialMode::ApiKey
            || jcode_env::var_os("JCODE_ANTHROPIC_API_BASE").is_some()
        {
            false
        } else {
            oauth_credentials::load_scoped_claude_credentials(scope).is_ok_and(
                |(credentials, _)| {
                    jcode_base::usage::claude_usage_exhausted_for_access_token_sync(
                        &credentials.access_token,
                    )
                },
            )
        };
        exhausted.then(|| "claude-sonnet-4-6".to_owned())
    })
}

pub(super) fn prefetch_usage(scope: jcode_provider_core::AccountScope) {
    if !matches!(scope, jcode_provider_core::AccountScope::Legacy)
        && (AnthropicCredentialMode::from_runtime_env(
            jcode_provider_core::DualAuthProvider::Anthropic,
        ) == AnthropicCredentialMode::ApiKey
            || jcode_env::var_os("JCODE_ANTHROPIC_API_BASE").is_some())
    {
        return;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(async move {
                if matches!(scope, jcode_provider_core::AccountScope::Legacy) {
                    jcode_base::usage::get().await;
                } else if let Ok((credentials, _)) =
                    oauth_credentials::load_scoped_claude_credentials(&scope)
                    && let Err(error) =
                        jcode_base::usage::fetch_usage_for_access_token(&credentials.access_token)
                            .await
                {
                    jcode_base::logging::debug(&format!(
                        "Claude session usage prewarm failed: {error:#}"
                    ));
                }
            });
        }
        Err(error) => {
            jcode_base::logging::debug(&format!("Anthropic usage prewarm deferred: {error}"))
        }
    }
}
