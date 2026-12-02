use super::*;

#[derive(Default)]
pub(in crate::tui::app) struct WindowAccountControls {
    pub(in crate::tui::app) generation: Arc<std::sync::Mutex<u64>>,
    pub(in crate::tui::app) pending_switch: Option<u64>,
    pending_snapshot: Option<(u64, u64, String)>,
    snapshot: Option<(u64, crate::provider::account_routes::AccountWindowSnapshot)>,
    pending_unpin: Option<(u64, u64, Option<String>, String)>,
}

impl App {
    pub(in crate::tui::app) fn window_uses_subscription(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
    ) -> bool {
        if self.is_remote {
            self.remote_resolved_credential == Some(jcode_provider_core::ResolvedCredential::Oauth)
                && self
                    .remote_provider_name
                    .as_deref()
                    .is_some_and(|name| kind.matches_provider(name))
        } else {
            kind.matches_provider(self.provider.name())
                && self.provider.active_resolved_credential()
                    == Some(jcode_provider_core::ResolvedCredential::Oauth)
        }
    }

    pub(in crate::tui::app) fn request_window_accounts(
        &mut self,
        remote: &mut impl crate::tui::backend::RemoteEventState,
    ) {
        if !self.is_remote {
            return;
        }
        let Some(session_id) = self.remote_session_id.clone() else {
            return;
        };
        let Some(id) = remote.request_window_accounts() else {
            return;
        };
        let generation = *self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.account_controls.pending_snapshot = Some((id, generation, session_id));
    }

    pub(in crate::tui::app) fn apply_window_accounts(
        &mut self,
        id: u64,
        data: Option<&serde_json::Value>,
    ) -> bool {
        let Some((expected, generation, session_id)) =
            self.account_controls.pending_snapshot.as_ref()
        else {
            return false;
        };
        if *expected != id {
            return false;
        }
        let context = (*generation, session_id.clone());
        self.account_controls.pending_snapshot = None;
        let Some(data) = data else {
            return false;
        };
        let snapshot: crate::provider::account_routes::AccountWindowSnapshot =
            match serde::Deserialize::deserialize(&data["account_window"]) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    crate::logging::debug(&format!("Invalid window account metadata: {error}"));
                    return false;
                }
            };
        let generation = *self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if context.0 != generation
            || context.1 != snapshot.session_id
            || self.remote_session_id.as_deref() != Some(snapshot.session_id.as_str())
            || self.remote_provider_model.as_deref() != Some(snapshot.model.as_str())
            || !self.remote_provider_name.as_deref().is_some_and(|name| {
                jcode_provider_core::model_route_provider_labels_match(name, &snapshot.provider)
            })
            || self.remote_resolved_credential != snapshot.credential
            || self.account_controls.pending_switch.is_some()
            || self.remote_model_switch_in_flight
            || self.pending_route_selection.is_some()
        {
            return false;
        }
        if self.remote_provider_oauth_account_label != snapshot.active_label {
            self.remote_provider_oauth_email = None;
            self.remote_available_service_tiers = None;
            self.usage_reset.openai_quota_rejected = false;
        }
        self.remote_provider_oauth_account_label = snapshot.active_label.clone();
        self.session.route_api_method = snapshot.route_api_method.clone();
        self.session.provider_key = snapshot.provider_key.clone();
        self.session.model = Some(snapshot.model.clone());
        for kind in jcode_provider_core::AccountProviderKind::ALL {
            if let Some(state) = snapshot.accounts.get(kind.key()) {
                match &state.pin {
                    Some(pin) => {
                        self.session
                            .account_pins
                            .insert(kind.key().into(), pin.clone());
                    }
                    None => {
                        self.session.account_pins.remove(kind.key());
                    }
                }
            }
        }
        let accounts = snapshot.accounts.clone();
        let active_kind = jcode_provider_core::AccountProviderKind::from_key(&snapshot.provider);
        let subscription =
            snapshot.credential == Some(jcode_provider_core::ResolvedCredential::Oauth);
        self.account_controls.snapshot = Some((generation, snapshot));
        if let Some(picker) = self.inline_interactive_state.as_mut()
            && picker.kind == crate::tui::PickerKind::Account
        {
            for entry in &mut picker.entries {
                let crate::tui::PickerAction::Account(crate::tui::AccountPickerAction::Switch {
                    provider_id,
                    label,
                }) = &entry.action
                else {
                    continue;
                };
                let Some(state) = accounts.get(provider_id) else {
                    continue;
                };
                entry.is_current = subscription
                    && jcode_provider_core::AccountProviderKind::from_key(provider_id)
                        == active_kind
                    && state.label.as_ref() == Some(label);
                entry.is_default = state.default_label.as_ref() == Some(label);
                let badge =
                    crate::tui::app::auth_account_picker_saved_accounts::account_window_badge(
                        Some(state),
                        label,
                        entry.is_current,
                    );
                if let Some(option) = entry.options.first_mut() {
                    option.api_method = if badge.is_empty() {
                        "remote OAuth".into()
                    } else {
                        format!("remote OAuth, {badge}")
                    };
                }
            }
        }
        self.invalidate_model_picker_cache();
        crate::tui::ui::prepare::invalidate_header_prep_cache();
        true
    }

    pub(in crate::tui::app) fn window_account_state(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
    ) -> Option<crate::provider::account_routes::AccountWindowState> {
        if !self.is_remote {
            return crate::provider::account_routes::account_window_snapshot(
                self.provider.as_ref(),
                &self.session,
            )
            .accounts
            .remove(kind.key());
        }
        let (generation, snapshot) = self.account_controls.snapshot.as_ref()?;
        let current = *self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (*generation == current
            && self.remote_session_id.as_deref() == Some(snapshot.session_id.as_str())
            && self.remote_provider_model.as_deref() == Some(snapshot.model.as_str())
            && self.remote_resolved_credential == snapshot.credential
            && self.remote_provider_name.as_deref().is_some_and(|name| {
                jcode_provider_core::model_route_provider_labels_match(name, &snapshot.provider)
            }))
        .then(|| snapshot.accounts.get(kind.key()).cloned())
        .flatten()
    }

    pub(in crate::tui::app) fn finish_account_switch(&mut self, id: u64) -> bool {
        if self.account_controls.pending_switch != Some(id) {
            return false;
        }
        self.account_controls.pending_switch = None;
        self.pending_account_switch_target = None;
        true
    }
    pub(in crate::tui::app) fn apply_window_account_selection(
        &self,
        selection: &str,
        apply: impl FnOnce(&dyn crate::provider::Provider) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let mut generation = self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::provider::account_routes::prepare_account_selection(
            self.provider.as_ref(),
            &self.session,
            selection,
        );
        apply(self.provider.as_ref())?;
        *generation = generation.wrapping_add(1);
        self.onboarding_auto_model_selection_active
            .store(false, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub(in crate::tui::app) fn account_selection_changed(&mut self) {
        let mut generation = self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *generation = generation.wrapping_add(1);
        drop(generation);
        self.cancel_pending_provider_failover("Model or account selection changed");
    }

    pub(in crate::tui::app) fn remember_account_unpin(&mut self, id: u64, family: &str) {
        let generation = *self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.account_controls.pending_unpin = Some((
            id,
            generation,
            self.remote_session_id.clone(),
            family.into(),
        ));
    }

    pub(in crate::tui::app) fn apply_account_unpin_result(
        &mut self,
        id: u64,
        data: &serde_json::Value,
    ) {
        let Some((expected, generation, session_id, family)) = &self.account_controls.pending_unpin
        else {
            return;
        };
        if *expected != id {
            return;
        }
        let current = *self
            .account_controls
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let valid = *generation == current
            && session_id == &self.remote_session_id
            && data["account_unpinned"]["provider"].as_str() == Some(family.as_str());
        self.account_controls.pending_unpin = None;
        let data = &data["account_unpinned"];
        if !valid
            || self.remote_model_switch_in_flight
            || self.pending_account_switch_target.is_some()
            || data["session_id"].as_str() != self.remote_session_id.as_deref()
        {
            return;
        }
        let Some(family) = data["provider"]
            .as_str()
            .and_then(jcode_provider_core::AccountProviderKind::from_key)
        else {
            return;
        };
        let before = &data["before"];
        let after = &data["after"];
        let pin_matches = self
            .session
            .account_pins
            .get(family.key())
            .is_none_or(|pin| before["pin"] == serde_json::json!(pin));
        if !pin_matches
            || self.session.route_api_method.as_deref() != before["route_api_method"].as_str()
            || self.remote_provider_model.as_deref() != before["model"].as_str()
            || self.remote_provider_name.as_deref() != before["provider"].as_str()
            || self.remote_provider_oauth_account_label.as_deref()
                != before["account_label"].as_str()
            || serde_json::json!(self.remote_resolved_credential) != before["resolved_credential"]
            || !after["pin"].is_null()
        {
            return;
        }
        self.session.account_pins.remove(family.key());
        self.session.route_api_method = after["route_api_method"].as_str().map(str::to_owned);
        self.session.provider_key = after["provider_key"].as_str().map(str::to_owned);
        self.session.model = after["model"].as_str().map(str::to_owned);
        if data["active_changed"] == true {
            self.remote_provider_oauth_account_label =
                after["account_label"].as_str().map(str::to_owned);
            self.remote_provider_oauth_email = None;
            self.provider_session_id = None;
            self.session.provider_session_id = None;
            self.upstream_provider = None;
            self.status_detail = None;
        }
        self.invalidate_model_picker_cache();
    }
}

fn family(provider: &str) -> anyhow::Result<jcode_provider_core::AccountProviderKind> {
    jcode_provider_core::AccountProviderKind::from_key(provider).ok_or_else(|| {
        anyhow::anyhow!("Provider {provider} does not support saved account selection")
    })
}

pub(super) fn set_default_account(app: &mut App, provider: &str, label: &str) {
    match family(provider)
        .and_then(|kind| crate::auth::account_pins::set_default_saved_account(kind, label))
    {
        Ok(()) => {
            app.invalidate_model_picker_cache();
            app.push_display_message(DisplayMessage::system(format!(
                "Saved {label} as the {provider} default for new and unpinned windows."
            )));
        }
        Err(error) => app.push_display_message(DisplayMessage::error(format!(
            "Could not save default account: {error:#}"
        ))),
    }
}

pub(super) fn unpin_account(app: &mut App, provider: &str) {
    let gate = Arc::clone(&app.account_controls.generation);
    let mut generation = gate.lock().unwrap_or_else(|e| e.into_inner());
    let mut removed_pin = false;
    let result = family(provider).and_then(|kind| {
        let had_pin = app.provider.account_pin(kind).is_some()
            || app.session.account_pins.contains_key(kind.key());
        let result = crate::provider::account_routes::unpin_account(
            app.provider.as_ref(),
            &mut app.session,
            kind,
        );
        removed_pin = had_pin && result.is_ok();
        result
    });
    if removed_pin || matches!(result, Ok(true)) {
        *generation = generation.wrapping_add(1);
    }
    drop(generation);
    match result {
        Ok(active_oauth) => {
            if active_oauth {
                app.cancel_pending_provider_failover("Account selection changed");
                app.provider_session_id = None;
                app.session.provider_session_id = None;
                app.upstream_provider = None;
                app.status_detail = None;
                app.onboarding_auto_model_selection_active
                    .store(false, std::sync::atomic::Ordering::Release);
                app.set_context_limit_and_sync_budget(app.provider.context_window());
            }
            app.invalidate_model_picker_cache();
            match app.session.save() {
                Ok(()) => app.push_display_message(DisplayMessage::system(format!("Removed the {provider} account pin from this window."))),
                Err(error) => app.push_display_message(DisplayMessage::error(format!("Account unpinned for this window, but its saved state could not be updated: {error:#}"))),
            }
        }
        Err(error) => app.push_display_message(DisplayMessage::error(format!(
            "Could not unpin account: {error:#}"
        ))),
    }
}
