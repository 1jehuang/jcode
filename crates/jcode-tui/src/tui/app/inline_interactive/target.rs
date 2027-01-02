//! Ctrl+T assignment targets for the runtime `/model` picker.
//!
//! `cycle_model_picker_target` handles the chord, and Enter dispatches
//! through `apply_model_picker_target_selection` to the shared
//! default/agent-model persistence helpers so Ctrl+O, `/agents`, and the
//! target paths write through one implementation each.

use super::*;

impl App {
    /// Cycle the `/model` picker's assignment target: Current -> Default ->
    /// Swarm -> Memory -> Current. Consumed by the Ctrl+T chord while a runtime
    /// model picker is open, shadowing the global queue-mode toggle only for
    /// as long as that picker stays open.
    pub(super) fn cycle_model_picker_target(&mut self) {
        let next = self.model_picker_target.next();
        self.model_picker_target = next;
        self.set_status_notice(format!(
            "Model target → {} · Enter applies it, Ctrl+T cycles",
            next.label()
        ));
    }

    /// Cycle the save scope for the runtime picker's Swarm and Memory targets:
    /// session (this session's override) then global (config, all sessions).
    /// Consumed by Ctrl+G while a runtime model picker is open with a
    /// scope-sensitive target, mirroring the `/agents` view's toggle.
    pub(super) fn cycle_model_picker_save_scope(&mut self) {
        self.agent_models_global_scope = !self.agent_models_global_scope;
        self.set_status_notice(format!(
            "Saving for {} · Ctrl+G switches",
            self.model_picker_save_scope_label()
        ));
    }

    /// Short scope label shared by the toggle notice and the save messages.
    pub(super) fn model_picker_save_scope_label(&self) -> &'static str {
        if self.agent_models_global_scope {
            "global"
        } else {
            "session"
        }
    }

    /// Whether Enter should apply the highlighted entry to a non-Current
    /// target in the currently open runtime model picker.
    pub(super) fn model_picker_target_dispatch_ready(picker: &InlineInteractiveState) -> bool {
        picker_is_runtime_model_picker(picker) && !picker.filtered.is_empty()
    }

    /// Why `entry` cannot be written to `target`, or None when it can.
    ///
    /// Shared by the picker's Enter dispatch and by Ctrl+O so both refuse the
    /// same rows for the same stated reason. The loading placeholder is refused
    /// here because the catalog has not answered yet: saving it wrote
    /// `Loading models…` into the config as if it were a model id.
    pub(super) fn model_picker_target_rejection(
        target: ModelPickerTarget,
        entry: &PickerEntry,
    ) -> Option<String> {
        let route = entry.options.get(entry.selected_option);
        if route.is_some_and(|route| {
            super::placeholder_routes::is_placeholder_route_method(&route.api_method)
        }) {
            return Some(format!(
                "{} - the model list is still loading · try again in a few seconds",
                entry.name
            ));
        }
        // Picking a model the user cannot authenticate would save a default the
        // next turn cannot run, so refuse it here the same way the Current path
        // refuses unavailable routes. Like Current, name the credential fix
        // instead of only echoing the raw provider detail.
        if !route.is_some_and(|route| route.available) {
            let route = route.expect("checked above");
            let detail = route.detail.trim();
            let detail = if detail.is_empty() {
                "not available"
            } else {
                detail
            };
            if crate::tui::app::model_context::route_detail_needs_login(detail) {
                return Some(format!(
                    "{} - {} · run /login to add credentials",
                    entry.name, detail
                ));
            }
            return Some(format!("{} - {}", entry.name, detail));
        }
        // Memory extraction only works on OpenAI/Claude routes, the same
        // predicate `open_agent_model_picker` retains rows with. Refuse the row
        // instead of saving a model the extractor cannot use.
        if target == ModelPickerTarget::Memory && !memory_target_supports_entry(entry) {
            return Some(
                "Memory extraction needs an OpenAI or Claude model · pick another row".to_string(),
            );
        }
        None
    }

    /// Apply the highlighted picker entry to `self.model_picker_target` when
    /// it is not Current. Returns true when the key press was consumed, so the
    /// caller skips the default `match entry.action` fallthrough.
    ///
    /// This runs before the Current path's column walk on purpose. The walk only
    /// changes display state, and it returned early, so picking a multi-route
    /// model for the default, swarm, or memory target used to need three Enters
    /// while one Enter did nothing visible.
    pub(super) fn apply_model_picker_target_selection(&mut self) -> bool {
        if self.model_picker_target == ModelPickerTarget::Current {
            return false;
        }
        let ready = self
            .inline_interactive_state
            .as_ref()
            .is_some_and(Self::model_picker_target_dispatch_ready);
        if !ready {
            return false;
        }
        let entry = self
            .inline_interactive_state
            .as_ref()
            .and_then(|picker| picker.selected_entry())
            .filter(|entry| matches!(entry.action, PickerAction::Model))
            .cloned();
        let Some(entry) = entry else {
            return false;
        };
        if let Some(rejection) =
            Self::model_picker_target_rejection(self.model_picker_target, &entry)
        {
            self.set_status_notice(rejection);
            return true;
        }
        match self.model_picker_target {
            ModelPickerTarget::Default => {
                if self.is_remote {
                    self.stage_remote_default_target(&entry);
                } else {
                    self.set_selected_model_as_default(&entry);
                }
                true
            }
            ModelPickerTarget::Swarm => {
                if self.is_remote {
                    self.stage_remote_agent_target(AgentModelTarget::Swarm, &entry);
                } else {
                    self.save_selected_agent_target(AgentModelTarget::Swarm, &entry, false);
                }
                true
            }
            ModelPickerTarget::Memory => {
                if self.is_remote {
                    self.stage_remote_agent_target(AgentModelTarget::Memory, &entry);
                } else {
                    self.save_selected_agent_target(AgentModelTarget::Memory, &entry, false);
                }
                true
            }
            ModelPickerTarget::Current => false,
        }
    }

    /// Stage a Swarm/Memory target over SSH. The client cannot persist the
    /// server's agent defaults, and the picker handler has no connection, so
    /// this records the request for the remote event loop to send. Reaching
    /// this from a non-remote session would be a bug. The save is only
    /// confirmed when the server acks with AgentModelsChanged.
    pub(super) fn stage_remote_agent_target(
        &mut self,
        target: AgentModelTarget,
        entry: &PickerEntry,
    ) {
        let slug = agent_model_target_slug(target).to_string();
        let spec = model_entry_saved_spec(entry);
        let global = self.agent_models_global_scope;
        self.pending_agent_model_selection = Some((slug, Some(spec.clone()), global));
        self.inline_interactive_state = None;
        let label = agent_model_target_label(target);
        self.push_display_message(DisplayMessage::system(format!(
            "Setting {} model to `{}` · asking the server",
            label, spec
        )));
        self.set_status_notice(format!("{} → {} · waiting for the server", label, spec));
    }

    /// Stage the Default target over SSH. The client's config is not the file
    /// new sessions read, and the protocol has no default-only request:
    /// SetModel/SetRoute are the only carriers of `persist_default`. Staging a
    /// route lets the remote event loop send SetRoute with persist_default=true,
    /// which persists the server default and also activates the model here.
    /// `explicit_default` marks this as an explicit default-save action, not
    /// an automatic switch-save, so the server writes the config even when
    /// `persist_model_switch=false` would skip automatic saves.
    pub(super) fn stage_remote_default_target(&mut self, entry: &PickerEntry) {
        let Some(route) = entry.options.get(entry.selected_option) else {
            self.set_status_notice("This row has no provider route to persist");
            return;
        };
        // The effort variant (e.g. "gpt-5.5 (high)") must survive the save:
        // `picker_route_selection` uses the effort-stripped base name, and
        // unlike the Current target this path never staged the effort for the
        // follow-up request. Stage it like the Current target so the remote
        // dispatcher forwards it right after the route switch and the server
        // applies the chosen effort to the live session too.
        if let Some(effort) = entry.effort.as_deref() {
            self.pending_reasoning_effort = Some(effort.to_string());
        }
        self.pending_route_selection = Some(picker_route_selection(entry, route));
        self.pending_explicit_default_save = true;
        // One closure signal for every successful target save.
        self.inline_interactive_state = None;
        self.push_display_message(DisplayMessage::system(format!(
            "Default (remote) → {}: asking the server to save its default model, and active in this session too",
            model_entry_saved_spec(entry)
        )));
        self.set_status_notice(format!(
            "Default (remote) → {}",
            model_entry_base_name(entry)
        ));
    }

    /// Persist the highlighted model as `provider.default_model` (+ its effort
    /// variant) for future sessions. Shared by Ctrl+O and the picker's Default
    /// target so both write through one code path.
    pub(super) fn set_selected_model_as_default(&mut self, entry: &PickerEntry) {
        let route = entry.options.get(entry.selected_option);

        let bare_name = model_entry_base_name(entry);
        let entry_effort = entry.effort.clone();

        let (model_spec, provider_key) = if let Some(r) = route {
            let selection = crate::provider::MultiProvider::default_model_selection_from_route(
                &bare_name,
                &r.api_method,
                &r.provider,
            );
            (selection.model_spec, selection.provider_key)
        } else {
            (bare_name.clone(), None)
        };

        let notice = format!(
            "Default → {} via {}",
            model_spec,
            provider_key.as_deref().unwrap_or("auto")
        );

        match crate::config::Config::set_default_model(Some(&model_spec), provider_key.as_deref()) {
            Ok(()) => {
                // An explicit save is newer than any debounced write from a
                // recent switch; cancel it so the flush cannot restore the
                // older choice over this one.
                self.pending_model_config_persist = None;
                // One closure signal for every successful target save: the
                // picker closes, exactly like the Swarm and Memory targets.
                self.inline_interactive_state = None;
                // Persist the effort variant the user picked, so an
                // effort-qualified entry (e.g. "Claude Opus 5 (high)") survives
                // restarts instead of silently dropping the effort (issue #675).
                if let Some(effort) = entry_effort.as_deref() {
                    let save_result = match provider_key.as_deref() {
                        Some("claude-oauth") | Some("claude-api") => Some(
                            crate::config::Config::set_anthropic_reasoning_effort(Some(effort)),
                        ),
                        Some("openai-oauth") | Some("openai-api") => Some(
                            crate::config::Config::set_openai_reasoning_effort(Some(effort)),
                        ),
                        _ => None,
                    };
                    if let Some(Err(e)) = save_result {
                        self.push_display_message(DisplayMessage::error(format!(
                            "Saved default model, but failed to save effort: {}",
                            e
                        )));
                    }
                }
                self.invalidate_model_picker_cache();
                if let Some(ref mut picker) = self.inline_interactive_state {
                    for entry in &mut picker.entries {
                        entry.is_default = false;
                    }
                    if let Some(index) = picker
                        .entries
                        .iter()
                        .position(|candidate| candidate.name == entry.name)
                    {
                        picker.entries[index].is_default = true;
                    }
                }
                self.push_display_message(DisplayMessage::system(format!(
                    "Saved default model: {} via {}. This affects future sessions.",
                    model_spec,
                    provider_key.as_deref().unwrap_or("auto")
                )));
                self.set_status_notice(notice)
            }
            Err(e) => self.set_status_notice(format!("Failed to save default: {}", e)),
        }
    }

    /// Save `entry` as the given `/agents` target's model, honoring the current
    /// scope (global config vs session override). Shared by the `/agents`
    /// picker's AgentModelChoice rows and the runtime `/model` picker's
    /// Swarm/Memory targets so both write through one code path.
    pub(super) fn save_selected_agent_target(
        &mut self,
        target: AgentModelTarget,
        entry: &PickerEntry,
        clear_override: bool,
    ) {
        self.inline_interactive_state = None;
        let spec = (!clear_override).then(|| model_entry_saved_spec(entry));
        let result = if self.is_remote {
            // The server owns both scopes in remote mode: global defaults go to
            // its config, not this client's. Only AgentModelsChanged confirms
            // persistence. Generic Ack is sent by the server before request
            // dispatch. The remote paths call `stage_remote_agent_target`
            // instead of this, so reaching here would be a bug.
            return;
        } else if self.agent_models_global_scope {
            save_agent_model_override(target, spec.as_deref())
        } else {
            self.session
                .set_agent_model_override(agent_model_target_slug(target), spec)
                .and_then(|()| self.session.save_prepared())
        };
        match result {
            Ok(()) => {
                let label = format!(
                    "{} [{}]",
                    agent_model_target_label(target),
                    if self.agent_models_global_scope {
                        "global"
                    } else {
                        "session"
                    }
                );
                if clear_override {
                    self.push_display_message(DisplayMessage::system(format!(
                        "{} model override cleared. Using default `{}`.",
                        label,
                        agent_model_default_summary(target, self)
                    )));
                    self.set_status_notice(format!("{} model: inherit", label));
                } else {
                    let spec = model_entry_saved_spec(entry);
                    self.push_display_message(DisplayMessage::system(format!(
                        "Saved {} model override: `{}`.",
                        label, spec
                    )));
                    self.set_status_notice(format!("{} model → {}", label, spec));
                }
            }
            Err(error) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Failed to save {} model override: {}",
                    agent_model_target_label(target),
                    error
                )));
                self.set_status_notice("Agent model save failed");
            }
        }
    }
}
