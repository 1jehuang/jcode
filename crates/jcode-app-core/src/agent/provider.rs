//! Agent provider controls and session metadata adapters.
//!
//! Inbound tree: server client actions -> set_session_saved/rename_session_title.
//! Outbound tree: session::metadata persisted operations -> existing save/journal;
//! other provider controls below retain their own routing and persistence policies.
use super::*;

#[cfg(test)]
#[path = "provider_metadata_tests.rs"]
mod metadata_tests;

impl Agent {
    pub fn set_premium_mode(&self, mode: crate::provider::copilot::PremiumMode) {
        self.provider.set_premium_mode(mode);
    }

    pub fn premium_mode(&self) -> crate::provider::copilot::PremiumMode {
        self.provider.premium_mode()
    }

    pub fn provider_fork(&self) -> Arc<dyn Provider> {
        self.provider.fork()
    }

    pub fn provider_handle(&self) -> Arc<dyn Provider> {
        Arc::clone(&self.provider)
    }

    pub fn available_models(&self) -> Vec<&'static str> {
        self.provider.available_models()
    }

    pub fn available_models_for_switching(&self) -> Vec<String> {
        self.provider.available_models_for_switching()
    }

    pub fn available_models_display(&self) -> Vec<String> {
        self.provider.available_models_display()
    }

    pub fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        let mut routes = self.provider.model_routes();
        crate::model_usage::enrich_routes(&mut routes);
        routes
    }

    pub(super) fn begin_model_usage_turn(&mut self, message_id: &str) {
        self.session.model_usage_turn_id = Some(format!("{}:{}", self.session.id, message_id));
    }

    pub(super) fn model_usage_turn_id(&mut self) -> String {
        if let Some(id) = &self.session.model_usage_turn_id {
            return id.clone();
        }
        // Old sessions and direct loop callers have no durable anchor yet.
        // Internal reminders and tool-result rows do not start a logical turn.
        let message_id = self
            .session
            .visible_conversation_messages()
            .into_iter()
            .rev()
            .find(|message| {
                message.role == Role::User
                    && message.content.iter().any(|block| {
                        matches!(block, ContentBlock::Text { text, .. }
                    if !text.trim().is_empty() && !text.starts_with("[System reminder:"))
                            || matches!(block, ContentBlock::Image { .. })
                    })
            })
            .map(|message| message.id.clone())
            .unwrap_or_else(|| "initial".to_string());
        self.begin_model_usage_turn(&message_id);
        self.session.model_usage_turn_id.clone().unwrap()
    }

    /// A retained saved-account pin is not evidence that requests use OAuth.
    /// Explicit API-key routes keep their pin for later subscription selection.
    pub(super) fn observed_oauth_account_route(&self) -> Option<(&'static str, String)> {
        if self.provider.active_resolved_credential()
            != Some(jcode_provider_core::ResolvedCredential::Oauth)
        {
            return None;
        }
        let method = match self.provider.name().to_ascii_lowercase().as_str() {
            "openai" => "openai-oauth",
            "claude" | "anthropic" => "claude-oauth",
            _ => return None,
        };
        Some((method, self.provider.oauth_account_label()?))
    }

    /// Mirror an explicit saved-account binding into the persisted route so
    /// resume and swarm children restore the same login. The binding is the
    /// window's account pin, which `/accounts switch`, failover and return home
    /// may move, so the route follows it instead of refusing the change.
    pub(super) fn sync_bound_account_route(&mut self) {
        let Some((method, label)) = self.observed_oauth_account_route() else {
            if self
                .session
                .route_api_method
                .as_deref()
                .and_then(jcode_provider_core::oauth_account_label)
                .is_some()
            {
                // The window no longer has an explicit binding (unpinned, or
                // moved to an API key): keep the stale label from blocking it.
                self.session.route_api_method = None;
                self.persist_session_best_effort("cleared saved account route");
            }
            return;
        };
        let route = format!("{method}@{label}");
        let pin_label_changed = crate::session_accounts::sync_bound_account_pin_label(
            &mut self.session,
            method,
            &label,
        );
        if self.session.route_api_method.as_deref() == Some(route.as_str()) {
            if pin_label_changed {
                self.persist_session_best_effort("observed saved account label");
            }
            return;
        }
        self.session.route_api_method = Some(route);
        self.session.provider_key = Some(method.to_string());
        self.session.model = Some(self.provider_model());
        self.persist_session_best_effort("observed saved account route");
    }

    /// A model or route change can select a saved account (`claude-oauth@label`
    /// routes) or drop one (generic routes). That is a user choice: record it
    /// like `/accounts switch`, so the next stream does not report it as a
    /// failover move.
    fn adopt_provider_account_pins(&mut self) {
        for kind in crate::provider::AccountProviderKind::ALL {
            let provider_pin = self.provider.account_pin(kind);
            if self.observed_account_pins.get(&kind).cloned().flatten() == provider_pin {
                continue;
            }
            let key = kind.key().to_string();
            let reason = match &provider_pin {
                Some(pin) => format!("this window now uses {}", pin.label),
                None => "this window follows the default account".to_string(),
            };
            match provider_pin {
                Some(pin) => {
                    self.session.account_pins.insert(key.clone(), pin);
                }
                None => {
                    self.session.account_pins.remove(&key);
                }
            }
            self.pending_account_notices.push((kind, reason));
            self.provider.set_account_failover_home(kind, None);
            self.session.account_failover_home.remove(&key);
        }
        self.record_observed_account_pins();
    }

    pub(super) fn record_failed_account_route(&mut self, error: &str) {
        self.sync_bound_account_route();
        if !jcode_provider_core::classify_failover_error_message(error)
            .should_mark_provider_unavailable()
        {
            return;
        }
        let provider = self.provider.name().to_ascii_lowercase();
        let provider = match provider.as_str() {
            "openai" => "openai",
            "claude" | "anthropic" => "claude",
            "antigravity" => "antigravity",
            "copilot" => "copilot",
            "gemini" => "gemini",
            "cursor" => "cursor",
            "bedrock" => "bedrock",
            "openrouter" => "openrouter",
            _ => return,
        };
        let label = self.provider.oauth_account_label();
        let (key, label) = match (
            provider,
            self.provider.active_resolved_credential(),
            label.as_deref(),
        ) {
            (
                "openai" | "claude",
                Some(jcode_provider_core::ResolvedCredential::Oauth),
                Some(label),
            ) => (provider, Some(label)),
            ("openai", Some(jcode_provider_core::ResolvedCredential::ApiKey), _) => {
                ("openai-api", None)
            }
            ("claude", Some(jcode_provider_core::ResolvedCredential::ApiKey), _) => {
                ("anthropic-api", None)
            }
            ("openai" | "claude", _, _) => return,
            (single, _, _) => (single, None),
        };
        if crate::provider::provider_unavailability_detail_for_account_label(key, label).is_none() {
            crate::provider::record_provider_unavailable_for_account_label(key, label, error);
        }
    }

    pub(super) fn record_model_turn_usage(&mut self, turn_id: &str) {
        self.sync_bound_account_route();
        if self.session.is_debug {
            return;
        }
        let Some(mut route) = crate::model_usage::serving_route(
            self.provider.as_ref(),
            self.session.route_api_method.as_deref(),
        ) else {
            return;
        };
        match crate::model_usage::record_turn(turn_id, &route) {
            Ok(usage) => {
                route.usage = Some(usage);
                Bus::global().publish(BusEvent::ModelUsageUpdated(Box::new(route)));
            }
            Err(error) => logging::warn(&format!("Could not record model turn usage: {error}")),
        }
    }

    pub fn model_catalog_snapshot(&self) -> jcode_provider_core::ModelCatalogSnapshot {
        jcode_provider_core::ModelCatalogSnapshot::new(
            Some(self.provider_name()),
            Some(self.provider_model()),
            self.available_models_display(),
            self.model_routes(),
        )
    }

    pub fn registry(&self) -> Registry {
        self.registry.clone()
    }

    pub async fn compaction_mode(&self) -> crate::config::CompactionMode {
        self.registry.compaction().read().await.mode()
    }

    pub async fn set_compaction_mode(&self, mode: crate::config::CompactionMode) -> Result<()> {
        let compaction = self.registry.compaction();
        let mut manager = compaction.write().await;
        manager.set_mode(mode);
        Ok(())
    }

    /// Resolve the current model window and live global/session ceiling.
    pub async fn effective_context_budget(&self) -> usize {
        let compaction = self.registry.compaction();
        let mut manager = compaction.write().await;
        manager.set_budget_for_provider(self.provider.context_window(), self.provider.name());
        manager.token_budget()
    }

    /// Set this session's compaction ceiling without changing daemon config.
    pub async fn set_context_cap(&mut self, max_context_tokens: Option<usize>) -> Result<usize> {
        let cap = max_context_tokens.filter(|cap| *cap > 0);
        let compaction = self.registry.compaction();
        let mut manager = compaction.write().await;
        let previous = self.session.context_cap;
        self.session.context_cap = cap;
        if let Err(error) = self.persist_session_now() {
            self.session.context_cap = previous;
            return Err(error);
        }
        manager.set_context_cap_override(cap);
        manager.set_budget_for_provider(self.provider.context_window(), self.provider.name());
        Ok(manager.token_budget())
    }

    fn refresh_compaction_budget(&self) {
        let compaction = self.registry.compaction();
        match compaction.try_write() {
            Ok(mut manager) => manager
                .set_budget_for_provider(self.provider.input_token_limit(), self.provider.name()),
            Err(_) => crate::logging::warn(
                "Could not refresh compaction token budget after provider change: compaction manager is busy",
            ),
        }
    }

    /// The context window the server resolves for the active route.
    ///
    /// Sent to clients on `ModelChanged` so a remote panel does not have to
    /// derive it from its own inert provider, which carries no model catalog and
    /// therefore always answers the generic default.
    pub fn provider_context_window(&self) -> usize {
        self.provider.context_window()
    }

    #[cfg(test)]
    pub(crate) async fn compaction_token_budget(&self) -> usize {
        self.registry.compaction().read().await.token_budget()
    }

    pub fn provider_messages(&mut self) -> Vec<Message> {
        self.session.messages_for_provider()
    }

    pub fn set_model(&mut self, model: &str) -> Result<()> {
        self.set_model_from_provider_state_event(
            model,
            crate::provider::ProviderModelSelectionSource::User,
        )
    }

    pub fn set_route_selection(
        &mut self,
        selection: &crate::provider::RouteSelection,
    ) -> Result<()> {
        self.set_route_selection_from_provider_state_event(
            selection,
            crate::provider::ProviderModelSelectionSource::User,
        )
    }

    pub(crate) fn set_route_selection_from_auth(
        &mut self,
        selection: &crate::provider::RouteSelection,
    ) -> Result<()> {
        self.set_route_selection_from_provider_state_event(
            selection,
            crate::provider::ProviderModelSelectionSource::Auth,
        )
    }

    fn set_route_selection_from_provider_state_event(
        &mut self,
        selection: &crate::provider::RouteSelection,
        source: crate::provider::ProviderModelSelectionSource,
    ) -> Result<()> {
        self.provider.set_route_selection(selection)?;
        self.adopt_provider_account_pins();
        let resolved_model = self.provider.model();
        self.session.provider_key = Some(selection.runtime_key.stable_id());
        self.session.route_api_method = Some(selection.api_method.clone());
        self.session.model = Some(self.provider_model());
        let event = crate::provider::ProviderStateEvent::selected_model(source, resolved_model);
        self.provider_runtime_state.apply(event);
        self.refresh_compaction_budget();
        if source == crate::provider::ProviderModelSelectionSource::User {
            self.persist_user_choice_best_effort("route selection");
        } else {
            self.persist_session_best_effort("route selection");
        }
        self.log_env_snapshot("set_route_selection");
        Ok(())
    }

    pub(crate) fn set_model_from_auth(&mut self, model: &str) -> Result<()> {
        self.set_model_from_provider_state_event(
            model,
            crate::provider::ProviderModelSelectionSource::Auth,
        )
    }

    fn set_model_from_provider_state_event(
        &mut self,
        model: &str,
        source: crate::provider::ProviderModelSelectionSource,
    ) -> Result<()> {
        crate::provider::set_model_with_auth_refresh(self.provider.as_ref(), model)?;
        self.adopt_provider_account_pins();
        let resolved_model = self.provider.model();
        self.session.provider_key =
            crate::provider::MultiProvider::session_provider_key_after_model_switch(
                model,
                self.provider.name(),
                self.session.provider_key.as_deref(),
            );
        if let Some((method, label)) = self.observed_oauth_account_route() {
            self.session.route_api_method = Some(format!("{method}@{label}"));
        } else if self
            .session
            .route_api_method
            .as_deref()
            .is_some_and(|method| {
                jcode_provider_core::oauth_account_label(method).is_some()
                    || (self.provider.active_resolved_credential()
                        == Some(jcode_provider_core::ResolvedCredential::ApiKey)
                        && matches!(method, "claude-oauth" | "openai-oauth"))
            })
        {
            self.session.route_api_method = None;
        }
        self.session.model = Some(self.provider_model());
        let event = crate::provider::ProviderStateEvent::selected_model(source, resolved_model);
        self.provider_runtime_state.apply(event);
        self.refresh_compaction_budget();
        if source == crate::provider::ProviderModelSelectionSource::User {
            self.persist_user_choice_best_effort("model selection");
        } else {
            self.persist_session_best_effort("model selection");
        }
        self.log_env_snapshot("set_model");
        Ok(())
    }

    pub(crate) fn provider_model_selection_generation(&self) -> u64 {
        self.provider_runtime_state.selection_generation()
    }

    pub(crate) fn user_selected_provider_model_after(&self, generation: u64) -> bool {
        self.provider_runtime_state.user_selected_after(generation)
    }

    pub fn restore_reasoning_effort_from_session(&mut self) {
        if let Some(effort) = self.session.reasoning_effort.clone() {
            self.reasoning_effort_user_override = true;
            if let Err(e) = self.provider.set_reasoning_effort(&effort) {
                crate::logging::error(&format!(
                    "Failed to restore session reasoning effort '{}': {}",
                    effort, e
                ));
            }
        } else {
            self.reasoning_effort_user_override = false;
            self.session.reasoning_effort = self.provider.reasoning_effort();
        }
        self.jarvis_default_effort_applied = false;
        // Mirror the effort into the deadlock-free side-table so server handlers
        // (e.g. the swarm seed handler) can learn this session's effort without
        // taking the agent lock.
        crate::session_effort::record_session_effort(
            &self.session.id,
            self.session.reasoning_effort.as_deref(),
        );
    }

    /// Push the session's per-provider account pins, failover toggle, and
    /// failover home onto the provider instance. Pins whose account no longer
    /// exists are dropped (the session falls back to the default account).
    /// Kinds without a pin are unpinned, since a restored session may reuse a
    /// provider instance that carried another session's pin.
    /// A saved Claude account runs through its Claude Code instance unless
    /// toggled native, so the session's Claude account selects that instance.
    fn claude_cli_pin_for_session(&self) -> Option<crate::provider::AccountPin> {
        use crate::provider::AccountProviderKind;
        let label = self
            .session
            .account_pins
            .get(AccountProviderKind::Claude.key())
            .and_then(|pin| crate::session_accounts::resolve_pin(AccountProviderKind::Claude, pin))
            .or_else(|| {
                let route = self.session.route_api_method.as_deref()?;
                route
                    .starts_with("claude-oauth@")
                    .then(|| jcode_provider_core::oauth_account_label(route))
                    .flatten()
                    .map(str::to_string)
            })?;
        let instance = crate::auth::claude_code::instance_for_account(&label)?;
        Some(crate::provider::AccountPin::new(instance, None))
    }

    pub fn restore_account_pins_from_session(&mut self) {
        use crate::provider::AccountProviderKind;
        let mut dropped = Vec::new();
        for kind in AccountProviderKind::ALL {
            let key = kind.key();
            let session_pin = self.session.account_pins.get(key).cloned().or_else(|| {
                (kind == AccountProviderKind::ClaudeCode)
                    .then(|| self.claude_cli_pin_for_session())
                    .flatten()
            });
            match session_pin {
                Some(pin) => match crate::session_accounts::resolve_pin(kind, &pin) {
                    Some(label) => {
                        let pin = crate::provider::AccountPin::new(label, pin.identity.clone());
                        if let Err(e) = self.provider.set_account_pin(kind, Some(pin.clone())) {
                            logging::warn(&format!(
                                "Failed to restore {key} account pin '{}': {e}",
                                pin.label
                            ));
                        } else {
                            self.session.account_pins.insert(key.to_string(), pin);
                        }
                    }
                    None => {
                        let reason = crate::session_accounts::dropped_pin_reason(kind, &pin);
                        logging::warn(&format!(
                            "Session {} was pinned to {key} account '{}': {reason}",
                            self.session.id, pin.label
                        ));
                        // Never keep a pin whose label now names another
                        // login: unpin the provider too, so it cannot carry
                        // a stale pin from an earlier session.
                        if self.provider.account_pin(kind).is_some() {
                            let _ = self.provider.set_account_pin(kind, None);
                        }
                        self.pending_account_notices.push((kind, reason));
                        dropped.push(key.to_string());
                    }
                },
                None => {
                    if self.provider.account_pin(kind).is_some() {
                        let _ = self.provider.set_account_pin(kind, None);
                    }
                }
            }
            self.provider.set_account_failover_home(
                kind,
                self.session.account_failover_home.get(key).cloned(),
            );
        }
        for key in dropped {
            self.session.account_pins.remove(&key);
        }
        self.provider
            .set_account_failover(self.session.account_failover);
        self.record_observed_account_pins();
    }

    /// Run on `source`'s model, route, reasoning effort and account pins, the
    /// way resuming `source` would. `/clear` builds its new session from the
    /// connection's provider, which never saw the choices made on `source`.
    pub(crate) fn inherit_model_choice_from(&mut self, source: &Agent) {
        let from = &source.session;
        self.session.model = from.model.clone();
        self.session.provider_key = from.provider_key.clone();
        self.session.route_api_method = from.route_api_method.clone();
        self.session.reasoning_effort = from.reasoning_effort.clone();
        self.session.account_pins = from.account_pins.clone();
        self.session.account_failover = from.account_failover;
        self.session.account_failover_home = from.account_failover_home.clone();
        self.restore_session_model_from_session();
        self.restore_reasoning_effort_from_session();
        self.restore_account_pins_from_session();
    }

    /// `SessionAccountChanged` events for pins that restore had to drop (the
    /// account was removed, or its label now names another login). Drained
    /// once, by whoever can reach the client first.
    pub fn take_account_notices(&mut self) -> Vec<ServerEvent> {
        std::mem::take(&mut self.pending_account_notices)
            .into_iter()
            .map(|(kind, what)| {
                let uses = crate::session_accounts::current_use_suffix_with_pins(
                    self.provider.as_ref(),
                    &self.session.account_pins,
                    kind,
                );
                crate::session_accounts::account_changed_event_with_pins(
                    self.provider.as_ref(),
                    &self.session.account_pins,
                    kind,
                    Some(format!("{what}{uses}")),
                )
            })
            .collect()
    }

    /// Remember what the provider reports now, so the next post-stream sync
    /// only reacts to moves the provider made on its own.
    fn record_observed_account_pins(&mut self) {
        for kind in crate::provider::AccountProviderKind::ALL {
            self.observed_account_pins
                .insert(kind, self.provider.account_pin(kind));
        }
    }

    /// Pin (or unpin with `None`) this session to one stored account. Only
    /// this session's provider instance changes; the stored default and other
    /// sessions are untouched. A user choice clears the failover home.
    pub fn set_account_pin(
        &mut self,
        kind: crate::provider::AccountProviderKind,
        pin: Option<crate::provider::AccountPin>,
    ) -> Result<()> {
        crate::session_accounts::apply_manual_pin(
            self.provider.as_ref(),
            &mut self.session,
            kind,
            pin,
        )?;
        self.provider_runtime_state
            .apply(crate::provider::ProviderStateEvent::UserSelectedModel {
                model: self.provider.model(),
            });
        self.record_observed_account_pins();
        self.sync_bound_account_route();
        self.log_env_snapshot("set_account_pin");
        self.session.save_prepared()?;
        Ok(())
    }

    /// Conditionally migrate this session's pin and failover home from
    /// `expected` to `replacement` (see `session_accounts::migrate_pin_identity`).
    /// Returns whether anything changed. A non-matching session is a no-op, so
    /// a newer user choice or a failover move is never stomped.
    pub fn replace_account_pin_identity(
        &mut self,
        kind: crate::provider::AccountProviderKind,
        expected: &crate::provider::AccountPin,
        replacement: &crate::provider::AccountPin,
    ) -> Result<bool> {
        if expected == replacement {
            return Ok(false);
        }
        let changed = crate::session_accounts::migrate_pin_identity(
            self.provider.as_ref(),
            &mut self.session,
            kind,
            expected,
            replacement,
        )?;
        if changed {
            self.record_observed_account_pins();
            self.sync_bound_account_route();
            self.log_env_snapshot("replace_account_pin_identity");
            self.session.save()?;
        }
        Ok(changed)
    }

    /// Per-session same-provider account failover toggle (`None` = config).
    pub fn set_account_failover(&mut self, enabled: Option<bool>) -> Result<()> {
        self.provider.set_account_failover(enabled);
        self.session.account_failover = enabled;
        self.log_env_snapshot("set_account_failover");
        self.session.save()?;
        Ok(())
    }

    pub fn account_pins(&self) -> &std::collections::BTreeMap<String, crate::provider::AccountPin> {
        &self.session.account_pins
    }

    pub fn account_failover(&self) -> Option<bool> {
        self.session.account_failover
    }

    /// Account state a child session inherits from this one.
    pub fn account_inheritance(&self) -> crate::session_accounts::AccountInheritance {
        crate::session_accounts::AccountInheritance::from_session(&self.session)
    }

    /// Adopt a parent's account pins and failover toggle (swarm workers).
    pub fn apply_account_inheritance(
        &mut self,
        inheritance: &crate::session_accounts::AccountInheritance,
    ) {
        if inheritance.is_empty() {
            return;
        }
        inheritance.apply_to_session(&mut self.session);
        self.restore_account_pins_from_session();
        self.persist_session_best_effort("inherited account pins");
    }

    /// Persist account moves the provider made on its own (same-provider
    /// failover) and tell clients. Runs after every stream, on success and on
    /// every error exit, because a failed turn can still leave the provider on
    /// another account.
    pub(super) fn sync_account_pins_after_stream(
        &mut self,
        event_tx: Option<&mpsc::UnboundedSender<ServerEvent>>,
    ) {
        let (changed, events) = crate::session_accounts::sync_pins_after_stream(
            self.provider.as_ref(),
            &mut self.session,
            &mut self.observed_account_pins,
        );
        if let Some(event_tx) = event_tx {
            for event in events {
                let _ = event_tx.send(event);
            }
        }
        if changed {
            self.persist_session_best_effort("account failover");
        }
        self.sync_bound_account_route();
    }

    /// At turn start, return to the preferred account once its usage limit
    /// has reset (the provider decides, locally). Never runs mid-turn.
    pub(super) fn return_account_home_at_turn_start(
        &mut self,
        event_tx: Option<&mpsc::UnboundedSender<ServerEvent>>,
    ) {
        let events = crate::session_accounts::return_home_if_reset(
            self.provider.as_ref(),
            &mut self.session,
            &mut self.observed_account_pins,
        );
        if events.is_empty() {
            return;
        }
        if let Some(event_tx) = event_tx {
            for event in events {
                let _ = event_tx.send(event);
            }
        }
        self.sync_bound_account_route();
        self.persist_session_best_effort("account return home");
    }

    /// Default Jarvis root sessions to `none` reasoning effort for low-latency
    /// voice interaction, while preserving any explicit user or session override.
    pub(crate) fn apply_jarvis_default_reasoning_effort(&mut self) -> Option<Option<String>> {
        if self.reasoning_effort_user_override || self.jarvis_default_effort_applied {
            return None;
        }
        let config = crate::tool::sdk::config(self.session_id())?;
        if !self.is_jarvis_root(&config) {
            return None;
        }
        self.jarvis_default_effort_applied = true;
        if self.provider.reasoning_effort().as_deref() == Some("none") {
            return None;
        }
        match self.provider.set_reasoning_effort("none") {
            Ok(()) => {
                let current = self.provider.reasoning_effort();
                self.session.reasoning_effort = current.clone();
                crate::session_effort::record_session_effort(&self.session.id, current.as_deref());
                self.log_env_snapshot("jarvis_default_reasoning_effort");
                Some(current)
            }
            Err(e) => {
                crate::logging::debug(&format!(
                    "Skipping Jarvis default reasoning effort 'none' for {}: {}",
                    self.provider.model(),
                    e
                ));
                None
            }
        }
    }

    pub fn set_reasoning_effort(&mut self, effort: &str) -> Result<Option<String>> {
        let prev_model = self.provider.model();
        self.provider.set_reasoning_effort(effort)?;
        self.reasoning_effort_user_override = true;
        let current = self.provider.reasoning_effort();
        // Some routes change their context window with the level (ChatGPT
        // web: Instant 52K, Thinking 262K, Pro 410K).
        self.refresh_compaction_budget();
        self.session.reasoning_effort = current.clone();
        let new_model = self.provider.model();
        if new_model != prev_model {
            self.session.model = Some(self.provider_model());
            let event = crate::provider::ProviderStateEvent::selected_model(
                crate::provider::ProviderModelSelectionSource::User,
                new_model,
            );
            self.provider_runtime_state.apply(event);
            self.refresh_compaction_budget();
        }
        // Keep the side-table in sync (see `restore_reasoning_effort_from_session`).
        crate::session_effort::record_session_effort(&self.session.id, current.as_deref());
        self.log_env_snapshot("set_reasoning_effort");
        self.session.save_prepared()?;
        Ok(current)
    }

    pub fn set_agent_model_override(&mut self, target: &str, model: Option<String>) -> Result<()> {
        self.session.save_prepared()?;
        self.session.set_agent_model_override(target, model)
    }

    pub fn subagent_model(&self) -> Option<String> {
        self.session.subagent_model.clone()
    }

    pub fn set_subagent_model(&mut self, model: Option<String>) -> Result<()> {
        self.session.subagent_model = model;
        self.log_env_snapshot("set_subagent_model");
        self.session.save()?;
        Ok(())
    }

    pub fn session_provider_key(&self) -> Option<String> {
        self.session.provider_key.clone()
    }

    /// API method/runtime route used to select the active model (e.g.
    /// "openai-api", "claude-oauth", "openai-compatible:nvidia-nim"). Spawned
    /// swarm agents inherit this so they reconstruct the coordinator's exact
    /// auth route instead of falling back to the config default.
    pub fn session_route_api_method(&self) -> Option<String> {
        if let Some((method, label)) = self.observed_oauth_account_route() {
            return Some(format!("{method}@{label}"));
        }
        self.session.route_api_method.clone()
    }

    /// The credential the active provider will use for the next request, when
    /// the provider distinguishes OAuth (subscription) from API key (cost).
    /// Resolved authoritatively here so remote clients can render billing/usage
    /// without re-deriving it from the provider name.
    pub fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        self.provider.active_resolved_credential()
    }

    pub fn set_session_provider_key(&mut self, provider_key: Option<String>) {
        self.session.provider_key = provider_key;
    }

    /// Persist the session immediately, including a fresh one with no
    /// messages, so other processes can load it by id.
    pub fn persist_session_now(&mut self) -> Result<()> {
        self.session.save_prepared()
    }

    /// Bookmark or unbookmark the session, returning the effective label.
    pub fn set_session_saved(
        &mut self,
        saved: bool,
        label: Option<String>,
    ) -> Result<Option<String>> {
        let (label, outcome) = self.set_session_saved_with_receipt(saved, label)?;
        if let Some(warning) = outcome.maintenance_warning() {
            crate::logging::warn(&format!(
                "Session bookmark applied, but checkpoint maintenance failed: {warning}"
            ));
        }
        Ok(label)
    }

    pub(crate) fn set_session_saved_with_receipt(
        &mut self,
        saved: bool,
        label: Option<String>,
    ) -> Result<(Option<String>, crate::session::MetadataCommitOutcome)> {
        let outcome = self.session.set_saved_persisted(saved, label)?;
        Ok((self.session.save_label.clone(), outcome))
    }

    pub fn rename_session_title(&mut self, title: Option<String>) -> Result<String> {
        let (title, outcome) = self.rename_session_title_with_receipt(title)?;
        if let Some(warning) = outcome.maintenance_warning() {
            crate::logging::warn(&format!(
                "Session rename applied, but checkpoint maintenance failed: {warning}"
            ));
        }
        Ok(title)
    }

    pub(crate) fn rename_session_title_with_receipt(
        &mut self,
        title: Option<String>,
    ) -> Result<(String, crate::session::MetadataCommitOutcome)> {
        let snapshot = self.build_env_snapshot("rename_session", self.env_snapshot_detail());
        let outcome = self.session.rename_title_persisted(title, Some(snapshot))?;
        Ok((self.session.display_title_or_name().to_string(), outcome))
    }

    pub fn session_display_title_or_name(&self) -> String {
        self.session.display_title_or_name().to_string()
    }

    pub fn autoreview_enabled(&self) -> Option<bool> {
        self.session.autoreview_enabled
    }

    pub fn set_autoreview_enabled(&mut self, enabled: bool) -> Result<()> {
        self.session.autoreview_enabled = Some(enabled);
        self.log_env_snapshot("set_autoreview_enabled");
        self.session.save()?;
        Ok(())
    }

    pub fn autojudge_enabled(&self) -> Option<bool> {
        self.session.autojudge_enabled
    }

    pub fn set_autojudge_enabled(&mut self, enabled: bool) -> Result<()> {
        self.session.autojudge_enabled = Some(enabled);
        self.log_env_snapshot("set_autojudge_enabled");
        self.session.save()?;
        Ok(())
    }

    /// Set the working directory for this session
    pub fn set_working_dir(&mut self, dir: &str) {
        if self.session.working_dir.as_deref() == Some(dir) {
            return;
        }
        if self.session.original_working_dir.is_none()
            && self
                .session
                .messages
                .iter()
                .any(|message| message.role == Role::User)
        {
            self.session.original_working_dir = self.session.working_dir.clone();
        }
        self.session.working_dir = Some(dir.to_string());
        self.refresh_agents_md_snapshot();
        self.session.refresh_initial_session_context_message();
        self.log_env_snapshot("working_dir");
    }

    /// Get the working directory for this session
    pub fn working_dir(&self) -> Option<&str> {
        self.session.working_dir.as_deref()
    }

    /// Get the stored messages (for transcript export)
    pub fn messages(&self) -> &[StoredMessage] {
        &self.session.messages
    }
}

impl Agent {
    pub(super) fn sync_route_change_after_stream(
        &mut self,
        event_tx: &mpsc::UnboundedSender<ServerEvent>,
        model_at_request_start: &str,
        provider_at_request_start: &str,
        credential_at_request_start: &Option<jcode_provider_core::ResolvedCredential>,
        oauth_email_at_request_start: &Option<crate::protocol::ProviderOAuthEmail>,
        oauth_account_label_at_request_start: &Option<String>,
    ) {
        // Same-provider account failover can move this session's pin during
        // the request. Persist and announce it on every exit path too.
        self.sync_account_pins_after_stream(Some(event_tx));
        let model_after_stream = self.provider.model();
        let provider_after_stream = self.provider.display_name();
        let route_changed = model_after_stream != model_at_request_start
            || provider_after_stream != provider_at_request_start;
        if route_changed {
            logging::warn(&format!(
                "Provider switched route mid-request: '{}' ({}) -> '{}' ({}) (resyncing session/UI)",
                model_at_request_start,
                provider_at_request_start,
                model_after_stream,
                provider_after_stream
            ));
            self.session.model = Some(self.provider_model());
            self.provider_runtime_state.apply(
                crate::provider::ProviderStateEvent::RuntimeModelObserved {
                    model: model_after_stream.clone(),
                },
            );
            self.persist_session_best_effort("model fallback");
        }
        // Refresh authoritative credential identity after every upstream
        // request, including auto credential resolution and OAuth failover.
        let oauth_email_after_stream = crate::server::provider_oauth_email(self.provider.as_ref());
        let credential_after_stream = self.provider.active_resolved_credential();
        let oauth_account_label_after_stream = self.provider.serving_oauth_account_label();
        if (route_changed
            || credential_after_stream != *credential_at_request_start
            || oauth_email_after_stream != *oauth_email_at_request_start
            || oauth_account_label_after_stream != *oauth_account_label_at_request_start)
            && let Err(error) = event_tx.send(ServerEvent::ModelChanged {
                route_selection: None,
                id: 0,
                model: model_after_stream,
                provider_name: Some(provider_after_stream),
                context_window: Some(self.provider.context_window() as u64),
                error: None,
                resolved_credential: credential_after_stream,
                provider_oauth_email: oauth_email_after_stream,
                provider_oauth_account_label: oauth_account_label_after_stream,
                reasoning_effort: self.provider.reasoning_effort(),
            })
        {
            logging::debug(&format!("Could not publish provider route change: {error}"));
        }
    }
}
