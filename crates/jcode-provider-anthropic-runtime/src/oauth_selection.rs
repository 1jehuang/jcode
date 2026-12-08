use super::*;
impl AnthropicProvider {
    pub(super) fn load_oauth_credentials(&self) -> Result<auth::claude::ClaudeCredentials> {
        self.load_oauth_credentials_with_source()
            .map(|(credentials, _)| credentials)
    }

    pub(super) fn load_oauth_credentials_with_source(
        &self,
    ) -> Result<(
        auth::claude::ClaudeCredentials,
        auth::claude::ClaudeRefreshSource,
    )> {
        match self.oauth_account_label() {
            Some(label) => Ok((
                auth::claude::load_credentials_for_account(&label)?,
                auth::claude::ClaudeRefreshSource::Account(label),
            )),
            None => auth::claude::load_credentials_with_source(),
        }
    }

    pub(super) fn oauth_refresh_label(&self) -> Option<String> {
        if self.tenant.is_some() {
            return None;
        }
        self.oauth_account_label()
    }

    pub(super) fn select_verified_oauth_route(
        &self,
        selection: &jcode_provider_core::RouteSelection,
        fingerprint: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.credential_mode_snapshot() == AnthropicCredentialMode::OAuth,
            "Claude sign-in requires the subscription route"
        );
        let credentials = self.load_oauth_credentials()?;
        anyhow::ensure!(
            auth::claude_cli_completion::fingerprint(&credentials) == fingerprint,
            "The daemon cannot load the completed Claude login; its source or account changed"
        );
        self.set_model(&selection.model)
    }
}
