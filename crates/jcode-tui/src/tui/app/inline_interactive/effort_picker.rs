//! The second stage of `/model`. The original list is moved, not cloned, so
//! Escape restores its filter and exact selected route even on large catalogs.
use super::*;
use crate::tui::PickerModelVariant;
use jcode_provider_core::{ANTIGRAVITY_EFFORT_SUFFIXES, RouteReasoningOptions};

pub(in crate::tui::app) struct ModelEffortPicker {
    model_picker: InlineInteractiveState,
    entry: PickerEntry,
    waiting: bool,
    request_id: Option<u64>,
}

pub(super) fn collapse_antigravity_entries(entries: Vec<PickerEntry>) -> Vec<PickerEntry> {
    let mut result: Vec<PickerEntry> = Vec::with_capacity(entries.len());
    let mut groups: HashMap<(String, String, String), usize> = HashMap::new();
    for mut entry in entries {
        let Some(route) = entry.active_option() else {
            result.push(entry);
            continue;
        };
        let variant = (crate::provider::ModelRouteApiMethod::parse(&route.api_method)
            == crate::provider::ModelRouteApiMethod::AntigravityHttps)
            .then(|| jcode_provider_core::split_antigravity_model_effort(&entry.name))
            .flatten();
        let Some((base, effort)) = variant else {
            result.push(entry);
            continue;
        };
        let key = (base.to_string(), route.provider.clone(), route.api_method.clone());
        let choice = PickerModelVariant { model: entry.name.clone(), effort, available: route.available };
        if let Some(&index) = groups.get(&key) {
            let combined = &mut result[index];
            let PickerAction::ModelVariants(mut variants) = std::mem::replace(&mut combined.action, PickerAction::Model) else {
                unreachable!("only variant groups are indexed");
            };
            if (choice.available && !combined.active_option().is_some_and(|r| r.available))
                || (choice.available && entry.is_current)
            {
                combined.options = entry.options;
            }
            combined.is_current |= entry.is_current;
            combined.is_default |= entry.is_default;
            combined.is_favorite |= entry.is_favorite;
            combined.usage_score = combined.usage_score.saturating_add(entry.usage_score);
            variants.push(choice);
            combined.action = PickerAction::ModelVariants(variants);
        } else {
            entry.name = key.0.clone();
            entry.action = PickerAction::ModelVariants(vec![choice]);
            groups.insert(key, result.len());
            result.push(entry);
        }
    }
    result
}

/// Assignment pickers pin a concrete model id, not the coordinator's effort.
pub(super) fn expand_antigravity_assignments(entries: Vec<PickerEntry>) -> Vec<PickerEntry> {
    entries.into_iter().flat_map(|entry| {
        let PickerAction::ModelVariants(variants) = &entry.action else {
            return vec![entry];
        };
        variants.iter().map(|variant| {
            let mut exact = entry.clone();
            exact.name = variant.model.clone();
            exact.action = PickerAction::Model;
            if let Some(route) = exact.active_option_mut() {
                route.available = variant.available;
            }
            exact
        }).collect()
    }).collect()
}

fn encoded_options(variants: &[PickerModelVariant]) -> RouteReasoningOptions {
    let levels = ANTIGRAVITY_EFFORT_SUFFIXES.iter().copied().filter(|level| {
        variants.iter().any(|v| v.available && v.effort == *level)
    });
    RouteReasoningOptions::new(levels, Some("low"))
}

pub(super) fn default_model_id(entry: &PickerEntry) -> String {
    if let PickerAction::ModelVariants(variants) = &entry.action {
        let options = encoded_options(variants);
        if let Some(level) = options.recommended.as_ref().or_else(|| options.levels.first())
            && let Some(variant) = variants.iter().find(|v| v.available && v.effort == level)
        {
            return variant.model.clone();
        }
    }
    model_entry_base_name(entry)
}

impl App {
    pub(super) fn select_model_picker_entry(&mut self, mut entry: PickerEntry) {
        let Some(route) = entry.active_option() else { return };
        if let PickerAction::ModelVariants(variants) = &entry.action {
            let options = encoded_options(variants);
            if options.levels.len() < 2 {
                if let Some(variant) = variants.iter().find(|v| v.available) {
                    self.apply_model_picker_entry(&entry, &variant.model, None, Some(variant.effort));
                }
            } else {
                self.open_model_effort_picker(entry, Some(options));
            }
            return;
        }
        // Honor legacy explicitly-qualified rows that may come from another
        // caller, but runtime model catalog entries are never effort-expanded.
        if entry.effort.is_some() {
            let name = model_entry_base_name(&entry);
            let effort = entry.effort.take();
            self.apply_model_picker_entry(&entry, &name, effort.as_deref(), effort.as_deref());
            return;
        }
        use crate::provider::ModelRouteApiMethod as Method;
        let can_configure = matches!(Method::parse(&route.api_method),
            Method::ClaudeOAuth | Method::AnthropicApiKey | Method::OpenAIOAuth |
            Method::OpenAIApiKey | Method::OpenRouter | Method::OpenAiCompatible { .. } | Method::Copilot);
        if !can_configure {
            self.apply_model_picker_entry(&entry, &entry.name, None, None);
        } else if self.is_remote {
            self.open_model_effort_picker(entry, None);
        } else {
            let options = self.provider.route_reasoning_options(&picker_route_selection(&entry, route));
            self.open_model_effort_picker(entry, Some(options));
        }
    }

    fn open_model_effort_picker(&mut self, entry: PickerEntry, options: Option<RouteReasoningOptions>) {
        let Some(model_picker) = self.inline_interactive_state.take() else { return };
        self.model_effort_picker = Some(ModelEffortPicker {
            model_picker,
            entry: entry.clone(),
            waiting: options.is_none(),
            request_id: None,
        });
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Effort,
            entries: vec![entry],
            filtered: Vec::new(),
            selected: 0,
            column: 0,
            filter: String::new(),
            preview: false,
        });
        if let Some(options) = options {
            self.finish_model_effort_options(None, options);
        }
    }

    pub(in crate::tui::app) fn pending_model_effort_query(&self) -> Option<crate::provider::RouteSelection> {
        if self.inline_interactive_state.as_ref()?.kind != PickerKind::Effort { return None; }
        let stage = self.model_effort_picker.as_ref()?;
        (stage.waiting && stage.request_id.is_none()).then(|| {
            picker_route_selection(&stage.entry, stage.entry.active_option().expect("selected route"))
        })
    }

    pub(in crate::tui::app) fn mark_model_effort_query_sent(&mut self, id: u64) {
        if let Some(stage) = self.model_effort_picker.as_mut() {
            stage.request_id = Some(id);
        }
    }

    pub(in crate::tui::app) fn finish_model_effort_options(&mut self, id: Option<u64>, options: RouteReasoningOptions) -> bool {
        let Some(picker) = self.inline_interactive_state.as_mut().filter(|p| p.kind == PickerKind::Effort) else { return false };
        let Some(stage) = self.model_effort_picker.as_mut().filter(|s| s.request_id == id) else { return false };
        if id.is_some() && !stage.waiting { return false; }
        stage.waiting = false;
        let options = RouteReasoningOptions::new(options.levels.iter().map(String::as_str), options.recommended.as_deref());
        if options.levels.len() < 2 {
            let stage = self.model_effort_picker.take().expect("active effort stage");
            self.inline_interactive_state = Some(stage.model_picker);
            let single = (options.levels.len() == 1).then(|| options.levels[0].as_str());
            self.apply_model_picker_entry(&stage.entry, &stage.entry.name, single, single);
            return true;
        }
        let entry = &stage.entry;
        let route = entry.active_option().expect("selected route");
        let default = options.recommended.as_deref().or_else(|| {
            ["low", "medium"].into_iter().find(|level| options.levels.iter().any(|valid| valid == level))
        }).unwrap_or(&options.levels[0]);
        let current_model = if self.is_remote {
            self.remote_provider_model.clone().unwrap_or_default()
        } else {
            self.provider.model()
        };
        let current = entry.is_current.then(|| {
            if let PickerAction::ModelVariants(variants) = &entry.action
                && let Some(variant) = variants.iter().find(|v| v.model == current_model)
            {
                return Some(variant.effort.to_string());
            }
            if self.is_remote {
                self.remote_reasoning_effort.clone()
            } else {
                self.provider.reasoning_effort()
            }
        }).flatten();
        let last = last_model_picker_effort(&entry.name, route, &options.levels);
        let selected = current.as_deref().and_then(|level| options.levels.iter().position(|v| v == level))
            .or_else(|| last.as_deref().and_then(|level| options.levels.iter().position(|v| v == level)))
            .or_else(|| options.levels.iter().position(|v| v == default)).unwrap_or(0);
        picker.entries = options.levels.iter().map(|level| {
            let mut row = entry.clone();
            row.action = PickerAction::Model;
            row.effort = Some(level.clone());
            row.is_current = current.as_ref() == Some(level);
            row.is_default = level == default;
            row
        }).collect();
        picker.filtered = (0..picker.entries.len()).collect();
        picker.selected = selected;
        true
    }

    pub(super) fn handle_model_effort_key(&mut self, key: KeyCode) {
        let Some(picker) = self.inline_interactive_state.as_mut() else { return };
        match key {
            KeyCode::Esc => {
                self.inline_interactive_state = self.model_effort_picker.take().map(|stage| stage.model_picker);
            }
            KeyCode::Up | KeyCode::Char('k') => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => picker.selected = (picker.selected + 1).min(picker.filtered.len().saturating_sub(1)),
            KeyCode::Home | KeyCode::PageUp => picker.selected = 0,
            KeyCode::End | KeyCode::PageDown => picker.selected = picker.filtered.len().saturating_sub(1),
            KeyCode::Enter => {
                let Some(effort) = picker.selected_entry_index().and_then(|i| picker.entries[i].effort.clone()) else { return };
                let Some(stage) = self.model_effort_picker.take() else { return };
                self.inline_interactive_state = Some(stage.model_picker);
                if let PickerAction::ModelVariants(variants) = &stage.entry.action {
                    if let Some(variant) = variants.iter().find(|v| v.available && v.effort == effort) {
                        self.apply_model_picker_entry(&stage.entry, &variant.model, None, Some(&effort));
                    }
                } else {
                    self.apply_model_picker_entry(&stage.entry, &stage.entry.name, Some(&effort), Some(&effort));
                }
            }
            _ => {}
        }
    }
}
