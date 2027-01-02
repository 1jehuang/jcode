use super::*;

impl OpenAIProvider {
    pub(super) fn bound_account_email(&self) -> Option<String> {
        let credentials = match self.credentials.try_read() {
            Ok(credentials) => credentials,
            Err(error) => {
                jcode_base::logging::debug(&format!(
                    "OpenAI account identity deferred while credentials are in use: {error}"
                ));
                return None;
            }
        };
        if !Self::is_chatgpt_mode(&credentials) || self.is_browser_only() {
            return None;
        }
        let accounts = match jcode_base::auth::codex::list_accounts() {
            Ok(accounts) => Some(accounts),
            Err(error) => {
                jcode_base::logging::warn(&format!(
                    "Cannot read OpenAI OAuth account identities: {error:#}"
                ));
                None
            }
        };
        accounts
            .and_then(|accounts| {
                accounts.into_iter().find_map(|account| {
                    let matches = (!credentials.access_token.is_empty()
                        && account.access_token == credentials.access_token)
                        || (!credentials.refresh_token.is_empty()
                            && account.refresh_token == credentials.refresh_token);
                    matches.then_some(account.email).flatten()
                })
            })
            .or_else(|| {
                credentials
                    .id_token
                    .as_deref()
                    .and_then(jcode_base::auth::codex::extract_email)
            })
    }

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
        let mut credentials = self.credentials.try_write().map_err(|_| {
            anyhow::anyhow!("Cannot change OpenAI account while credentials are in use")
        })?;
        *self
            .oauth_account
            .write()
            .unwrap_or_else(|p| p.into_inner()) = pin;
        if let Some((selected, _)) = selected {
            *credentials = selected.into();
            self.browser_only.store(false, AtomicOrdering::Release);
        }
        drop(credentials);
        self.clear_persistent_ws_try("OpenAI account changed");
        self.reload_cached_reasoning_efforts();
        Ok(())
    }
}
