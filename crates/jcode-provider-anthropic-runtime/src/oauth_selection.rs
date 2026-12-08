use super::*;
impl AnthropicProvider {
    pub(super) fn cached_default_source_is_current(&self, cached: &CachedCredentials) -> bool {
        if self.oauth_account_scope() != jcode_provider_core::AccountScope::Default {
            return true;
        }
        match self.load_oauth_credentials() {
            Ok(source) => cached.source == (source.access_token, source.refresh_token),
            Err(error) => {
                jcode_base::logging::debug(&format!(
                    "Claude serving identity unavailable: {error:#}"
                ));
                false
            }
        }
    }

    pub(super) fn load_oauth_credentials(&self) -> Result<auth::claude::ClaudeCredentials> {
        anyhow::ensure!(self.tenant.is_none(), "tenant account is vault-managed");
        oauth_credentials::load_scoped_claude_credentials(&self.oauth_account_scope())
            .map(|(credentials, _)| credentials)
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
