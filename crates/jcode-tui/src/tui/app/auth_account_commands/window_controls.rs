use super::*;

#[derive(Default)]
pub(in crate::tui::app) struct WindowAccountControls {
    pub(in crate::tui::app) generation: Arc<std::sync::Mutex<u64>>,
    pub(in crate::tui::app) pending_switch: Option<u64>,
    pending_unpin: Option<(u64, u64, Option<String>, String)>,
}

impl App {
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
    let result = family(provider).and_then(|kind| {
        crate::provider::account_routes::unpin_account(
            app.provider.as_ref(),
            &mut app.session,
            kind,
        )
    });
    if matches!(result, Ok(true)) {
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
