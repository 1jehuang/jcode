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
        if self.credential_mode_snapshot() == OpenAICredentialMode::ApiKey {
            *self
                .oauth_account
                .write()
                .unwrap_or_else(|p| p.into_inner()) =
                jcode_provider_core::AccountScope::from_pin(pin);
            return Ok(());
        }
        let mut credentials = self.credentials.try_write().map_err(|_| {
            anyhow::anyhow!("Cannot change OpenAI account while credentials are in use")
        })?;
        *self
            .oauth_account
            .write()
            .unwrap_or_else(|p| p.into_inner()) = jcode_provider_core::AccountScope::from_pin(pin);
        if let Some((selected, _)) = selected {
            *credentials = selected.into();
            self.browser_only.store(false, AtomicOrdering::Release);
        } else {
            *credentials = match jcode_base::auth::codex::load_default_oauth_credentials() {
                Ok(selected) => selected,
                Err(_) => CodexCredentials {
                    access_token: String::new(),
                    refresh_token: String::new(),
                    id_token: None,
                    account_id: None,
                    expires_at: None,
                },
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
