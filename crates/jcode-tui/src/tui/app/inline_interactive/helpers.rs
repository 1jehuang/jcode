use super::*;
use crate::tui::{AgentModelTarget, PickerEntry, PickerOption};

pub(super) fn slash_command_preview_filter(input: &str, commands: &[&str]) -> Option<String> {
    let trimmed = input.trim_start();
    for command in commands {
        if let Some(rest) = trimmed.strip_prefix(command) {
            if rest.is_empty() {
                return Some(String::new());
            }
            if rest
                .chars()
                .next()
                .map(|ch| ch.is_whitespace())
                .unwrap_or(false)
            {
                return Some(rest.trim_start().to_string());
            }
        }
    }
    None
}

pub(super) fn catchup_candidates(
    current_session_id: &str,
) -> Vec<crate::tui::session_picker::SessionInfo> {
    session_picker::load_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.id != current_session_id && session.needs_catchup)
        .collect()
}

pub(super) fn catchup_queue_position(
    current_session_id: &str,
    session_id: &str,
) -> Option<(usize, usize)> {
    let candidates = catchup_candidates(current_session_id);
    let total = candidates.len();
    candidates
        .iter()
        .position(|session| session.id == session_id)
        .map(|idx| (idx + 1, total))
}

pub(super) fn agent_model_target_label(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Swarm => "Swarm / subagent",
        AgentModelTarget::Review => "Code review",
        AgentModelTarget::Judge => "Judge",
        AgentModelTarget::Memory => "Memory extraction",
        AgentModelTarget::Ambient => "Ambient",
    }
}

pub(super) fn agent_model_target_slug(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Swarm => "swarm",
        AgentModelTarget::Review => "review",
        AgentModelTarget::Judge => "judge",
        AgentModelTarget::Memory => "memory",
        AgentModelTarget::Ambient => "ambient",
    }
}

pub(super) fn agent_model_target_config_path(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Swarm => "agents.swarm_model",
        AgentModelTarget::Review => "autoreview.model",
        AgentModelTarget::Judge => "autojudge.model",
        AgentModelTarget::Memory => "agents.memory_model",
        AgentModelTarget::Ambient => "ambient.model",
    }
}

pub(super) fn load_agent_model_override(target: AgentModelTarget) -> Option<String> {
    let cfg = crate::config::Config::load();
    match target {
        AgentModelTarget::Swarm => cfg.agents.swarm_model,
        AgentModelTarget::Review => cfg.autoreview.model,
        AgentModelTarget::Judge => cfg.autojudge.model,
        AgentModelTarget::Memory => cfg.agents.memory_model,
        AgentModelTarget::Ambient => cfg.ambient.model,
    }
}

pub(super) fn save_agent_model_override(
    target: AgentModelTarget,
    model: Option<&str>,
) -> anyhow::Result<()> {
    let target = match target {
        AgentModelTarget::Swarm => "swarm",
        AgentModelTarget::Review => "review",
        AgentModelTarget::Judge => "judge",
        AgentModelTarget::Memory => "memory",
        AgentModelTarget::Ambient => "ambient",
    };
    crate::config::Config::set_agent_model_default(target, model)
}

pub(super) fn model_entry_base_name(entry: &PickerEntry) -> String {
    if entry.effort.is_some() {
        entry
            .name
            .rsplit_once(" (")
            .map(|(base, _)| base.to_string())
            .unwrap_or_else(|| entry.name.clone())
    } else {
        entry.name.clone()
    }
}

pub(super) fn openrouter_route_model_id(model: &str) -> String {
    crate::provider::openrouter_catalog_model_id(model).unwrap_or_else(|| model.to_string())
}

pub(super) fn picker_route_model_spec(entry: &PickerEntry, route: &PickerOption) -> String {
    if jcode_provider_core::oauth_account_label(&route.api_method).is_some() {
        return picker_route_selection(entry, route).routed_model_spec();
    }
    let bare_name = model_entry_base_name(entry);
    let api_method = crate::provider::ModelRouteApiMethod::parse(&route.api_method);
    match api_method {
        crate::provider::ModelRouteApiMethod::Copilot => format!("copilot:{}", bare_name),
        crate::provider::ModelRouteApiMethod::GrokBuild => {
            crate::provider::grok_build_model_spec(&bare_name)
        }
        crate::provider::ModelRouteApiMethod::ClaudeOAuth => {
            format!("claude-oauth:{}", bare_name)
        }
        crate::provider::ModelRouteApiMethod::AnthropicApiKey if route.provider == "Anthropic" => {
            format!("claude-api:{}", bare_name)
        }
        crate::provider::ModelRouteApiMethod::Cursor => format!("cursor:{}", bare_name),
        crate::provider::ModelRouteApiMethod::Bedrock => format!("bedrock:{}", bare_name),
        crate::provider::ModelRouteApiMethod::OpenAIApiKey => format!("openai-api:{}", bare_name),
        crate::provider::ModelRouteApiMethod::OpenAIOAuth => {
            format!("openai-oauth:{}", bare_name)
        }
        _ if route.provider == "Antigravity" => format!("antigravity:{}", bare_name),
        crate::provider::ModelRouteApiMethod::OpenAiCompatible { .. } => {
            if let Some(profile_id) = openai_compatible_profile_id_for_route(route) {
                format!("{}:{}", profile_id, bare_name)
            } else {
                bare_name
            }
        }
        crate::provider::ModelRouteApiMethod::OpenRouter if route.provider != "auto" => {
            // openrouter_route_model_id preserves an existing base@provider
            // pin; appending route.provider on top would double it.
            let model_id = openrouter_route_model_id(&bare_name);
            if model_id
                .rsplit_once('@')
                .is_some_and(|(_, pin)| !pin.trim().is_empty())
            {
                model_id
            } else {
                format!("{}@{}", model_id, route.provider)
            }
        }
        _ => bare_name,
    }
}

pub(super) fn picker_route_selection(
    entry: &PickerEntry,
    route: &PickerOption,
) -> crate::provider::RouteSelection {
    crate::provider::RouteSelection::from_model_route(&crate::provider::ModelRoute {
        model: model_entry_base_name(entry),
        provider: route.provider.clone(),
        api_method: route.api_method.clone(),
        available: route.available,
        detail: route.detail.clone(),
        usage: None,
        cheapness: None,
    })
}

pub(super) fn openai_compatible_profile_id_for_route(route: &PickerOption) -> Option<String> {
    match crate::provider::ModelRouteApiMethod::parse(&route.api_method) {
        crate::provider::ModelRouteApiMethod::OpenAiCompatible {
            profile_id: Some(profile_id),
        } => Some(profile_id),
        crate::provider::ModelRouteApiMethod::OpenAiCompatible { profile_id: None } => {
            crate::provider_catalog::openai_compatible_profile_id_for_display_name(&route.provider)
                .map(ToOwned::to_owned)
        }
        _ => None,
    }
}

pub(super) fn model_entry_saved_spec(entry: &PickerEntry) -> String {
    if entry.name == "inherit coordinator" {
        return "inherit".to_string();
    }
    let bare_name = model_entry_base_name(entry);
    let route = entry.options.get(entry.selected_option);
    if let Some(route) = route {
        picker_route_model_spec(entry, route)
    } else {
        bare_name
    }
}

pub(super) fn agent_model_inherit_fallback_label(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Memory => "extraction auto-select",
        AgentModelTarget::Swarm
        | AgentModelTarget::Review
        | AgentModelTarget::Judge
        | AgentModelTarget::Ambient => "provider default",
    }
}

pub(super) fn normalize_agent_model_summary(
    target: AgentModelTarget,
    summary: Option<String>,
) -> String {
    let fallback = agent_model_inherit_fallback_label(target);
    let Some(summary) = summary.map(|value| value.trim().to_string()) else {
        return fallback.to_string();
    };
    if summary.is_empty() {
        return fallback.to_string();
    }

    match summary.to_ascii_lowercase().as_str() {
        "unknown" | "(unknown)" | "unknown model" => fallback.to_string(),
        "(provider default)" => "provider default".to_string(),
        "sidecar auto-select" | "(sidecar auto-select)" | "(extraction auto-select)" => {
            "extraction auto-select".to_string()
        }
        _ => summary,
    }
}

pub(super) fn agent_model_default_summary(target: AgentModelTarget, app: &App) -> String {
    let summary = match target {
        AgentModelTarget::Swarm => load_agent_model_override(target)
            .or_else(|| app.session.subagent_model.clone())
            .or_else(|| Some(app.provider.model())),
        AgentModelTarget::Review => load_agent_model_override(target)
            .or_else(|| super::commands::preferred_one_shot_review_override().map(|(m, _)| m))
            .or_else(|| app.session.model.clone())
            .or_else(|| Some(app.provider.model())),
        AgentModelTarget::Judge => load_agent_model_override(target)
            .or_else(|| super::commands::preferred_one_shot_review_override().map(|(m, _)| m))
            .or_else(|| app.session.model.clone())
            .or_else(|| Some(app.provider.model())),
        AgentModelTarget::Memory => load_agent_model_override(target),
        AgentModelTarget::Ambient => load_agent_model_override(target),
    };

    normalize_agent_model_summary(target, summary)
}

impl App {
    pub(in crate::tui::app) fn picker_fuzzy_score(pattern: &str, text: &str) -> Option<i32> {
        jcode_fuzzy::fuzzy_score_tokens(pattern, text)
    }

    pub(in crate::tui::app) fn is_login_starter_entry(entry: &crate::tui::PickerEntry) -> bool {
        match entry.action {
            crate::tui::PickerAction::AutoApiKey
            | crate::tui::PickerAction::ExpandLoginProviders => true,
            crate::tui::PickerAction::Login(provider) => matches!(
                provider.target,
                crate::provider_catalog::LoginProviderTarget::OpenAi
                    | crate::provider_catalog::LoginProviderTarget::Claude
                    | crate::provider_catalog::LoginProviderTarget::Antigravity
                    | crate::provider_catalog::LoginProviderTarget::Gemini
                    | crate::provider_catalog::LoginProviderTarget::AutoImport
            ),
            crate::tui::PickerAction::Account(_) => false,
            _ => true,
        }
    }

    pub(in crate::tui::app) fn apply_inline_interactive_filter(
        picker: &mut InlineInteractiveState,
    ) {
        if picker.filter.is_empty() {
            let collapsed_login = picker.kind == crate::tui::PickerKind::Login
                && picker.entries.iter().any(|entry| {
                    matches!(entry.action, crate::tui::PickerAction::ExpandLoginProviders)
                });
            if collapsed_login {
                picker.filtered = picker
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| Self::is_login_starter_entry(entry).then_some(i))
                    .collect();
            } else {
                picker.filtered = (0..picker.entries.len()).collect();
            }
        } else {
            let query = picker.filter.trim();
            // Prepare the query once per keystroke instead of re-parsing and
            // re-lowercasing it for every entry.
            let prepared = jcode_fuzzy::PreparedTokenQuery::new(&picker.filter);
            let query_words: Vec<String> =
                query.split_whitespace().map(|w| w.to_lowercase()).collect();
            let mut scored: Vec<(usize, bool, i32)> = picker
                .entries
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    if matches!(m.action, crate::tui::PickerAction::ExpandLoginProviders) {
                        return None;
                    }
                    let filter_text = picker.filter_text(m);
                    prepared.score(&filter_text).map(|s| {
                        // Usage and recommendation only nudge ranking. They
                        // must never outweigh match quality, otherwise a
                        // frequently used model that loosely matches the
                        // query buries the model the user is typing.
                        let usage_bonus = (m.usage_score / 10).min(30) as i32;
                        let name_lower = m.name.to_lowercase();
                        let literal_name_bonus =
                            if query_words.iter().all(|w| name_lower.contains(w.as_str())) {
                                80
                            } else {
                                0
                            };
                        let bonus =
                            usage_bonus + literal_name_bonus + if m.recommended { 5 } else { 0 };
                        (
                            i,
                            m.name.eq_ignore_ascii_case(query),
                            s.saturating_add(bonus),
                        )
                    })
                })
                .collect();
            scored.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then(b.2.cmp(&a.2))
                    .then(
                        picker.entries[a.0]
                            .recommendation_rank
                            .cmp(&picker.entries[b.0].recommendation_rank),
                    )
                    .then(picker.entries[a.0].name.cmp(&picker.entries[b.0].name))
            });
            picker.filtered = scored.into_iter().map(|(i, _, _)| i).collect();
        }
        if picker.filtered.is_empty() {
            picker.selected = 0;
        } else {
            picker.selected = picker.selected.min(picker.filtered.len() - 1);
        }
    }

    pub(in crate::tui::app) fn tab_complete_inline_interactive_filter(
        picker: &mut InlineInteractiveState,
    ) {
        if picker.filtered.is_empty() {
            return;
        }
        if picker.filtered.len() == 1 {
            let name = picker.entries[picker.filtered[0]].name.clone();
            picker.filter = name;
            Self::apply_inline_interactive_filter(picker);
            return;
        }
        let names: Vec<&str> = picker
            .filtered
            .iter()
            .map(|&i| picker.entries[i].name.as_str())
            .collect();
        let first = names[0].to_lowercase();
        let first_chars: Vec<char> = first.chars().collect();
        let mut prefix_len = first_chars.len();
        for name in names.iter().skip(1) {
            let lower = (*name).to_lowercase();
            let chars: Vec<char> = lower.chars().collect();
            let mut common = 0;
            for (a, b) in first_chars.iter().zip(chars.iter()) {
                if a == b {
                    common += 1;
                } else {
                    break;
                }
            }
            prefix_len = prefix_len.min(common);
        }
        if prefix_len > picker.filter.len() {
            let first_original = &picker.entries[picker.filtered[0]].name;
            picker.filter = first_original[..prefix_len].to_string();
            Self::apply_inline_interactive_filter(picker);
        }
    }
}

/// Check whether a model entry matches the persisted memory model.
/// The marker is stored as the routed spec (`copilot:gpt-5.6-luna`), but
/// plain entries can match a legacy bare-name marker too.
pub(super) fn model_is_memory_model(
    store: &MemoryModelStore,
    name: &str,
    effort: Option<&str>,
    route: Option<&PickerOption>,
) -> bool {
    let Some(memory_model) = store.model() else {
        return false;
    };
    let base_name = name.trim();
    // The Alt+M marker is saved as the routed spec (`copilot:gpt-5.6-luna`),
    // so the badge comparison must use the same routed form. Plain entries
    // without a route fall back to the legacy bare-name match.
    if let Some(route) = route {
        let entry = PickerEntry {
            name: name.to_string(),
            options: vec![route.clone()],
            action: PickerAction::Model,
            selected_option: 0,
            is_current: false,
            is_default: false,
            is_favorite: false,
            is_memory_model: false,
            recommended: false,
            recommendation_rank: usize::MAX,
            usage_score: 0,
            old: false,
            created_date: None,
            effort: effort.map(str::to_string),
        };
        if memory_model == model_entry_saved_spec(&entry) {
            return true;
        }
    }
    if let Some(eff) = effort {
        let display_with_effort = format!("{} ({})", base_name, eff);
        memory_model == base_name || memory_model == display_with_effort.as_str()
    } else {
        memory_model == base_name
    }
}

/// Re-badge every open picker entry from the saved memory model so switching
/// or clearing the marker retires the old badge too; cache invalidation alone
/// does not rebuild an open picker. (Greptile 4835005690)
pub(super) fn refresh_open_picker_memory_badges(app: &mut App) {
    let Some(picker) = app.inline_interactive_state.as_mut() else {
        return;
    };
    let store = load_memory_model_store();
    for entry in picker.entries.iter_mut() {
        if matches!(entry.action, PickerAction::Model) {
            let name = entry.name.clone();
            let route = entry.options.get(entry.selected_option);
            entry.is_memory_model =
                model_is_memory_model(&store, &name, entry.effort.as_deref(), route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{PickerAction, PickerEntry, PickerOption};

    #[test]
    fn memory_model_picker_describes_extraction_not_recall() {
        let target = AgentModelTarget::Memory;
        assert_eq!(agent_model_target_label(target), "Memory extraction");
        assert_eq!(
            agent_model_target_config_path(target),
            "agents.memory_model"
        );
        assert_eq!(agent_model_target_slug(target), "memory");
        for summary in [
            None,
            Some(""),
            Some("unknown"),
            Some("(sidecar auto-select)"),
        ] {
            assert_eq!(
                normalize_agent_model_summary(target, summary.map(str::to_string)),
                "extraction auto-select"
            );
        }
    }

    fn entry(model: &str, route: PickerOption) -> PickerEntry {
        PickerEntry {
            name: model.to_string(),
            options: vec![route],
            action: PickerAction::Model,
            selected_option: 0,
            is_current: false,
            is_default: false,
            is_favorite: false,
            is_memory_model: false,
            recommended: false,
            recommendation_rank: 0,
            usage_score: 0,
            old: false,
            created_date: None,
            effort: None,
        }
    }

    fn route(provider: &str, api_method: &str) -> PickerOption {
        PickerOption {
            provider: provider.to_string(),
            api_method: api_method.to_string(),
            available: true,
            detail: String::new(),
            estimated_reference_cost_micros: None,
        }
    }

    #[test]
    fn saved_account_picker_specs_preserve_exact_account_and_effort() {
        for (provider, base, model) in [
            ("Anthropic", "claude-oauth", "claude-sonnet-4-6"),
            ("OpenAI", "openai-oauth", "gpt-5.5"),
        ] {
            for label in ["work", "personal", "research"] {
                let option = route(provider, &format!("{base}@{label}"));
                let mut entry = entry(model, option.clone());
                entry.name = format!("{model} (high)");
                entry.effort = Some("high".into());
                let expected = format!("{base}@{label}:{model}");
                assert_eq!(picker_route_model_spec(&entry, &option), expected);
                assert_eq!(model_entry_saved_spec(&entry), expected);
                assert_eq!(
                    picker_route_selection(&entry, &option).account_label(),
                    Some(label)
                );
            }
        }
    }

    #[test]
    fn model_picker_specs_preserve_provider_and_openai_auth_state_space() {
        for (model, route, expected) in [
            (
                "gpt-5.5",
                route("OpenAI", "openai-oauth"),
                "openai-oauth:gpt-5.5",
            ),
            (
                "gpt-5.5",
                route("OpenAI", "openai-api-key"),
                "openai-api:gpt-5.5",
            ),
            (
                "claude-opus-4-6",
                route("Anthropic", "claude-oauth"),
                "claude-oauth:claude-opus-4-6",
            ),
            (
                "claude-opus-4-6",
                route("Anthropic", "claude-api"),
                "claude-api:claude-opus-4-6",
            ),
            (
                "glm-51-nvfp4",
                route("Comtegra GPU Cloud", "openai-compatible:comtegra"),
                "comtegra:glm-51-nvfp4",
            ),
            (
                "claude-sonnet-4-6",
                route("Copilot", "copilot"),
                "copilot:claude-sonnet-4-6",
            ),
            (
                "grok-4.6",
                route("Grok Build", "grok-build-acp"),
                "grok-build:grok-4.6",
            ),
            (
                "grok-build:grok-4.6",
                route("Grok Build", "grok-build-acp"),
                "grok-build:grok-4.6",
            ),
        ] {
            let entry = entry(model, route.clone());
            assert_eq!(picker_route_model_spec(&entry, &route), expected);
        }
    }

    #[test]
    fn model_picker_route_selection_preserves_runtime_key() {
        let route = route("NVIDIA NIM", "openai-compatible:nvidia-nim");
        let entry = entry("nvidia/example", route.clone());
        let selection = picker_route_selection(&entry, &route);
        assert_eq!(selection.model, "nvidia/example");
        assert_eq!(selection.provider_label, "NVIDIA NIM");
        assert_eq!(selection.api_method, "openai-compatible:nvidia-nim");
        assert_eq!(
            selection.runtime_key,
            crate::provider::RuntimeKey::OpenAiCompatible {
                profile_id: Some("nvidia-nim".to_string())
            }
        );
    }

    #[test]
    fn model_picker_grok_build_route_selection_is_wire_safe() {
        let route = route("Grok Build", "grok-build-acp");
        let entry = entry("grok-build:grok-4.6", route.clone());
        let selection = picker_route_selection(&entry, &route);
        assert_eq!(
            selection.runtime_key,
            crate::provider::RuntimeKey::GrokBuild
        );
        assert_eq!(selection.routed_model_spec(), "grok-build:grok-4.6");
        serde_json::to_string(&selection).expect("Grok Build route selection must serialize");
    }
}
