//! A named relay route may be an automatic pool source or an exact user pin.
use super::{PersistVectorMode, Session, StoredReplayEventKind};
use crate::message::{ContentBlock, Role};
use crate::mobile_sync::{
    AUTO_ACCOUNT_ENABLED, is_account_quota_rejection, pinned_hosted_subscription,
};
use crate::provider::Provider;
use anyhow::{Result, ensure};

impl Session {
    pub fn capture_route(&mut self, provider: &dyn Provider) {
        self.route_api_method = provider.active_route_api_method();
        self.allow_account_failover = provider.automatic_account_failover();
        self.allow_model_fallback = provider.automatic_model_fallback();
    }

    /// Pinning even the same account revokes its automatic selection policy.
    pub fn pin_route(&mut self, method: String) {
        self.route_api_method = Some(method);
        self.allow_account_failover = false;
        self.allow_model_fallback = false;
    }

    /// Copy route identity and selection intent together. Even an automatic
    /// route has an account label, so copying just the label creates a pin.
    pub fn inherit_provider_route(&mut self, parent: &Self) {
        self.provider_key.clone_from(&parent.provider_key);
        self.route_api_method.clone_from(&parent.route_api_method);
        self.allow_account_failover = parent.allow_account_failover;
        self.allow_model_fallback = parent.allow_model_fallback;
    }

    pub fn initialize_provider(&mut self, provider: &dyn Provider) {
        if self.model.is_none() {
            self.model = Some(provider.model());
            if self.route_api_method.is_none() {
                self.capture_route(provider);
            }
        }
        if self.provider_key.is_none() {
            self.provider_key = super::derive_session_provider_key(provider.name());
        }
    }

    /// A bare provider switch on the relay explicitly clears any previous
    /// credential, including API keys. Other providers may not expose a method.
    pub fn record_model_switch(&mut self, provider: &dyn Provider, request: &str) {
        self.provider_key = crate::provider::MultiProvider::session_provider_key_after_model_switch(
            request,
            provider.name(),
            self.provider_key.as_deref(),
        );
        if provider.name() == "serverless" {
            self.capture_route(provider);
            // The generic model-key parser canonicalizes `openai:` to OAuth.
            // An unqualified gateway route deliberately pinpoints neither credential.
            if self.route_api_method.is_none()
                && let Some((prefix, _)) = request.split_once(':')
                && let Some(route) = jcode_provider_core::AuthRoute::parse(prefix)
            {
                self.provider_key = Some(route.provider.bare_model_prefix().into());
            }
            return;
        }
        self.allow_account_failover = false;
        self.allow_model_fallback = false;
        if provider.name().eq_ignore_ascii_case("antigravity") {
            self.route_api_method = Some("acp".into());
        } else if let Some(method) = provider.active_route_api_method() {
            self.route_api_method = Some(method);
        } else if let Some(label) = provider.oauth_account_label() {
            let method = if provider.name().eq_ignore_ascii_case("openai") {
                "openai-oauth"
            } else {
                "claude-oauth"
            };
            self.route_api_method = Some(format!("{method}@{label}"));
        } else if self
            .route_api_method
            .as_deref()
            .is_some_and(|method| jcode_provider_core::oauth_account_label(method).is_some())
            // A saved external-runtime route (`cursor-acp`) outlives the ACP
            // selection: `/model gemini:<id>` used to keep it, and resume gives
            // that route priority, so the new native model went to ACP and was
            // rejected there. Leaving the runtime clears its route.
            || self
                .route_api_method
                .as_deref()
                .is_some_and(is_external_runtime_route)
        {
            self.route_api_method = None;
        }
    }

    /// Explicit opt-in for legacy sessions. This is not a model selection or
    /// login attempt: never refresh credentials, change the model or edit the pool.
    pub fn enable_account_failover(&mut self, provider: &dyn Provider) -> Result<()> {
        self.enable_account_failover_and_save(provider, Self::save_prepared)
    }

    /// The phone can only answer a quota rejection for the current pin. A
    /// replay event is display-only, never another prompt or a provider retry.
    pub fn enable_account_failover_from_phone(&mut self, provider: &dyn Provider) -> Result<()> {
        ensure!(
            !self.is_debug
                && !self.externally_stored
                && provider.name() == "serverless"
                && !provider.automatic_account_failover()
                && pinned_hosted_subscription(self)
                && !self.relay_storage_changed()
                && self.latest_prompt_rejected_for_quota(),
            "No current pinned account quota rejection"
        );
        self.enable_account_failover_and_save(provider, |session| {
            let mode = session.persist_state.replay_events_mode;
            let updated_at = session.updated_at;
            session.record_replay_display_message("system", None, AUTO_ACCOUNT_ENABLED);
            let result = session.save_prepared().and_then(|()| {
                // A lost migration lease makes an ordinary save a silent no-op.
                ensure!(
                    session.persist_state.replay_events_mode == PersistVectorMode::Clean,
                    "Account consent was not persisted"
                );
                Ok(())
            });
            if result.is_err() {
                session.replay_events.pop();
                session.persist_state.replay_events_mode = mode;
                session.updated_at = updated_at;
                session.mark_memory_profile_dirty();
            }
            result
        })
    }

    fn latest_prompt_rejected_for_quota(&self) -> bool {
        // Never search past a newer error, reply or confirmation for a match.
        let Some(event) = self
            .replay_events
            .iter()
            .rev()
            .find(|event| matches!(event.kind, StoredReplayEventKind::DisplayMessage { .. }))
        else {
            return false;
        };
        if !matches!(&event.kind,
            StoredReplayEventKind::DisplayMessage { role, title: None, content }
                if role == "error" && is_account_quota_rejection(content))
        {
            return false;
        }
        // A manual re-pin (even to the same account) supersedes the failure.
        if self.env_snapshots.iter().any(|snapshot| {
            snapshot.captured_at >= event.timestamp
                && matches!(
                    snapshot.reason.as_str(),
                    "set_model" | "set_route_selection"
                )
        }) {
            return false;
        }
        let Some((index, prompt)) = self.messages.iter().enumerate().rev().find(|(_, message)| {
            message.role != Role::User
                || !super::message_helpers::is_internal_system_reminder_message(message)
        }) else {
            return false;
        };
        // Rewind can remove the failed prompt but leave its replay event.
        let current_turn = self
            .model_usage_turn_id
            .as_deref()
            .is_none_or(|id| id == format!("{}:{}", self.id, prompt.id));
        current_turn
            && prompt.role == Role::User
            && super::display_role(prompt) == "user"
            && prompt.timestamp.is_some_and(|at| at < event.timestamp)
            && prompt.content.iter().any(|block| match block {
                ContentBlock::Text { text, .. } => !text.trim().is_empty(),
                ContentBlock::Image { .. } | ContentBlock::Video { .. } => true,
                _ => false,
            })
            && !prompt
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
            && !self.has_omitted_response_since(index + 1)
    }

    fn enable_account_failover_and_save(
        &mut self,
        provider: &dyn Provider,
        save: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        use crate::auth::account_pool::{AccountPool, default_member};
        ensure!(
            crate::config::Config::load()
                .provider
                .same_provider_account_failover,
            "Same-provider account failover is disabled in settings"
        );
        let method = self
            .route_api_method
            .as_deref()
            .or(self.provider_key.as_deref())
            .filter(|method| jcode_provider_core::oauth_account_label(method).is_some())
            .ok_or_else(|| {
                anyhow::anyhow!("Select a named serverless OAuth account with /model first")
            })?
            .to_owned();
        let key = jcode_provider_core::route_pool_key(&method)
            .ok_or_else(|| anyhow::anyhow!("Unknown account route"))?;
        ensure!(
            AccountPool::load().is_member(&key, default_member(&key, false)),
            "The selected account is outside the auto-switch pool. Check /account first."
        );
        let model = self
            .model
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Select a serverless model with /model first"))?;
        let was_automatic = provider.automatic_account_failover();
        ensure!(
            provider.set_account_failover_for(&model, &method, true),
            "Select the saved model and account on the serverless gateway with /model first"
        );
        let old = self.route_api_method.replace(method.clone());
        let previous = std::mem::replace(&mut self.allow_account_failover, true);
        if let Err(error) = save(self) {
            provider.set_account_failover_for(&model, &method, was_automatic);
            self.route_api_method = old;
            self.allow_account_failover = previous;
            return Err(error);
        }
        Ok(())
    }
}

/// True when a saved `route_api_method` names an external provider runtime
/// (not a built-in `ActiveProvider`), the route `/model cursor-acp:<id>` pins.
fn is_external_runtime_route(method: &str) -> bool {
    method == crate::provider::external::CURSOR_ACP_RUNTIME
}
