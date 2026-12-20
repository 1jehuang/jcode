//! Observed inference identity is display metadata, never a request to switch routes.

use super::{App, DisplayMessage};
use crate::tui::TuiState;
use jcode_provider_core::{ResolvedCredential, ServingAuth};

pub(super) struct ServingRoute {
    pub provider: String,
    pub model: String,
    pub auth_method: Option<ServingAuth>,
}

/// An initially unknown account becoming known is not a switch. In particular,
/// a busy-session attachment repeats the current identity after History.
#[derive(PartialEq)]
pub(super) struct Account {
    credential: ResolvedCredential,
    label: Option<String>,
}

impl Account {
    fn new(credential: ResolvedCredential, label: Option<&str>) -> Self {
        Self {
            credential,
            label: label
                .filter(|l| credential == ResolvedCredential::Oauth && !l.is_empty())
                .map(str::to_owned),
        }
    }

    fn switched_from(&self, previous: &Self) -> bool {
        previous.credential != self.credential
            || (previous.label.is_some() && self.label.is_some() && previous.label != self.label)
    }
}

impl App {
    pub(super) fn hosted_fallback_account(&self) -> (Option<ResolvedCredential>, Option<&str>) {
        let selected = self
            .rate_limit_pending_message
            .as_ref()
            .and(self.hosted_failover_source.as_ref())
            .filter(|_| self.remote_resolved_credential.is_none());
        (
            self.remote_resolved_credential
                .or_else(|| selected.map(|a| a.credential)),
            self.remote_provider_oauth_account_label
                .as_deref()
                .or_else(|| selected.and_then(|a| a.label.as_deref())),
        )
    }

    /// Only a fresh inference or rollback invalidates a served account. Keep
    /// the user's route, pending acknowledgements and picker cursor intact.
    pub(super) fn expire_hosted_serving(&mut self) {
        if self.is_replay || !self.is_serverless_session() {
            return;
        }
        self.serving_route = None;
        self.upstream_provider = None;
        if self.is_remote {
            self.clear_hosted_account();
        }
    }

    /// The gateway can withdraw an earlier progress credential at the
    /// terminal, while still confirming a model. Do not erase that model.
    pub(super) fn clear_hosted_account(&mut self) -> bool {
        let changed = self.remote_serverless_account_confirmed
            || self.remote_resolved_credential.is_some()
            || self.remote_provider_oauth_account_label.is_some()
            || self.remote_provider_oauth_email.is_some();
        self.remote_serverless_account_confirmed = false;
        self.remote_resolved_credential = None;
        self.remote_provider_oauth_account_label = None;
        self.remote_provider_oauth_email = None;
        if changed {
            self.remote_available_service_tiers = None;
            crate::tui::ui::prepare::invalidate_header_prep_cache();
            self.refresh_serverless_account_marker(false);
        }
        changed
    }

    pub(super) fn is_serverless_session(&self) -> bool {
        if self.is_remote {
            self.remote_provider_name.as_deref() == Some("serverless")
        } else {
            self.provider.name() == "serverless"
        }
    }

    pub(super) fn observe_serving_route(
        &mut self,
        provider: String,
        model: &str,
        auth_method: Option<ServingAuth>,
    ) -> bool {
        let Some(model) = jcode_provider_core::display_response_model(model) else {
            return false;
        };
        if self.is_replay
            || provider.trim().is_empty()
            || provider.len() > 128
            || provider.chars().any(char::is_control)
            || self.serving_route.as_ref().is_some_and(|route| {
                route.provider == provider
                    && route.model == model
                    && route.auth_method == auth_method
            })
        {
            return false;
        }
        self.serving_route = Some(ServingRoute {
            provider,
            model: model.to_owned(),
            auth_method,
        });
        if self.is_serverless_session() {
            if self.streaming.response_output.unreported_bytes != 0 {
                self.refresh_output_price();
            }
            crate::tui::ui::prepare::invalidate_header_prep_cache();
            self.refresh_serverless_account_marker(false);
        }
        true
    }

    /// Use the relay's family even when a future id or resolved alias cannot
    /// be classified by the client's offline model catalog.
    pub(super) fn hosted_family(&self, model: Option<&str>) -> Option<&'static str> {
        let family = self
            .serving_route
            .as_ref()
            .map(|route| route.provider.as_str());
        let local = (!self.is_remote && family.is_none())
            .then(|| self.provider.serving_provider())
            .flatten();
        let Some(family) = family.or(local.as_deref()) else {
            return model.and_then(crate::provider::provider_for_model);
        };
        match jcode_provider_core::parse_provider_hint(family) {
            Some(jcode_provider_core::ActiveProvider::OpenAI) => Some("openai"),
            Some(jcode_provider_core::ActiveProvider::Claude) => Some("claude"),
            // A delegated provider can serve another company's model. Its
            // name is not a vault login for the model's creator.
            _ => None,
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
        self.is_serverless_session()
            && (self.remote_serverless_account_confirmed
                || self.is_processing
                || self.remote_turn_fence.diagnostic_identity().is_some())
            && provider.is_none_or(|name| name == "serverless")
            && model.is_none_or(|model| self.remote_provider_model.as_deref() == Some(model))
    }

    pub(super) fn serving_account(&self) -> Option<Account> {
        if self.is_remote {
            if self.remote_session_facts_provisional {
                return None;
            }
            Some(Account::new(
                self.remote_resolved_credential?,
                self.remote_provider_oauth_account_label.as_deref(),
            ))
        } else if self.is_serverless_session() {
            Some(Account::new(
                self.provider.active_resolved_credential()?,
                self.provider.serving_oauth_account_label().as_deref(),
            ))
        } else {
            None
        }
    }

    pub(super) fn confirm_remote_serverless_account(
        &mut self,
        credential: ResolvedCredential,
        label: Option<&str>,
    ) -> bool {
        let previous = self.serving_account();
        let next = Account::new(credential, label);
        let changed = previous.as_ref() != Some(&next);
        if !changed
            && self.remote_serverless_account_confirmed
            && !self.usage_reset.openai_quota_rejected
        {
            return false;
        }
        self.remote_session_facts_provisional = false;
        self.hosted_failover_source = None;
        self.remote_serverless_account_confirmed = true;
        self.remote_provider_oauth_email = None;
        self.remote_provider_oauth_account_label = next.label;
        self.remote_resolved_credential = Some(credential);
        if changed {
            self.remote_available_service_tiers = None;
            self.persist_remote_header_hint();
        }
        self.refresh_serverless_identity(previous.as_ref());
        true
    }

    pub(super) fn refresh_serverless_identity(&mut self, previous: Option<&Account>) {
        if self.streaming.response_output.unreported_bytes != 0 {
            self.refresh_output_price();
        }
        self.usage_reset.openai_quota_rejected = false;
        crate::tui::ui::prepare::invalidate_header_prep_cache();
        self.refresh_serverless_account_marker(false);
        if let (Some(previous), Some(next)) = (previous, self.serving_account())
            && next.switched_from(previous)
            && let Some(key) = self.confirmed_serverless_account_key()
        {
            self.push_account_router(key);
        }
    }

    /// A display-only router entry records the destination's non-secret pool
    /// key, not the live selection. Resizing or a later switch must not move
    /// the arrow on every previous entry to the newest account.
    fn push_account_router(&mut self, key: String) {
        let mut router = DisplayMessage::system(key).with_title("Account router");
        router.role = "account_router".into();
        self.push_display_message(router);
    }

    pub(super) fn refresh_serverless_account_marker(&mut self, opening: bool) {
        if !self.is_serverless_session() {
            return;
        }
        let key = self.confirmed_serverless_account_key();
        if (key.is_some() || !opening)
            && let Some(picker) = &mut self.inline_interactive_state
            && picker.kind == crate::tui::PickerKind::Account
        {
            for (index, entry) in picker.entries.iter_mut().enumerate() {
                entry.is_current = key.is_some() && entry.account_pool_key() == key;
                // Once open, the user's cursor, filter and pending choice win.
                if opening && entry.is_current {
                    picker.selected = index;
                }
            }
        }
    }
}
