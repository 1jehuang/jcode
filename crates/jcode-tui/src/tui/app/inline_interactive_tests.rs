#[test]
fn ssh_model_picker_uses_wire_catalog_without_local_cache() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_model_picker_uses_wire_catalog_without_local_cache",
    ) {
        return;
    }
    assert!(super::model_picker_usage_path().is_none());
    assert!(super::model_picker_favorites_path().is_none());
    assert!(super::remote_model_catalog_cache_path().is_none());
    let mut app = crate::tui::app::tests::create_test_app();
    app.is_remote = true;
    app.remote_startup_phase = None;
    app.remote_provider_name = Some("remote-provider".to_string());
    app.remote_provider_model = Some("remote-test-model".to_string());
    app.remote_available_entries = vec!["remote-test-model".to_string()];
    assert!(!app.hydrate_remote_model_catalog_cache());
    let routes = app.build_remote_model_routes_fallback();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].model, "remote-test-model");
    assert_eq!(routes[0].api_method, "remote-catalog");
    app.open_model_picker();
    assert!(app.inline_interactive_state.is_some());
    assert!(app.pending_model_picker_load.is_none());
    app.persist_remote_model_catalog_cache();
    app.handle_inline_interactive_key(KeyCode::Char('o'), crossterm::event::KeyModifiers::CONTROL)
        .unwrap();
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("Saving a default model")
    );
    // Choosing a runtime route still stages a request for the remote daemon.
    for _ in 0..3 {
        if app.inline_interactive_state.is_some() {
            app.handle_inline_interactive_key(KeyCode::Enter, crossterm::event::KeyModifiers::NONE)
                .unwrap();
        }
    }
    assert!(app.pending_model_switch.is_some());
}

use super::{
    REMOTE_MODEL_CATALOG_CACHE_MAX_AGE_SECS, REMOTE_MODEL_CATALOG_CACHE_VERSION,
    REMOTE_MODEL_CATALOG_MAX_DETAIL_BYTES, RemoteModelCatalogCache,
    filter_routes_by_provider_allowlist, key_char_eq_ignore_ascii_case,
    model_picker_effort_matches_default, model_picker_route_is_current,
    model_picker_route_is_default, model_picker_route_is_recommended,
    next_model_favorite_after_current, picker_is_runtime_model_picker,
    remote_model_catalog_cache_is_fresh, remote_model_catalog_cache_origin,
    remote_model_catalog_snapshot_is_safe, route_supports_reasoning_effort,
};
use crate::tui::{
    AgentModelTarget, App, InlineInteractiveState, PickerAction, PickerEntry, PickerKind,
    PickerOption,
};
use crossterm::event::KeyCode;

fn picker_entry(name: &str, provider: &str, usage_score: u32) -> PickerEntry {
    PickerEntry {
        name: name.to_string(),
        options: vec![picker_option(provider)],
        action: PickerAction::Model,
        selected_option: 0,
        is_current: false,
        is_default: false,
        is_favorite: false,
        recommended: false,
        recommendation_rank: usize::MAX,
        usage_score,
        old: false,
        created_date: None,
        effort: None,
    }
}

fn picker_option_with_method(provider: &str, api_method: &str) -> PickerOption {
    PickerOption {
        provider: provider.to_string(),
        api_method: api_method.to_string(),
        available: true,
        detail: String::new(),
        estimated_reference_cost_micros: None,
    }
}

fn picker_option(provider: &str) -> PickerOption {
    picker_option_with_method(provider, "test")
}

fn model_picker(entries: Vec<PickerEntry>) -> InlineInteractiveState {
    InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: Vec::new(),
        entries,
        selected: 0,
        column: 0,
        filter: String::new(),
        preview: false,
    }
}

fn effort_entry(model: &str, provider: &str, method: &str, effort: &str) -> PickerEntry {
    let label = if effort == "medium" { "med" } else { effort };
    PickerEntry {
        options: vec![picker_option_with_method(provider, method)],
        effort: Some(effort.to_string()),
        ..picker_entry(&format!("{model} ({label})"), provider, 0)
    }
}

#[test]
fn saved_account_model_picker_current_and_default_are_account_specific() {
    let work = picker_option_with_method("OpenAI", "openai-oauth@work");
    let personal = picker_option_with_method("OpenAI", "openai-oauth@personal");
    assert!(super::model_picker_route_is_current(
        "gpt-5.5",
        &work,
        "gpt-5.5",
        "OpenAI",
        Some("openai-oauth@work")
    ));
    assert!(!super::model_picker_route_is_current(
        "gpt-5.5",
        &personal,
        "gpt-5.5",
        "OpenAI",
        Some("openai-oauth@work")
    ));
    assert!(super::model_picker_route_is_default(
        "gpt-5.5",
        &work,
        Some("openai-oauth@work:gpt-5.5"),
        Some("openai-oauth")
    ));
    assert!(!super::model_picker_route_is_default(
        "gpt-5.5",
        &personal,
        Some("openai-oauth@work:gpt-5.5"),
        Some("openai-oauth")
    ));
    assert!(super::remote_catalog_api_method_is_safe(
        "openai-oauth@work",
        "OpenAI"
    ));
    assert!(super::remote_catalog_api_method_is_safe(
        "claude-oauth@personal",
        "Anthropic"
    ));
    assert!(!super::remote_catalog_api_method_is_safe(
        "claude-oauth@work:bad",
        "Anthropic"
    ));
    // #2543: Antigravity's official ACP transport is a known method only in
    // Antigravity's context.
    for method in ["acp", "cli", "https"] {
        assert!(super::remote_catalog_api_method_is_safe(
            method,
            "Antigravity"
        ));
    }
    assert!(!super::remote_catalog_api_method_is_safe("acp", "Unknown"));
}

#[test]
fn model_picker_hotkey_char_matching_is_case_insensitive() {
    assert!(key_char_eq_ignore_ascii_case(KeyCode::Char('f'), 'f'));
    assert!(key_char_eq_ignore_ascii_case(KeyCode::Char('F'), 'f'));
    assert!(key_char_eq_ignore_ascii_case(KeyCode::Char('D'), 'd'));
    assert!(!key_char_eq_ignore_ascii_case(KeyCode::Char('x'), 'f'));
}

#[test]
fn runtime_model_picker_scope_excludes_agent_model_picker() {
    let runtime = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0],
        entries: vec![picker_entry("gpt-5.5", "OpenAI", 0)],
        selected: 0,
        column: 0,
        filter: String::new(),
        preview: false,
    };
    let mut agent_entry = picker_entry("Swarm / subagent", "gpt-5 default", 0);
    agent_entry.action = PickerAction::AgentTarget(AgentModelTarget::Swarm);
    let agent = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0],
        entries: vec![agent_entry],
        selected: 0,
        column: 0,
        filter: String::new(),
        preview: false,
    };

    assert!(picker_is_runtime_model_picker(&runtime));
    assert!(!picker_is_runtime_model_picker(&agent));
}

#[test]
fn favorite_cycle_reaches_every_favorite_across_fresh_picker_sorts() {
    let favorite_specs = [
        ("claude-opus-5", "high", 2550),
        ("claude-opus-4-8", "high", 950),
        ("claude-opus-4-8", "medium", 0),
        ("claude-opus-4-8", "low", 0),
    ];
    let mut current_name = "claude-opus-5 (high)".to_string();
    let mut visited = Vec::new();

    for _ in 0..favorite_specs.len() {
        // Rebuild and re-sort the picker exactly as each hotkey press does:
        // the newly current model moves to row zero, while the other
        // favorites retain their usage-based ranking.
        let mut entries: Vec<_> = favorite_specs
            .iter()
            .map(|(model, effort, usage_score)| {
                let mut entry = effort_entry(model, "Anthropic", "claude-oauth", effort);
                entry.usage_score = *usage_score;
                entry.is_favorite = true;
                entry.is_current = entry.name == current_name;
                entry
            })
            .collect();
        entries.sort_by_key(|entry| {
            (
                !entry.is_current,
                std::cmp::Reverse(entry.usage_score),
                entry.name.clone(),
            )
        });
        let mut picker = model_picker(entries);
        App::apply_inline_interactive_filter(&mut picker);

        let next = next_model_favorite_after_current(&picker)
            .expect("a favorited model should be selectable");
        current_name = picker.entries[picker.filtered[next]].name.clone();
        visited.push(current_name.clone());
    }

    assert_eq!(
        visited,
        [
            "claude-opus-4-8 (high)",
            "claude-opus-4-8 (low)",
            "claude-opus-4-8 (med)",
            "claude-opus-5 (high)",
        ]
    );
}

#[test]
fn model_picker_compacts_efforts_per_model_provider_and_account() {
    let mut picker = model_picker(vec![
        effort_entry("gpt-5", "OpenAI", "openai-oauth@work", "low"),
        effort_entry("gpt-5", "OpenAI", "openai-oauth@work", "high"),
        effort_entry("gpt-5", "OpenAI", "openai-oauth@work", "xhigh"),
        effort_entry("gpt-5", "OpenAI", "openai-oauth@personal", "high"),
        effort_entry("gpt-5", "OpenAI", "openai-oauth@personal", "low"),
        effort_entry("gpt-5", "OpenAI", "openrouter", "low"),
        effort_entry("gpt-5", "OpenAI", "openrouter", "high"),
        effort_entry("gpt-5", "Azure", "openrouter", "high"),
        effort_entry("gpt-5.5", "OpenAI", "openrouter", "high"),
        picker_entry("gpt-5", "Cursor", 0),
    ]);
    picker.entries[0].is_current = true;
    picker.entries[1].is_favorite = true;
    picker.entries[4].is_default = true;

    for query in ["", "gpt"] {
        picker.filter = query.to_string();
        App::apply_inline_interactive_filter(&mut picker);
        assert_eq!(picker.filtered, [0, 1, 4, 5, 7, 8, 9], "{query:?}");
    }
}

#[test]
fn model_picker_matches_exact_efforts_without_splitting_model_ids() {
    let row = |model, effort| effort_entry(model, "OpenAI", "openai-oauth", effort);
    let mut picker = model_picker(vec![
        row("codex-max", "xhigh"),
        row("codex-max", "high"),
        row("codex-max", "medium"),
        row("codex-max", "max"),
        row("gpt-6.3-astra", "high"),
        row("gpt-6.3-astra", "persistent"),
    ]);

    for (query, expected) in [
        ("codex-max", &[0][..]),
        ("high", &[1, 4]),
        ("xhigh", &[0]),
        ("HIGH codex-max", &[1]),
        ("codex-max effort:high", &[1]),
        ("med", &[2]),
        ("medium", &[2]),
        ("(med)", &[2]),
        ("persistent", &[5]),
        ("codex-max persistent", &[]),
        ("effort:invalid", &[]),
        ("high low", &[]),
        ("codex-max effort:all", &[0, 1, 2, 3]),
        ("effort:all", &[0, 1, 2, 3, 4, 5]),
    ] {
        picker.filter = query.to_string();
        App::apply_inline_interactive_filter(&mut picker);
        assert_eq!(picker.filtered, expected, "{query:?}");
    }
}

#[test]
fn agent_model_picker_keeps_effort_rows_and_fuzzy_matches() {
    let choice = |effort| PickerEntry {
        action: PickerAction::AgentModelChoice {
            target: AgentModelTarget::Swarm,
            clear_override: false,
        },
        ..effort_entry("gpt-5", "OpenAI", "openai-oauth", effort)
    };
    let mut picker = model_picker(vec![choice("high"), choice("xhigh")]);
    for query in ["", "high"] {
        picker.filter = query.to_string();
        App::apply_inline_interactive_filter(&mut picker);
        assert_eq!(picker.filtered.len(), 2, "{query:?}");
    }
}

#[test]
fn model_picker_fuzzy_filter_preserves_release_order_for_equal_matches() {
    let mut older = picker_entry("claude-opus-4.5", "Anthropic", 150);
    older.recommended = true;
    older.recommendation_rank = 0;
    let mut picker = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![1, 0],
        entries: vec![picker_entry("claude-opus-4.6", "Cursor", 0), older],
        selected: 0,
        column: 0,
        filter: "opus".to_string(),
        preview: false,
    };

    App::apply_inline_interactive_filter(&mut picker);

    assert_eq!(picker.filtered, vec![0, 1]);
}

#[test]
fn model_picker_exact_bare_id_promotes_effort_rows_in_route_order() {
    let mut longer = picker_entry("gpt-5.5", "OpenAI", 5000);
    // Give the longer ID the same exact token score via route metadata.
    longer.options[0].detail = "upgrade from gpt-5".to_string();
    let effort_row = |provider, usage| PickerEntry {
        effort: Some("high".to_string()),
        ..picker_entry("gpt-5 (high)", provider, usage)
    };
    let mut picker = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0, 1, 2],
        entries: vec![longer, effort_row("OpenAI", 150), effort_row("Copilot", 0)],
        selected: 0,
        column: 0,
        filter: "GPT-5".to_string(),
        preview: false,
    };

    App::apply_inline_interactive_filter(&mut picker);

    assert_eq!(picker.filtered, vec![1, 2, 0]);
}

#[test]
fn model_picker_literal_multi_word_match_outranks_heavily_used_loose_match() {
    let mut picker = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0, 1, 2],
        entries: vec![
            picker_entry("gemini-2.5-pro", "OpenRouter", 5000),
            picker_entry("gpt-5.4", "OpenAI", 9000),
            picker_entry("gemini-3-neon", "Google", 0),
        ],
        selected: 0,
        column: 0,
        filter: "gemini neon".to_string(),
        preview: false,
    };

    App::apply_inline_interactive_filter(&mut picker);

    assert_eq!(picker.filtered.first(), Some(&2));
}

#[test]
fn model_picker_fuzzy_filter_tolerates_common_typos() {
    let mut picker = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0, 1],
        entries: vec![
            picker_entry("gpt-5-codex", "OpenAI", 0),
            picker_entry("claude-opus-4.6", "Anthropic", 0),
        ],
        selected: 0,
        column: 0,
        filter: "codxe".to_string(),
        preview: false,
    };

    App::apply_inline_interactive_filter(&mut picker);

    assert_eq!(picker.filtered, vec![0]);
}

#[test]
fn model_picker_exact_name_outranks_longer_frequently_used_prefix() {
    let mut picker = InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0, 1],
        entries: vec![
            picker_entry("gpt-5.5", "OpenAI", 150),
            picker_entry("gpt-5", "OpenAI", 0),
        ],
        selected: 0,
        column: 0,
        filter: "gpt-5".to_string(),
        preview: false,
    };

    App::apply_inline_interactive_filter(&mut picker);

    assert_eq!(picker.filtered, vec![1, 0]);
}

#[test]
fn model_picker_current_route_requires_matching_provider() {
    let openai_route = picker_option("OpenAI");
    let copilot_route = picker_option("Copilot");

    assert!(model_picker_route_is_current(
        "gpt-5.5",
        &openai_route,
        "gpt-5.5",
        "OpenAI",
        None,
    ));
    assert!(!model_picker_route_is_current(
        "gpt-5.5",
        &copilot_route,
        "gpt-5.5",
        "OpenAI",
        None,
    ));
}

#[test]
fn model_picker_current_route_requires_matching_api_method() {
    let oauth_route = picker_option_with_method("Anthropic", "claude-oauth");
    let api_key_route = picker_option_with_method("Anthropic", "claude-api");

    assert!(!model_picker_route_is_current(
        "claude-fable-5",
        &oauth_route,
        "claude-fable-5",
        "Claude",
        Some("claude-api"),
    ));
    assert!(model_picker_route_is_current(
        "claude-fable-5",
        &api_key_route,
        "claude-fable-5",
        "Claude",
        Some("claude-api"),
    ));
}

#[test]
fn model_picker_current_route_allows_provider_aliases() {
    assert!(jcode_provider_core::model_route_provider_labels_match(
        "Anthropic",
        "Claude"
    ));
    assert!(jcode_provider_core::model_route_provider_labels_match(
        "auto",
        "OpenRouter"
    ));
    assert!(jcode_provider_core::model_route_provider_labels_match(
        "GitHub Copilot",
        "Copilot"
    ));
    assert!(jcode_provider_core::model_route_provider_labels_match(
        "AWS Bedrock",
        "Bedrock"
    ));
}

#[test]
fn model_picker_provider_match_does_not_use_substring_false_positives() {
    assert!(!jcode_provider_core::model_route_provider_labels_match(
        "OpenRouter/OpenAI",
        "OpenAI"
    ));
    assert!(!jcode_provider_core::model_route_provider_labels_match(
        "OpenAI",
        "OpenRouter"
    ));
}

#[test]
fn model_picker_default_route_requires_matching_provider_when_config_has_provider() {
    let openai_route = picker_option_with_method("OpenAI", "openai-oauth");
    let copilot_route = picker_option_with_method("Copilot", "copilot");

    assert!(model_picker_route_is_default(
        "gpt-5.5",
        &openai_route,
        Some("gpt-5.5"),
        Some("openai"),
    ));
    assert!(!model_picker_route_is_default(
        "gpt-5.5",
        &copilot_route,
        Some("gpt-5.5"),
        Some("openai"),
    ));
}

#[test]
fn model_picker_default_route_marks_anthropic_api_config_provider() {
    // Regression: config `default_provider = "anthropic-api"` is the
    // dual-auth spelling of the route keyed `anthropic-api-key`. The picker
    // must still mark the Anthropic API-key route as the default ★ even
    // though the two spellings normalize differently, and must NOT mark the
    // OAuth route for the same model.
    let api_route = picker_option_with_method("Anthropic", "anthropic-api-key");
    let oauth_route = picker_option_with_method("Anthropic", "claude-oauth");

    assert!(model_picker_route_is_default(
        "claude-opus-4-8",
        &api_route,
        Some("claude-opus-4-8"),
        Some("anthropic-api"),
    ));
    assert!(!model_picker_route_is_default(
        "claude-opus-4-8",
        &oauth_route,
        Some("claude-opus-4-8"),
        Some("anthropic-api"),
    ));

    // The equivalent `claude-api` spelling behaves identically.
    assert!(model_picker_route_is_default(
        "claude-opus-4-8",
        &api_route,
        Some("claude-opus-4-8"),
        Some("claude-api"),
    ));
}

#[test]
fn model_picker_effort_default_matches_only_stored_variant() {
    // Anthropic: stored effort selects exactly one variant.
    assert!(model_picker_effort_matches_default(
        Some("claude-oauth"),
        Some("high"),
        Some("high"),
        None,
    ));
    assert!(!model_picker_effort_matches_default(
        Some("claude-oauth"),
        Some("low"),
        Some("high"),
        None,
    ));
    // OpenAI uses its own stored effort.
    assert!(model_picker_effort_matches_default(
        Some("openai-oauth"),
        Some("medium"),
        None,
        Some("medium"),
    ));
    assert!(!model_picker_effort_matches_default(
        Some("openai-api"),
        Some("high"),
        None,
        Some("medium"),
    ));
    // No stored effort: every variant keeps the legacy default marker.
    assert!(model_picker_effort_matches_default(
        Some("claude-oauth"),
        Some("xhigh"),
        None,
        None,
    ));
    // Entries without an effort always match.
    assert!(model_picker_effort_matches_default(
        Some("claude-oauth"),
        None,
        Some("high"),
        None,
    ));
    // Unknown provider families ignore stored efforts.
    assert!(model_picker_effort_matches_default(
        Some("openrouter"),
        Some("high"),
        Some("low"),
        Some("low"),
    ));
}

#[test]
fn model_picker_default_route_honors_provider_prefixed_model_specs() {
    let openai_route = picker_option_with_method("OpenAI", "openai-oauth");
    let copilot_route = picker_option_with_method("Copilot", "copilot");

    assert!(model_picker_route_is_default(
        "gpt-5.5",
        &copilot_route,
        Some("copilot:gpt-5.5"),
        None,
    ));
    assert!(!model_picker_route_is_default(
        "gpt-5.5",
        &openai_route,
        Some("copilot:gpt-5.5"),
        None,
    ));
}

#[test]
fn model_picker_default_route_matches_openrouter_endpoint_specs() {
    let openrouter_openai_route = picker_option_with_method("OpenAI", "openrouter");

    assert!(model_picker_route_is_default(
        "gpt-5.5",
        &openrouter_openai_route,
        Some("openai/gpt-5.5@OpenAI"),
        Some("openrouter"),
    ));
    assert!(!model_picker_route_is_default(
        "gpt-5.5",
        &openrouter_openai_route,
        Some("anthropic/gpt-5.5@OpenAI"),
        Some("openrouter"),
    ));
}

#[test]
fn model_picker_recommended_route_is_provider_aware() {
    let openai_oauth_route = picker_option_with_method("OpenAI", "openai-oauth");
    let openai_api_key_route = picker_option_with_method("OpenAI", "openai-api-key");
    let copilot_route = picker_option_with_method("Copilot", "copilot");
    let claude_oauth_route = picker_option_with_method("Anthropic", "claude-oauth");
    let claude_openrouter_route = picker_option_with_method("Anthropic", "openrouter");
    let openrouter_auto_route = picker_option_with_method("auto", "openrouter");
    let openrouter_provider_route = picker_option_with_method("DeepSeek", "openrouter");
    let deepseek_direct_route = picker_option_with_method("DeepSeek", "openai-compatible:deepseek");
    let unavailable_openai_oauth_route = PickerOption {
        available: false,
        ..openai_oauth_route.clone()
    };

    assert!(model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_OPENAI_MODEL,
        &openai_oauth_route
    ));
    assert!(!model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_OPENAI_MODEL,
        &openai_api_key_route
    ));
    assert!(!model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_OPENAI_MODEL,
        &copilot_route
    ));
    assert!(!model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_OPENAI_MODEL,
        &unavailable_openai_oauth_route,
    ));

    // Recommendations follow the curated defaults (see jcode-provider-core):
    // the default Claude flagship is recommended; older Opus and
    // OpenRouter/Copilot routes are not.
    assert!(model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_CLAUDE_MODEL,
        &claude_oauth_route,
    ));
    assert!(!model_picker_route_is_recommended(
        "claude-opus-4-8",
        &claude_oauth_route,
    ));
    assert!(!model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_CLAUDE_MODEL,
        &claude_openrouter_route,
    ));
    assert!(!model_picker_route_is_recommended(
        jcode_provider_core::DEFAULT_CLAUDE_MODEL,
        &copilot_route,
    ));

    // DeepSeek routes are no longer in the recommended set at all.
    assert!(!model_picker_route_is_recommended(
        "deepseek/deepseek-v4-pro",
        &openrouter_auto_route,
    ));
    assert!(!model_picker_route_is_recommended(
        "deepseek/deepseek-v4-pro",
        &deepseek_direct_route,
    ));
    assert!(!model_picker_route_is_recommended(
        "deepseek/deepseek-v4-pro",
        &openrouter_provider_route,
    ));
}

#[test]
fn remote_model_catalog_cache_keeps_flattened_legacy_schema() {
    let cache: RemoteModelCatalogCache = serde_json::from_value(serde_json::json!({
        "version": 1,
        "provider_name": "OpenAI",
        "provider_model": "gpt-5.5",
        "available_models": ["gpt-5.5"],
        "model_routes": [{
            "model": "gpt-5.5",
            "provider": "OpenAI",
            "api_method": "openai-oauth",
            "available": true,
            "detail": "OAuth"
        }],
        "observed_at_unix_secs": 123,
    }))
    .expect("legacy flattened remote cache should deserialize");

    assert_eq!(cache.snapshot.provider_name.as_deref(), Some("OpenAI"));
    assert_eq!(cache.snapshot.provider_model.as_deref(), Some("gpt-5.5"));
    assert_eq!(cache.snapshot.available_models, ["gpt-5.5"]);
    assert_eq!(cache.snapshot.model_routes.len(), 1);
    assert!(cache.origin.is_empty());
    assert_eq!(
        cache.snapshot.model_routes[0].api_method_kind(),
        crate::provider::ModelRouteApiMethod::OpenAIOAuth
    );

    let serialized = serde_json::to_value(&cache).expect("cache should serialize");
    assert_eq!(serialized["provider_name"], "OpenAI");
    assert!(serialized.get("snapshot").is_none());
}

#[test]
fn remote_model_catalog_cache_rejects_stale_and_future_timestamps() {
    let snapshot = jcode_provider_core::ModelCatalogSnapshot::new(
        Some("OpenAI".to_string()),
        Some("gpt-5.5".to_string()),
        vec!["gpt-5.5".to_string()],
        vec![model_route("gpt-5.5", "OpenAI", "openai-oauth")],
    );
    let now = REMOTE_MODEL_CATALOG_CACHE_MAX_AGE_SECS + 10_000;
    let mut cache = RemoteModelCatalogCache {
        version: REMOTE_MODEL_CATALOG_CACHE_VERSION,
        origin: remote_model_catalog_cache_origin(),
        snapshot,
        observed_at_unix_secs: now,
    };

    assert!(remote_model_catalog_cache_is_fresh(&cache, now));
    cache.observed_at_unix_secs = now - REMOTE_MODEL_CATALOG_CACHE_MAX_AGE_SECS - 1;
    assert!(!remote_model_catalog_cache_is_fresh(&cache, now));
    cache.observed_at_unix_secs = now + 5 * 60 + 1;
    assert!(!remote_model_catalog_cache_is_fresh(&cache, now));
}

#[test]
fn remote_model_catalog_cache_rejects_forged_or_oversized_routes() {
    let safe_snapshot = jcode_provider_core::ModelCatalogSnapshot::new(
        Some("AWS Bedrock".to_string()),
        Some("us.anthropic.claude-sonnet-4-6".to_string()),
        vec!["us.anthropic.claude-sonnet-4-6".to_string()],
        vec![model_route(
            "us.anthropic.claude-sonnet-4-6",
            "AWS Bedrock",
            "bedrock",
        )],
    );
    assert!(remote_model_catalog_snapshot_is_safe(&safe_snapshot));

    let mut acp = safe_snapshot.clone();
    acp.model_routes[0] = model_route("gemini-future", "Antigravity", "acp");
    assert!(remote_model_catalog_snapshot_is_safe(&acp));
    acp.model_routes[0].provider = "Unknown".into();
    assert!(!remote_model_catalog_snapshot_is_safe(&acp));

    let mut forged = safe_snapshot.clone();
    forged.model_routes[0].api_method = "shell:steal-credentials".to_string();
    assert!(!remote_model_catalog_snapshot_is_safe(&forged));

    let mut control = safe_snapshot.clone();
    control.model_routes[0].provider = "AWS Bedrock\nOpenAI".to_string();
    assert!(!remote_model_catalog_snapshot_is_safe(&control));

    let mut oversized = safe_snapshot;
    oversized.model_routes[0].detail = "x".repeat(REMOTE_MODEL_CATALOG_MAX_DETAIL_BYTES + 1);
    assert!(!remote_model_catalog_snapshot_is_safe(&oversized));
}

fn model_route(model: &str, provider: &str, api_method: &str) -> crate::provider::ModelRoute {
    crate::provider::ModelRoute {
        model: model.to_string(),
        provider: provider.to_string(),
        api_method: api_method.to_string(),
        available: true,
        detail: String::new(),
        usage: None,
        cheapness: None,
    }
}

#[test]
fn route_effort_support_covers_effort_capable_runtimes_only() {
    assert!(route_supports_reasoning_effort("claude-oauth"));
    assert!(route_supports_reasoning_effort("claude-api"));
    assert!(route_supports_reasoning_effort("openai-oauth"));
    assert!(route_supports_reasoning_effort("openai-api-key"));
    assert!(route_supports_reasoning_effort("openrouter"));
    assert!(!route_supports_reasoning_effort(
        "openai-compatible:llamacpp"
    ));
    assert!(!route_supports_reasoning_effort("openai-compatible:zai"));
    assert!(!route_supports_reasoning_effort("copilot"));
    assert!(!route_supports_reasoning_effort("bedrock"));
    assert!(!route_supports_reasoning_effort("https"));
    assert!(!route_supports_reasoning_effort("openai-compatible"));
    assert!(!route_supports_reasoning_effort("remote-catalog"));
    assert!(!route_supports_reasoning_effort("current"));
}

#[test]
fn provider_allowlist_filters_routes_by_label_method_and_profile() {
    let routes = vec![
        model_route("gpt-5.5", "OpenAI", "openai-oauth"),
        model_route("claude-fable-5", "Anthropic", "claude-oauth"),
        model_route("qwen3-coder", "llama.cpp", "openai-compatible:llamacpp"),
        model_route("deepseek/deepseek-v4-pro", "auto", "openrouter"),
    ];

    // Provider label match (normalized: case/dots/spaces insensitive).
    let filtered = filter_routes_by_provider_allowlist(
        routes.clone(),
        Some(&["Llama.CPP".to_string()]),
        "unrelated-current",
        "OpenAI",
        None,
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].model, "qwen3-coder");

    // Bare openai-compatible profile id match.
    let filtered = filter_routes_by_provider_allowlist(
        routes.clone(),
        Some(&["llamacpp".to_string()]),
        "unrelated-current",
        "OpenAI",
        None,
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].provider, "llama.cpp");

    // Api-method match plus alias-aware provider label match.
    let filtered = filter_routes_by_provider_allowlist(
        routes.clone(),
        Some(&["claude-oauth".to_string(), "openrouter".to_string()]),
        "unrelated-current",
        "OpenAI",
        None,
    );
    let models: Vec<&str> = filtered.iter().map(|r| r.model.as_str()).collect();
    assert_eq!(models, ["claude-fable-5", "deepseek/deepseek-v4-pro"]);
}

#[test]
fn provider_allowlist_keeps_current_model_and_never_empties_picker() {
    let routes = vec![
        model_route("gpt-5.5", "OpenAI", "openai-oauth"),
        model_route("qwen3-coder", "llama.cpp", "openai-compatible:llamacpp"),
    ];

    // Current model's route survives even when its provider is filtered out.
    let filtered = filter_routes_by_provider_allowlist(
        routes.clone(),
        Some(&["llamacpp".to_string()]),
        "gpt-5.5",
        "OpenAI",
        Some("openai-oauth"),
    );
    let models: Vec<&str> = filtered.iter().map(|r| r.model.as_str()).collect();
    assert_eq!(models, ["gpt-5.5", "qwen3-coder"]);

    // A filter matching nothing falls back to the full list.
    let filtered = filter_routes_by_provider_allowlist(
        routes.clone(),
        Some(&["nonexistent".to_string()]),
        "unrelated-current",
        "OpenAI",
        None,
    );
    assert_eq!(filtered.len(), routes.len());

    // None / empty / blank-entry allowlists are no-ops.
    assert_eq!(
        filter_routes_by_provider_allowlist(routes.clone(), None, "x", "OpenAI", None).len(),
        2
    );
    assert_eq!(
        filter_routes_by_provider_allowlist(routes.clone(), Some(&[]), "x", "OpenAI", None,).len(),
        2
    );
    assert_eq!(
        filter_routes_by_provider_allowlist(
            routes,
            Some(&["  ".to_string()]),
            "x",
            "OpenAI",
            None,
        )
        .len(),
        2
    );
}

#[test]
fn provider_allowlist_does_not_keep_disallowed_route_sharing_current_model() {
    let routes = vec![
        model_route(
            "moonshotai/Kimi-K3",
            "my-provider",
            "openai-compatible:my-provider",
        ),
        model_route("moonshotai/Kimi-K3", "Copilot", "copilot"),
    ];

    let filtered = filter_routes_by_provider_allowlist(
        routes,
        Some(&["my-provider".to_string()]),
        "moonshotai/Kimi-K3",
        "my-provider",
        Some("openai-compatible:my-provider"),
    );

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].provider, "my-provider");
}

#[test]
fn provider_allowlist_keeps_only_exact_active_route_when_model_and_provider_overlap() {
    let routes = vec![
        model_route("gpt-5.5", "OpenAI", "openai-oauth"),
        model_route("gpt-5.5", "OpenAI", "openai-api-key"),
        model_route("gpt-5.5", "Copilot", "copilot"),
        model_route("qwen3-coder", "llama.cpp", "openai-compatible:llamacpp"),
    ];

    let filtered = filter_routes_by_provider_allowlist(
        routes,
        Some(&["llamacpp".to_string()]),
        "gpt-5.5",
        "OpenAI",
        Some("openai-oauth"),
    );

    let routes: Vec<(&str, &str, &str)> = filtered
        .iter()
        .map(|route| {
            (
                route.model.as_str(),
                route.provider.as_str(),
                route.api_method.as_str(),
            )
        })
        .collect();
    assert_eq!(
        routes,
        [
            ("gpt-5.5", "OpenAI", "openai-oauth"),
            ("qwen3-coder", "llama.cpp", "openai-compatible:llamacpp"),
        ]
    );
}

#[test]
fn model_picker_filter_matches_configured_display_label_and_raw_id() {
    // Label rows keep the raw id in `entry.name` (it is the wire id), so both
    // spellings must score through the filter text: the row shows "Juno" but
    // still matches `juno` and `vendor/my-model`.
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    // The dev machine may have a real profile active; the test needs its own.
    let prev_marker = jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE");
    let prev_namespace = jcode_env::var_os("JCODE_OPENROUTER_CACHE_NAMESPACE");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    crate::env::remove_var("JCODE_OPENROUTER_CACHE_NAMESPACE");
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config parent");
    std::fs::write(
        &config_path,
        r#"
[providers.my-gateway]
type = "openai-compatible"
base_url = "https://gateway.example.test/v1"

[[providers.my-gateway.models]]
id = "vendor/my-model"
name = "Juno"
"#,
    )
    .expect("write config");

    // With no active named profile the row filters by id alone; with the
    // profile active both the label and the id match.
    let entry = picker_entry("vendor/my-model", "my-gateway", 0);
    let picker_for = |filter: &str| InlineInteractiveState {
        kind: PickerKind::Model,
        filtered: vec![0],
        entries: vec![entry.clone()],
        selected: 0,
        column: 0,
        filter: filter.to_string(),
        preview: false,
    };
    for query in ["vendor/my-model", "vendor", "my-model"] {
        let mut picker = picker_for(query);
        App::apply_inline_interactive_filter(&mut picker);
        assert_eq!(picker.filtered, vec![0], "query {query:?} should match");
    }

    crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "my-gateway");
    for query in ["juno", "vendor/my-model", "vendor", "my-model"] {
        let mut picker = picker_for(query);
        App::apply_inline_interactive_filter(&mut picker);
        assert_eq!(
            picker.filtered,
            vec![0],
            "active profile: query {query:?} should match"
        );
    }

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
    if let Some(prev_marker) = prev_marker {
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", prev_marker);
    } else {
        crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    }
    if let Some(prev_namespace) = prev_namespace {
        crate::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", prev_namespace);
    } else {
        crate::env::remove_var("JCODE_OPENROUTER_CACHE_NAMESPACE");
    }
    crate::config::Config::invalidate_cache();
}

#[test]
fn picker_label_resolves_from_the_row_provider_without_profile_env() {
    // Remote clients render the daemon's routes with the profile's display
    // name on the row but without its env marker. The row must still show the
    // configured `name` instead of the routing id.
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_marker = jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE");
    let prev_namespace = jcode_env::var_os("JCODE_OPENROUTER_CACHE_NAMESPACE");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    crate::env::remove_var("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config parent");
    std::fs::write(
        &config_path,
        r#"
[providers.my-gateway]
type = "openai-compatible"
base_url = "https://gateway.example.test/v1"

[[providers.my-gateway.models]]
id = "fireworks/accounts/deployments/flash-2"
name = "flash-2"
"#,
    )
    .expect("write config");
    crate::config::Config::invalidate_cache();

    let entry = picker_entry("fireworks/accounts/deployments/flash-2", "my-gateway", 0);
    let label = crate::tui::app::helpers::model_names::picker_model_display_name(
        &entry.name,
        entry.active_option().map(|option| option.provider.as_str()),
    );
    assert_eq!(label, "flash-2");

    for (key, value) in [
        ("JCODE_HOME", prev_home),
        ("JCODE_NAMED_PROVIDER_PROFILE", prev_marker),
        ("JCODE_OPENROUTER_CACHE_NAMESPACE", prev_namespace),
    ] {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    crate::config::Config::invalidate_cache();
}
