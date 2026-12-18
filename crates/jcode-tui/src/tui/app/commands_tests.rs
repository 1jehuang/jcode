use super::ensure_swarm_prompt_edit_path;
use super::parse_diff_mode_name;
use super::parse_manual_subagent_spec;

#[test]
fn parse_diff_mode_name_maps_known_aliases() {
    use crate::config::DiffDisplayMode;
    assert_eq!(parse_diff_mode_name("off"), Some(DiffDisplayMode::Off));
    assert_eq!(parse_diff_mode_name("none"), Some(DiffDisplayMode::Off));
    assert_eq!(
        parse_diff_mode_name("inline"),
        Some(DiffDisplayMode::Inline)
    );
    assert_eq!(parse_diff_mode_name("on"), Some(DiffDisplayMode::Inline));
    assert_eq!(
        parse_diff_mode_name("full"),
        Some(DiffDisplayMode::FullInline)
    );
    assert_eq!(parse_diff_mode_name("file"), Some(DiffDisplayMode::File));
}

#[test]
fn parse_diff_mode_name_is_case_insensitive_and_trims() {
    use crate::config::DiffDisplayMode;
    assert_eq!(parse_diff_mode_name("  FILE "), Some(DiffDisplayMode::File));
}

#[test]
fn parse_diff_mode_name_rejects_unknown() {
    for removed in ["pinned", "pin", "pane", "  PINNED "] {
        assert_eq!(parse_diff_mode_name(removed), None);
    }
    assert_eq!(parse_diff_mode_name("sidebyside"), None);
    assert_eq!(parse_diff_mode_name(""), None);
}

#[test]
fn parse_manual_subagent_spec_accepts_flags_and_prompt() {
    let spec = parse_manual_subagent_spec(
        "--type research --model gpt-5.4 --continue session_123 investigate this bug",
    )
    .expect("parse manual subagent spec");

    assert_eq!(spec.subagent_type, "research");
    assert_eq!(spec.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(spec.session_id.as_deref(), Some("session_123"));
    assert_eq!(spec.prompt, "investigate this bug");
}

#[test]
fn parse_manual_subagent_spec_rejects_missing_prompt() {
    let err = parse_manual_subagent_spec("--model gpt-5.4")
        .expect_err("missing prompt should be rejected");
    assert!(err.contains("Missing prompt"));
}

#[test]
fn swarm_prompt_edit_path_prefers_nonblank_project_override() {
    let project = tempfile::tempdir().expect("project tempdir");
    let jcode_home = tempfile::tempdir().expect("jcode tempdir");
    let project_prompt = project.path().join(".jcode/swarm-prompt.md");
    std::fs::create_dir_all(project_prompt.parent().expect("prompt parent"))
        .expect("create project config dir");
    std::fs::write(&project_prompt, "project routing").expect("write project prompt");
    std::fs::write(jcode_home.path().join("swarm-prompt.md"), "global routing")
        .expect("write global prompt");

    let path = ensure_swarm_prompt_edit_path(project.path().to_str(), jcode_home.path())
        .expect("resolve prompt path");
    assert_eq!(path, project_prompt);
}

#[test]
fn swarm_prompt_edit_path_falls_back_to_nonblank_global_override() {
    let project = tempfile::tempdir().expect("project tempdir");
    let jcode_home = tempfile::tempdir().expect("jcode tempdir");
    let project_prompt = project.path().join(".jcode/swarm-prompt.md");
    std::fs::create_dir_all(project_prompt.parent().expect("prompt parent"))
        .expect("create project config dir");
    std::fs::write(&project_prompt, "  \n").expect("write blank project prompt");
    let global_prompt = jcode_home.path().join("swarm-prompt.md");
    std::fs::write(&global_prompt, "global routing").expect("write global prompt");

    let path = ensure_swarm_prompt_edit_path(project.path().to_str(), jcode_home.path())
        .expect("resolve prompt path");
    assert_eq!(path, global_prompt);
}

#[test]
fn swarm_prompt_edit_path_materializes_builtin_default_globally() {
    let project = tempfile::tempdir().expect("project tempdir");
    let jcode_home = tempfile::tempdir().expect("jcode tempdir");

    let path = ensure_swarm_prompt_edit_path(project.path().to_str(), jcode_home.path())
        .expect("create editable prompt");
    assert_eq!(path, jcode_home.path().join("swarm-prompt.md"));
    let content = std::fs::read_to_string(path).expect("read created prompt");
    assert_eq!(content.trim(), crate::prompt::DEFAULT_SWARM_PROMPT.trim());
}

#[test]
fn openrouter_402_payment_required_is_non_retryable() {
    use super::is_non_retryable_auto_poke_error;
    let err = "OpenAI-compatible chat request failed\n  endpoint: \
        https://openrouter.ai/api/v1/chat/completions\n  model: openai/gpt-5.4\n  \
        auth: OPENROUTER_API_KEY\n  status: 402 Payment Required\n  response: \
        {\"error\":{\"message\":\"This request requires more credits, or fewer max_tokens. \
        You requested up to 65536 tokens, but can only afford 34424. To increase, visit \
        https://openrouter.ai/settings/credits and add more credits\",\"code\":402}}";
    assert!(is_non_retryable_auto_poke_error(err));
}

#[test]
fn transient_server_error_remains_retryable_for_auto_poke() {
    use super::is_non_retryable_auto_poke_error;
    let err = "OpenAI-compatible chat request failed\n  status: 503 Service Unavailable";
    assert!(!is_non_retryable_auto_poke_error(err));
}

#[test]
fn rejected_refresh_token_is_non_retryable_for_auto_poke() {
    assert!(super::is_non_retryable_auto_poke_error(
        "Claude OAuth refresh token was previously rejected by Anthropic and cannot be refreshed. Run `jcode login --provider claude` to mint a fresh token."
    ));
    assert!(!super::is_non_retryable_auto_poke_error(
        "Claude token refresh failed: 503 Service Unavailable"
    ));
}

#[test]
fn openai_usage_limit_reached_is_non_retryable() {
    use super::is_non_retryable_auto_poke_error;
    assert!(is_non_retryable_auto_poke_error(
        "usage_limit_reached: The usage limit has been reached"
    ));
    assert!(is_non_retryable_auto_poke_error(
        "Rate limited: The usage limit has been reached. Plan: team. \
         Resets in 30d 4h 29m (2026-08-21 04:31 UTC)."
    ));
}

#[test]
fn volcengine_ark_unsupported_model_is_fatal_model_endpoint_error() {
    use super::{is_fatal_model_endpoint_error, is_non_retryable_auto_poke_error};
    let err = "OpenAI-compatible chat request failed\n  endpoint: \
        https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions\n  model: \
        volcengine:ark-code-latest\n  auth: ARK_API_KEY\n  status: 404 Not Found\n  response: \
        {\"error\":{\"code\":\"UnsupportedModel\",\"message\":\"The requested model does not \
        support the coding plan feature.\"}}";
    // It is both a fatal model/endpoint error (fail fast, no retries) and a
    // non-retryable auto-poke error (don't keep poking).
    assert!(is_fatal_model_endpoint_error(err));
    assert!(is_non_retryable_auto_poke_error(err));
}

#[test]
fn transient_5xx_is_not_a_fatal_model_endpoint_error() {
    use super::is_fatal_model_endpoint_error;
    let err = "OpenAI-compatible chat request failed\n  status: 503 Service Unavailable";
    assert!(!is_fatal_model_endpoint_error(err));
}

#[test]
fn model_not_found_is_fatal_model_endpoint_error() {
    use super::is_fatal_model_endpoint_error;
    let err = "chat request failed: 404 model_not_found: The model `gpt-foo` does not exist";
    assert!(is_fatal_model_endpoint_error(err));
}

/// Behavioral tests for `/colors`, driven through the real `App` so they cover
/// what a user actually types: dispatch, message text, config persistence, and
/// error handling.
///
/// These use an isolated `JCODE_HOME` (`create_test_app` sets one) so they write
/// to a throwaway config rather than the developer's real one.
mod colors {
    use crate::tui::app::commands_dispatch::dispatch_local_command;
    use crate::tui::app::tests::create_test_app;

    /// These tests write the config file and mutate the process-global palette,
    /// so they must serialize against *every* test touching shared config or
    /// env state, not merely against each other. A module-private lock would
    /// still let them swap the config out from under another module's test
    /// mid-assertion, which is the race class that makes unrelated provider and
    /// header tests fail intermittently.
    fn lock_shared_state() -> std::sync::MutexGuard<'static, ()> {
        crate::storage::lock_test_env()
    }

    /// Take the shared lock and leave the config and palette clean afterwards,
    /// even if the test body panics.
    fn with_clean_config(body: impl FnOnce()) {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                let mut config = crate::config::Config::load();
                config.display.colors.clear();
                let _ = config.save();
                jcode_tui_style::set_palette(jcode_tui_style::Palette::default());
            }
        }
        let _lock = lock_shared_state();
        let _restore = Restore;
        {
            let mut config = crate::config::Config::load();
            config.display.colors.clear();
            let _ = config.save();
        }
        body();
    }

    /// Text of the last message the app pushed, whatever its role.
    fn last_message(app: &crate::tui::app::App) -> String {
        app.display_messages
            .last()
            .map(|message| message.content.clone())
            .unwrap_or_default()
    }

    #[test]
    fn colors_lists_every_role_with_its_hex_value() {
        let mut app = create_test_app();
        assert!(
            dispatch_local_command(&mut app, "/colors"),
            "/colors should be claimed by the shared dispatch table"
        );
        let output = last_message(&app);
        for role in jcode_tui_style::ALL_ROLES.iter().copied() {
            assert!(
                output.contains(role.key()),
                "listing should mention {}: {output}",
                role.key()
            );
        }
        assert!(
            output.contains("#8ab4f8"),
            "listing should show hex values: {output}"
        );
    }

    #[test]
    fn colors_harmony_reports_a_score_and_named_criteria() {
        let mut app = create_test_app();
        assert!(dispatch_local_command(&mut app, "/colors harmony"));
        let output = last_message(&app);
        assert!(
            output.contains("/100"),
            "harmony should report a score: {output}"
        );
        for criterion in [
            "readability",
            "distinctness",
            "hue harmony",
            "chroma coherence",
            "colorblind safety",
        ] {
            assert!(
                output.contains(criterion),
                "harmony should report {criterion}: {output}"
            );
        }
    }

    #[test]
    fn setting_a_role_persists_it_and_reports_the_new_score() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/colors error #1050f0"));
            let output = last_message(&app);
            assert!(
                output.contains("#1050f0"),
                "should confirm the new value: {output}"
            );
            assert!(
                output.contains("/100"),
                "should report the resulting harmony: {output}"
            );

            let saved = crate::config::Config::load();
            assert_eq!(
                saved.display.colors.get("error").map(String::as_str),
                Some("#1050f0"),
                "the role should be saved to config"
            );

            // And the live palette must reflect it without a restart.
            assert!(
                jcode_tui_style::palette().is_overridden(jcode_tui_style::Role::Error),
                "the running palette should pick the change up immediately"
            );

            assert!(dispatch_local_command(&mut app, "/colors reset"));
            assert!(
                crate::config::Config::load().display.colors.is_empty(),
                "reset should clear the configured colors"
            );
        });
    }

    #[test]
    fn generate_writes_a_complete_palette_and_scores_it() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/colors generate #8ab4f8"));
            let output = last_message(&app);
            assert!(
                output.contains("/100"),
                "generate should report the harmony score: {output}"
            );

            let saved = crate::config::Config::load();
            assert_eq!(
                saved.display.colors.len(),
                jcode_tui_style::ALL_ROLES.len(),
                "generate should write every role"
            );
            for role in jcode_tui_style::ALL_ROLES.iter().copied() {
                let value = saved
                    .display
                    .colors
                    .get(role.key())
                    .unwrap_or_else(|| panic!("generate should write {}", role.key()));
                assert!(
                    jcode_tui_style::palette::parse_hex(value).is_some(),
                    "{} should be a valid hex color, got {value}",
                    role.key()
                );
            }

            assert!(dispatch_local_command(&mut app, "/colors reset"));
        });
    }

    #[test]
    fn bad_input_is_rejected_without_touching_the_config() {
        with_clean_config(|| {
            let mut app = create_test_app();
            for (input, expected) in [
                ("/colors bogus-role #ffffff", "Unknown color role"),
                ("/colors error not-a-color", "Invalid color"),
                ("/colors generate nope", "Invalid seed color"),
                ("/colors error", "Missing color value"),
            ] {
                assert!(dispatch_local_command(&mut app, input), "{input}");
                let output = last_message(&app);
                assert!(
                    output.contains(expected),
                    "{input} should report '{expected}', got: {output}"
                );
            }
            assert!(
                crate::config::Config::load().display.colors.is_empty(),
                "rejected input must not write anything"
            );
        });
    }

    #[test]
    fn unrelated_commands_are_not_swallowed() {
        // `/colors` shares a prefix with nothing today, but a future `/color*`
        // command must not be silently captured by this handler.
        let mut app = create_test_app();
        assert!(
            !dispatch_local_command(&mut app, "/colorscheme dracula"),
            "/colorscheme must not be claimed by /colors"
        );
    }
}

#[test]
fn cache_extend_saves_preference_and_reset_survives_reload() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let previous = jcode_env::var_os("JCODE_HOME");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => crate::env::set_var("JCODE_HOME", value),
                None => crate::env::remove_var("JCODE_HOME"),
            }
            crate::config::Config::invalidate_cache();
        }
    }
    let _restore = Restore(previous);
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::invalidate_cache();
    let mut app = crate::tui::app::tests::create_test_app();
    for (command, expected) in [
        ("/cache 5m", false),
        ("/cache extend", true),
        ("/cache extend", true),
        ("/cache 5m", false),
    ] {
        assert!(crate::tui::app::commands_dispatch::dispatch_local_command(
            &mut app, command
        ));
        crate::config::Config::invalidate_cache();
        assert_eq!(
            crate::config::Config::load()
                .provider
                .anthropic_cache_ttl_1h,
            expected
        );
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("Saved Anthropic cache TTL")
        );
    }
    let path = crate::config::Config::path().unwrap();
    std::fs::write(&path, "[broken").unwrap();
    assert!(crate::tui::app::commands_dispatch::dispatch_local_command(
        &mut app,
        "/cache extend"
    ));
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("Could not save cache preference")
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "[broken");
}

mod session_picker_query_parsing {
    use super::super::parse_session_picker_query;

    #[test]
    fn extracts_query_from_all_three_aliases() {
        assert_eq!(
            parse_session_picker_query("/sessions deploy bug"),
            Some("deploy bug")
        );
        assert_eq!(
            parse_session_picker_query("/session refactor"),
            Some("refactor")
        );
        assert_eq!(parse_session_picker_query("/resume api"), Some("api"));
    }

    #[test]
    fn trims_surrounding_whitespace_from_query() {
        assert_eq!(
            parse_session_picker_query("/sessions   deploy  "),
            Some("deploy")
        );
        assert_eq!(parse_session_picker_query("/session\ttabs"), Some("tabs"));
    }

    #[test]
    fn bare_and_whitespace_only_commands_yield_no_query() {
        assert_eq!(parse_session_picker_query("/sessions"), None);
        assert_eq!(parse_session_picker_query("/session"), None);
        assert_eq!(parse_session_picker_query("/resume"), None);
        assert_eq!(parse_session_picker_query("/sessions   "), None);
        assert_eq!(parse_session_picker_query("/session\t"), None);
    }

    #[test]
    fn similar_longer_commands_do_not_match() {
        assert_eq!(parse_session_picker_query("/resumeall"), None);
        assert_eq!(parse_session_picker_query("/resume-all"), None);
        assert_eq!(parse_session_picker_query("/sessions-all deploy"), None);
        assert_eq!(parse_session_picker_query("/sessionship"), None);
    }

    #[test]
    fn non_matching_input_yields_none() {
        assert_eq!(parse_session_picker_query(""), None);
        assert_eq!(parse_session_picker_query("/active"), None);
        assert_eq!(parse_session_picker_query("sessions deploy"), None);
        assert_eq!(parse_session_picker_query("/Save deploy"), None);
    }
}

/// Behavioral tests for settings commands, driven through the real `App`
/// dispatch path to cover status, persistence, and error handling.
mod settings {
    use crate::tui::app::commands_dispatch::dispatch_local_command;
    use crate::tui::app::tests::create_test_app;

    fn lock_shared_state() -> std::sync::MutexGuard<'static, ()> {
        crate::storage::lock_test_env()
    }

    /// Text of the last message the app pushed, whatever its role.
    fn last_message(app: &crate::tui::app::App) -> String {
        app.display_messages
            .last()
            .map(|message| message.content.clone())
            .unwrap_or_default()
    }

    fn with_clean_config(body: impl FnOnce()) {
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => crate::env::set_var("JCODE_HOME", value),
                    None => crate::env::remove_var("JCODE_HOME"),
                }
                crate::config::Config::invalidate_cache();
            }
        }
        let _lock = lock_shared_state();
        // Scope a throwaway home before the first load/save so these tests
        // never touch the developer's real ~/.jcode/config.toml, even when
        // run alone with JCODE_HOME unset. The TempDir local itself keeps
        // the directory alive to the end of this scope.
        let previous = jcode_env::var_os("JCODE_HOME");
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", temp.path());
        crate::config::Config::invalidate_cache();
        let _restore = Restore(previous);
        {
            let mut config = crate::config::Config::load();
            config.provider.risk_gate_enabled = true;
            config.features.decisions = true;
            config.features.decision_timeout_secs = 0;
            let _ = config.save();
        }
        body();
    }

    #[test]
    fn settings_show_displays_risk_gate_and_decisions_status() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings"));
            let output = last_message(&app);
            assert!(
                output.contains("Risk Gate ..... enabled"),
                "unexpected /settings output: {output}"
            );
            assert!(
                output.contains("Decision Chooser ..... enabled"),
                "unexpected /settings output: {output}"
            );
            assert!(
                output.contains("Decision Timeout ..... wait forever"),
                "unexpected /settings output: {output}"
            );
        });
    }

    #[test]
    fn settings_risk_gate_off_persists_and_reports() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings risk-gate off"));
            assert!(last_message(&app).contains("disabled"));
            assert!(!crate::config::Config::load().provider.risk_gate_enabled);
        });
    }

    #[test]
    fn settings_risk_gate_on_persists_and_reports() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings risk-gate off"));
            assert!(dispatch_local_command(&mut app, "/settings risk-gate on"));
            assert!(last_message(&app).contains("enabled"));
            assert!(crate::config::Config::load().provider.risk_gate_enabled);
        });
    }

    #[test]
    fn settings_risk_gate_invalid_value_shows_usage() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(
                &mut app,
                "/settings risk-gate maybe"
            ));
            assert!(last_message(&app).contains("Usage"));
        });
    }

    #[test]
    fn settings_bare_risk_gate_shows_usage() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings risk-gate"));
            assert!(last_message(&app).contains("Usage"));
        });
    }

    #[test]
    fn settings_decisions_off_persists_and_reports() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings decisions off"));
            assert!(last_message(&app).contains("disabled"));
            assert!(!crate::config::Config::load().features.decisions);
        });
    }

    #[test]
    fn settings_decisions_on_persists_and_reports() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings decisions off"));
            assert!(dispatch_local_command(&mut app, "/settings decisions on"));
            assert!(last_message(&app).contains("enabled"));
            assert!(crate::config::Config::load().features.decisions);
        });
    }

    #[test]
    fn settings_decisions_invalid_value_shows_usage() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(
                &mut app,
                "/settings decisions maybe"
            ));
            assert!(last_message(&app).contains("Usage"));
        });
    }

    #[test]
    fn settings_decision_timeout_persists_and_reports() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(
                &mut app,
                "/settings decision-timeout 30"
            ));
            assert!(last_message(&app).contains("30s"));
            assert_eq!(
                crate::config::Config::load().features.decision_timeout_secs,
                30
            );
            assert!(dispatch_local_command(
                &mut app,
                "/settings decision-timeout 0"
            ));
            assert!(last_message(&app).contains("wait forever"));
            assert_eq!(
                crate::config::Config::load().features.decision_timeout_secs,
                0
            );
        });
    }

    #[test]
    fn settings_decision_timeout_invalid_value_shows_usage() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(
                &mut app,
                "/settings decision-timeout soon"
            ));
            assert!(last_message(&app).contains("Usage"));
        });
    }

    #[test]
    fn settings_unknown_subcommand_shows_usage() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/settings frobnicate"));
            assert!(last_message(&app).contains("Usage"));
        });
    }

    #[test]
    fn non_settings_command_is_not_swallowed() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(!dispatch_local_command(&mut app, "/setting"));
        });
    }
}
