use super::*;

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

    pub(crate) fn inherit_account_pins(
        &mut self,
        pins: &std::collections::BTreeMap<String, jcode_provider_core::AccountPin>,
    ) -> Result<()> {
        for kind in jcode_provider_core::AccountProviderKind::ALL {
            if !pins.contains_key(kind.key()) && self.provider.account_pin(kind).is_some() {
                self.provider.set_account_pin(kind, None)?;
            }
        }
        self.session.account_pins = pins.clone();
        crate::provider::account_routes::retain_session_account_pins(
            self.provider.as_ref(),
            &self.session,
            None,
        );
        Ok(())
    }

    /// Validate every startup choice before changing the active window account.
    pub fn apply_startup_account_pins(
        &mut self,
        requested: &std::collections::BTreeMap<String, jcode_provider_core::AccountPin>,
        model: Option<&str>,
    ) -> Result<()> {
        use jcode_provider_core::AccountProviderKind as Kind;
        let mut selected = crate::auth::account_selectors::normalize(requested)?;
        if selected.is_empty() {
            return Ok(());
        }
        let previous_model = self.provider.model();
        let previous_api =
            self.provider.credential_mode() == jcode_provider_core::CredentialMode::ApiKey;
        let previous_pins: std::collections::BTreeMap<_, _> = Kind::ALL
            .into_iter()
            .map(|kind| (kind.key(), self.provider.account_pin(kind)))
            .collect();
        let mut route = if let Some(model) = model {
            let model = crate::auth::account_selectors::capture_model(model, &mut selected)?;
            match crate::provider::account_routes::startup_model_route(
                self.provider.as_ref(),
                &model,
                &selected,
            )? {
                Some((route, pin)) => {
                    selected.insert(route.provider_label.clone(), pin);
                    Some(route)
                }
                None => {
                    self.set_model(&model)?;
                    None
                }
            }
        } else {
            None
        };
        let active = route
            .as_ref()
            .and_then(|route| {
                crate::provider::account_routes::oauth_account_family(&route.api_method)
            })
            .or_else(|| Kind::from_key(self.provider.name()));
        let chosen = active.and_then(|kind| selected.get(kind.key()));
        let same = chosen.is_none_or(|pin| {
            active
                .and_then(|kind| previous_pins[kind.key()].as_ref())
                .is_some_and(|current| {
                    current == pin
                        || (pin.record_id.is_some() && current.record_id == pin.record_id)
                })
        });
        let api = route.is_none()
            && self.provider.credential_mode() == jcode_provider_core::CredentialMode::ApiKey;
        if route.is_none()
            && model.is_none()
            && !api
            && let (Some(kind), Some(pin)) = (active, chosen)
        {
            let method = format!("{}-oauth@{}", kind.key(), pin.label);
            if !same || self.session.route_api_method.as_deref() != Some(method.as_str()) {
                route = Some(crate::provider::RouteSelection {
                    model: self.provider.model(),
                    api_method: method,
                    runtime_key: match kind {
                        Kind::Claude => jcode_provider_core::RuntimeKey::ClaudeOAuth,
                        Kind::OpenAi => jcode_provider_core::RuntimeKey::OpenAIOAuth,
                    },
                    provider_label: self.provider.name().into(),
                    detail: String::new(),
                });
            }
        }
        if let (Some(route), Some(pin)) = (&route, chosen) {
            self.provider.set_account_route(route, pin)?;
        } else if let (Some(kind), Some(pin)) = (active, chosen)
            && self.provider.account_pin(kind).as_ref() != Some(pin)
        {
            self.provider.set_account_pin(kind, Some(pin.clone()))?;
        }
        let mut merged = self.session.account_pins.clone();
        merged.extend(selected);
        let changed = merged != self.session.account_pins || !same;
        self.session.account_pins = merged;
        // Inactive runtimes may be unavailable; their saved proof is checked before use.
        crate::provider::account_routes::retain_session_account_pins(
            self.provider.as_ref(),
            &self.session,
            active,
        );
        if (!same && !api)
            || (route.is_some() && (previous_api || previous_model != self.provider.model()))
        {
            self.reset_provider_session();
        }
        if let Some(route) = &route {
            self.record_route_selection(
                route,
                crate::provider::ProviderModelSelectionSource::User,
            )?;
        } else if changed {
            self.apply_provider_state_event(crate::provider::ProviderStateEvent::selected_model(
                crate::provider::ProviderModelSelectionSource::User,
                self.provider.model(),
            ));
            self.refresh_compaction_budget();
        }
        self.session
            .save_prepared()
            .map_err(|error| anyhow::anyhow!("Cannot save startup account selection: {error:#}"))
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

    pub(super) fn sync_bound_account_route(&mut self) {
        let Some((method, label)) =
            crate::provider::account_routes::observed_oauth_account_route(self.provider.as_ref())
        else {
            if self.provider.active_resolved_credential()
                == Some(jcode_provider_core::ResolvedCredential::ApiKey)
                && self
                    .session
                    .route_api_method
                    .as_deref()
                    .is_some_and(|method| {
                        method.starts_with("claude-oauth") || method.starts_with("openai-oauth")
                    })
            {
                self.session.route_api_method = None;
                self.persist_session_best_effort("observed API credential route");
            }
            return;
        };
        let identity = crate::provider::account_routes::ensure_account_identity(
            self.provider.as_ref(),
            &self.session,
        );
        if identity.is_err()
            || (self
                .session
                .route_api_method
                .as_deref()
                .and_then(jcode_provider_core::oauth_account_label)
                .is_some_and(|selected| selected != label)
                && !matches!(identity, Ok(true)))
        {
            logging::warn(
                "Refusing to replace an explicit saved-account route with a different observed account",
            );
            return;
        }
        let route = format!("{method}@{label}");
        if self.session.route_api_method.as_deref() == Some(route.as_str()) {
            crate::provider::account_routes::record_account_pin(
                self.provider.as_ref(),
                &mut self.session,
            );
            return;
        }
        self.session.route_api_method = Some(route);
        self.session.provider_key = Some(method.to_string());
        self.session.model = Some(self.provider_model());
        crate::provider::account_routes::record_account_pin(
            self.provider.as_ref(),
            &mut self.session,
        );
        self.persist_session_best_effort("observed saved account route");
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
                Bus::global().publish(BusEvent::ModelUsageUpdated(route));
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
                .set_budget_for_provider(self.provider.context_window(), self.provider.name()),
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

    pub(crate) fn set_account_route(
        &mut self,
        selection: &crate::provider::RouteSelection,
        pin: &jcode_provider_core::AccountPin,
    ) -> Result<()> {
        crate::provider::account_routes::prepare_account_selection(
            self.provider.as_ref(),
            &self.session,
            &selection.api_method,
        );
        self.provider.set_account_route(selection, pin)?;
        self.record_route_selection(
            selection,
            crate::provider::ProviderModelSelectionSource::User,
        )
    }

    pub(crate) fn unpin_saved_account(
        &mut self,
        kind: jcode_provider_core::AccountProviderKind,
    ) -> Result<(bool, Option<String>)> {
        let had_pin = self.provider.account_pin(kind).is_some()
            || self.session.account_pins.contains_key(kind.key());
        let changed = crate::provider::account_routes::unpin_account(
            self.provider.as_ref(),
            &mut self.session,
            kind,
        )?;
        // Removing any pin is a window choice, even when the active route is unaffected.
        if had_pin && !changed {
            self.turn_ownership.note_user_choice();
        }
        if changed {
            self.provider_session_id = None;
            self.session.provider_session_id = None;
            self.apply_provider_state_event(crate::provider::ProviderStateEvent::selected_model(
                crate::provider::ProviderModelSelectionSource::User,
                self.provider.model(),
            ));
            self.refresh_compaction_budget();
        }
        let warning = match self.session.save() {
            Ok(()) => None,
            Err(error) => Some(format!(
                "Account unpinned, but this session could not be saved: {error:#}"
            )),
        };
        Ok((changed, warning))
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
        crate::provider::account_routes::prepare_account_selection(
            self.provider.as_ref(),
            &self.session,
            &selection.api_method,
        );
        self.provider.set_route_selection(selection)?;
        self.record_route_selection(selection, source)
    }

    pub(crate) fn set_route_selection_verified(
        &mut self,
        selection: &crate::provider::RouteSelection,
        fingerprint: &str,
    ) -> Result<()> {
        let family = crate::provider::account_routes::oauth_account_family(&selection.api_method);
        crate::provider::account_routes::retain_session_account_pins(
            self.provider.as_ref(),
            &self.session,
            family,
        );
        self.provider
            .set_route_selection_verified(selection, fingerprint)?;
        if selection.account_label().is_none()
            && let Some(family) = family
        {
            self.session.account_pins.remove(family.key());
        }
        self.record_route_selection(
            selection,
            crate::provider::ProviderModelSelectionSource::Auth,
        )
    }

    fn record_route_selection(
        &mut self,
        selection: &crate::provider::RouteSelection,
        source: crate::provider::ProviderModelSelectionSource,
    ) -> Result<()> {
        let resolved_model = self.provider.model();
        self.session.provider_key = Some(selection.runtime_key.stable_id());
        self.session.route_api_method = Some(
            crate::provider::account_routes::observed_oauth_account_route(self.provider.as_ref())
                .map(|(method, label)| format!("{method}@{label}"))
                .unwrap_or_else(|| selection.api_method.clone()),
        );
        self.session.model = Some(self.provider_model());
        crate::provider::account_routes::record_account_pin(
            self.provider.as_ref(),
            &mut self.session,
        );
        let event = crate::provider::ProviderStateEvent::selected_model(source, resolved_model);
        self.apply_provider_state_event(event);
        self.refresh_compaction_budget();
        self.persist_session_best_effort("route selection");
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
        crate::provider::account_routes::prepare_account_selection(
            self.provider.as_ref(),
            &self.session,
            model,
        );
        crate::provider::set_model_with_auth_refresh(self.provider.as_ref(), model)?;
        let resolved_model = self.provider.model();
        self.session.provider_key =
            crate::provider::MultiProvider::session_provider_key_after_model_switch(
                model,
                self.provider.name(),
                self.session.provider_key.as_deref(),
            );
        if self.provider.name().eq_ignore_ascii_case("antigravity") {
            self.session.route_api_method = Some("acp".into());
        } else if let Some(method) = self.provider.active_route_api_method() {
            self.session.route_api_method = Some(method);
        } else if let Some(route) =
            crate::provider::account_routes::selected_native_credential_route(
                self.provider.as_ref(),
            )
        {
            self.session.route_api_method = Some(route);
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
        crate::provider::account_routes::record_account_pin(
            self.provider.as_ref(),
            &mut self.session,
        );
        let event = crate::provider::ProviderStateEvent::selected_model(source, resolved_model);
        self.apply_provider_state_event(event);
        self.refresh_compaction_budget();
        self.persist_session_best_effort("model selection");
        self.log_env_snapshot("set_model");
        Ok(())
    }

    pub(super) fn apply_provider_state_event(
        &mut self,
        event: crate::provider::ProviderStateEvent,
    ) {
        if matches!(
            event,
            crate::provider::ProviderStateEvent::UserSelectedModel { .. }
        ) {
            self.turn_ownership.note_user_choice();
        }
        self.provider_runtime_state.apply(event);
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
        self.session.reasoning_effort = current.clone();
        let new_model = self.provider.model();
        if new_model != prev_model {
            self.session.model = Some(self.provider_model());
            let event = crate::provider::ProviderStateEvent::selected_model(
                crate::provider::ProviderModelSelectionSource::User,
                new_model,
            );
            self.apply_provider_state_event(event);
            self.refresh_compaction_budget();
        }
        // Keep the side-table in sync (see `restore_reasoning_effort_from_session`).
        crate::session_effort::record_session_effort(&self.session.id, current.as_deref());
        self.log_env_snapshot("set_reasoning_effort");
        self.session.save()?;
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
        if let Some(method) = self.provider.active_route_api_method() {
            return Some(method);
        }
        if let Some((method, label)) =
            crate::provider::account_routes::observed_oauth_account_route(self.provider.as_ref())
        {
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
        if saved {
            self.session.mark_saved(label);
        } else {
            self.session.unmark_saved();
        }
        self.session.save()?;
        Ok(self.session.save_label.clone())
    }

    pub fn rename_session_title(&mut self, title: Option<String>) -> Result<String> {
        self.session.rename_title(title);
        self.log_env_snapshot("rename_session");
        self.session.save()?;
        Ok(self.session.display_title_or_name().to_string())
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
