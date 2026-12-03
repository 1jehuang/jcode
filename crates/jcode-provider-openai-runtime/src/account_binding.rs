use super::*;

impl OpenAIProvider {
    pub(super) fn bind_account_pin(
        &self,
        pin: Option<jcode_provider_core::AccountPin>,
    ) -> Result<()> {
        let pin = pin
            .as_ref()
            .map(jcode_base::auth::account_pins::normalize_openai_pin)
            .transpose()?;
        let selected = pin
            .as_ref()
            .map(jcode_base::auth::account_pins::load_openai)
            .transpose()?;
        self.apply_account_scope(
            jcode_provider_core::AccountScope::from_pin(pin),
            selected.map(|(credentials, _)| credentials),
        )
    }

    pub(super) fn restore_account_binding(
        &self,
        pin: &jcode_provider_core::AccountPin,
    ) -> Result<()> {
        let scope = jcode_provider_core::AccountScope::Pinned(pin.clone());
        if self.oauth_account_scope() == scope {
            return Ok(());
        }
        self.apply_account_scope(scope, None)
    }

    fn apply_account_scope(
        &self,
        scope: jcode_provider_core::AccountScope,
        selected: Option<CodexCredentials>,
    ) -> Result<()> {
        let follows_default = scope == jcode_provider_core::AccountScope::Default;
        if self.credential_mode_snapshot() == OpenAICredentialMode::ApiKey {
            *self
                .oauth_account
                .write()
                .unwrap_or_else(|p| p.into_inner()) = scope;
            return Ok(());
        }
        let mut credentials = self.credentials.try_write().map_err(|_| {
            anyhow::anyhow!("Cannot change OpenAI account while credentials are in use")
        })?;
        *self
            .oauth_account
            .write()
            .unwrap_or_else(|p| p.into_inner()) = scope;
        if let Some(selected) = selected {
            *credentials = selected.into();
            self.browser_only.store(false, AtomicOrdering::Release);
        } else {
            *credentials = if follows_default {
                match load_for_scope(
                    self.credential_mode_snapshot(),
                    &jcode_provider_core::AccountScope::Default,
                ) {
                    Ok(selected) => selected,
                    Err(error) => {
                        jcode_base::logging::debug(&format!(
                            "OpenAI default credentials unavailable after account change: {error:#}"
                        ));
                        CodexCredentials::default()
                    }
                }
            } else {
                CodexCredentials::default()
            }
            .into();
        }
        credentials.binding = Arc::clone(&self.oauth_account);
        drop(credentials);
        self.clear_persistent_ws_try("OpenAI account changed");
        self.reload_cached_reasoning_efforts();
        Ok(())
    }
}

pub(super) fn load_for_scope(
    mode: OpenAICredentialMode,
    scope: &jcode_provider_core::AccountScope,
) -> Result<CodexCredentials> {
    use jcode_provider_core::AccountScope;
    match (mode, scope) {
        (OpenAICredentialMode::ApiKey, _) => jcode_base::auth::codex::load_api_key_credentials(),
        (_, AccountScope::Pinned(pin)) => {
            jcode_base::auth::account_pins::load_openai(pin).map(|(credentials, _)| credentials)
        }
        (OpenAICredentialMode::OAuth, AccountScope::Default) => {
            jcode_base::auth::codex::load_default_oauth_credentials()
        }
        (OpenAICredentialMode::Auto, AccountScope::Default) => {
            jcode_base::auth::codex::load_default_credentials()
        }
        (_, AccountScope::Legacy) => load_credentials_for_mode(mode),
    }
}
