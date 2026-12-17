//! Hosted inference identity is display metadata, not a request to switch routes.

use super::App;
use crate::tui::TuiState;
use jcode_provider_core::ResolvedCredential;

impl App {
    pub(super) fn is_serverless_session(&self) -> bool {
        if self.is_remote {
            self.remote_provider_name.as_deref() == Some("serverless")
        } else {
            self.provider.name() == "serverless"
        }
    }

    /// A hosted pin describes the desired route. It cannot supply a missing
    /// account label for an inference that may have used a different login.
    pub(super) fn remote_credential_route_hint(&self) -> Option<&str> {
        if self.is_serverless_session() {
            None
        } else {
            self.session.route_api_method.as_deref()
        }
    }

    pub(super) fn same_hosted_route(&self, provider: Option<&str>, model: Option<&str>) -> bool {
        self.remote_serverless_account_confirmed
            && provider.is_none_or(|name| name == "serverless")
            && model.is_none_or(|model| self.remote_provider_model.as_deref() == Some(model))
    }

    pub(super) fn confirm_remote_serverless_account(
        &mut self,
        credential: ResolvedCredential,
        label: Option<&str>,
    ) -> bool {
        let label = label.filter(|_| credential == ResolvedCredential::Oauth);
        let previous = self.remote_resolved_credential;
        let changed = previous != Some(credential)
            || self.remote_provider_oauth_account_label.as_deref() != label;
        if !changed
            && self.remote_serverless_account_confirmed
            && !self.usage_reset.openai_quota_rejected
        {
            return false;
        }
        self.remote_serverless_account_confirmed = true;
        self.remote_provider_oauth_email = None;
        self.remote_provider_oauth_account_label = label.map(str::to_owned);
        self.remote_resolved_credential = Some(credential);
        if changed {
            self.remote_available_service_tiers = None;
            self.persist_remote_header_hint();
        }
        self.refresh_serverless_identity(previous, Some(credential));
        true
    }

    pub(super) fn refresh_serverless_identity(
        &mut self,
        previous: Option<ResolvedCredential>,
        serving: Option<ResolvedCredential>,
    ) {
        self.usage_reset.openai_quota_rejected = false;
        crate::tui::ui::prepare::invalidate_header_prep_cache();
        self.refresh_serverless_account_marker(false);
        match (previous, serving) {
            (Some(ResolvedCredential::ApiKey), Some(ResolvedCredential::Oauth)) => {
                self.set_status_notice("Serverless → OAuth");
            }
            (None | Some(ResolvedCredential::Oauth), Some(ResolvedCredential::ApiKey)) => {
                self.set_status_notice("Serverless → metered API key");
            }
            _ => {}
        }
    }

    pub(super) fn refresh_serverless_account_marker(&mut self, opening: bool) {
        if let Some(key) = self.confirmed_serverless_account_key()
            && let Some(picker) = &mut self.inline_interactive_state
            && picker.kind == crate::tui::PickerKind::Account
        {
            for (index, entry) in picker.entries.iter_mut().enumerate() {
                entry.is_current = entry.account_pool_key().as_ref() == Some(&key);
                // Once open, the user's cursor, filter and pending choice win.
                if opening && entry.is_current {
                    picker.selected = index;
                }
            }
        }
    }
}
