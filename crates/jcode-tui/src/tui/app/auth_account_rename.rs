use super::*;

pub(super) fn parse_rename_names(value: &str) -> Result<(String, String), String> {
    let names = if value.starts_with('[') {
        let [old, new] = serde_json::from_str::<[String; 2]>(value)
            .map_err(|_| "Expected account names as [\"old name\", \"new name\"]".to_owned())?;
        (old, new)
    } else {
        let (old, new) = value.split_once(" => ").ok_or_else(|| {
            "Usage: /account <claude|openai> rename <old label> => <new name>".to_owned()
        })?;
        (old.trim().into(), new.trim().into())
    };
    if names.0.is_empty() || names.1.is_empty() {
        return Err("Old and new account names are required".into());
    }
    Ok(names)
}

pub(super) fn rename_account_local(app: &mut App, provider_id: &str, label: &str, new_label: &str) {
    match crate::auth::account_pins::rename_saved_account(provider_id, label, new_label) {
        Ok(renamed) => {
            crate::bus::Bus::global().publish_models_updated();
            let result = crate::provider::account_routes::follow_account_rename(
                app.provider.as_ref(),
                &mut app.session,
                provider_id,
                label,
                &renamed,
            )
            .and_then(|_| app.session.save());
            app.invalidate_model_picker_cache();
            if let Err(error) = result {
                app.push_display_message(DisplayMessage::error(format!(
                    "Account was renamed, but this session could not be saved: {error:#}"
                )));
            } else {
                app.push_display_message(DisplayMessage::system(format!(
                    "Renamed {provider_id} account {label} to {}.",
                    renamed.label
                )));
            }
        }
        Err(error) => app.push_display_message(DisplayMessage::error(format!(
            "Could not rename account: {error:#}"
        ))),
    }
}

impl App {
    pub(in crate::tui::app) fn apply_account_rename_result(&mut self, data: &serde_json::Value) {
        let data = &data["account_renamed"];
        let (Some(family), Some(old_label)) =
            (data["provider"].as_str(), data["old_label"].as_str())
        else {
            return;
        };
        let method = match family {
            "claude" => "claude-oauth",
            "openai" => "openai-oauth",
            _ => return,
        };
        let renamed: jcode_provider_core::AccountPin =
            match serde_json::from_value(data["pin"].clone()) {
                Ok(pin) => pin,
                Err(error) => {
                    crate::logging::warn(&format!(
                        "Invalid account rename acknowledgement: {error}"
                    ));
                    return;
                }
            };
        if renamed.record_id.as_deref().is_none_or(str::is_empty) || renamed.label.is_empty() {
            return;
        }
        let current = self.session.account_pins.get(family);
        let had_pin = current.is_some();
        let matching_pin = current.is_some_and(|pin| {
            renamed.record_id.is_some()
                && pin.record_id == renamed.record_id
                && !pin.identity.as_deref().is_some_and(|identity| {
                    identity.starts_with("id:") && renamed.identity.as_deref() != Some(identity)
                })
        });
        let provider_matches = match self
            .remote_provider_name
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("openai") => family == "openai",
            Some("claude" | "anthropic") => family == "claude",
            _ => false,
        };
        let displayed_old = provider_matches
            && self.remote_provider_oauth_account_label.as_deref() == Some(old_label);
        let pending_other_account = self.pending_account_switch_target.as_ref().is_some_and(|target| matches!(target,
            crate::tui::AccountPickerAction::Switch { provider_id, label } if provider_id != family || label != old_label));
        let old_route = format!("{method}@{old_label}");
        let active = data["active_route_renamed"].as_bool() == Some(true)
            && displayed_old
            && !pending_other_account
            && self
                .session
                .route_api_method
                .as_deref()
                .is_none_or(|route| route == old_route);
        if matching_pin || (!had_pin && active) {
            if self.session.route_api_method.as_deref() == Some(old_route.as_str())
                || (active && self.session.route_api_method.is_none())
            {
                let new_route = format!("{method}@{}", renamed.label);
                self.session.route_api_method = Some(new_route.clone());
                if self.session.provider_key.as_deref() == Some(old_route.as_str())
                    || (active && self.session.provider_key.is_none())
                {
                    self.session.provider_key = Some(new_route.clone());
                }
                if let Some(model) = self.session.model.as_mut()
                    && let Some(suffix) = model.strip_prefix(&format!("{old_route}:"))
                {
                    *model = format!("{new_route}:{suffix}");
                }
            }
            self.session
                .account_pins
                .insert(family.into(), renamed.clone());
        }
        if active && (matching_pin || !had_pin) {
            self.remote_provider_oauth_account_label = Some(renamed.label);
        }
        self.invalidate_model_picker_cache();
    }
}

#[cfg(test)]
#[path = "auth_account_rename_tests.rs"]
mod tests;
