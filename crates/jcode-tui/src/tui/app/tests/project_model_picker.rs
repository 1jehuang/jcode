// Project filtering must be resolved before the cache fast path, not only while
// constructing new rows. These tests open the actual picker with a warm cache.
fn project_picker_fixture(project: &std::path::Path) -> App {
    let mut app = create_test_app();
    app.session.working_dir = Some(project.to_string_lossy().into_owned());
    app.is_remote = true; // Same-host daemon, not an SSH client.
    app.remote_provider_name = Some("OpenAI".into());
    app.remote_provider_model = Some("gpt-5.3-codex".into());
    app.remote_model_options = [
        ("gpt-5.3-codex", "OpenAI", "openai-oauth"),
        ("deepseek/test-project", "OpenRouter", "openrouter"),
        ("claude-test-project", "Anthropic", "claude-api"),
        ("gpt-5.2-codex", "OpenAI", "openai-oauth"),
    ]
    .into_iter()
    .map(|(model, provider, method)| crate::provider::ModelRoute {
        model: model.into(),
        provider: provider.into(),
        api_method: method.into(),
        available: true,
        detail: String::new(),
        usage: None,
        cheapness: None,
    })
    .collect();
    app.remote_available_entries = app
        .remote_model_options
        .iter()
        .map(|r| r.model.clone())
        .collect();
    app
}

fn project_picker_has(app: &App, model: &str) -> bool {
    app.inline_interactive_state
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .any(|e| {
            e.name == model
                || e.name
                    .strip_prefix(model)
                    .is_some_and(|suffix| e.effort.is_some() && suffix.starts_with(" ("))
        })
}

fn write_project_picker_filter(project: &std::path::Path, providers: &str) {
    std::fs::write(
        project.join(".jcode.toml"),
        format!("[provider]\nmodel_picker_providers = {providers}\n"),
    )
    .unwrap();
}

fn with_project_picker_home(f: impl FnOnce()) {
    with_temp_jcode_home(|| {
        let _ssh = EnvRestoreGuard::capture(["JCODE_SSH_REMOTE"]);
        crate::env::remove_var("JCODE_SSH_REMOTE");
        let home = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap());
        std::fs::write(
            home.join("config.toml"),
            "[provider]\nmodel_picker_providers = ['openai']\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        f();
    });
}

#[test]
fn project_model_picker_override_edits_and_removal_invalidate_warm_cache() {
    with_project_picker_home(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut app = project_picker_fixture(dir.path());
        app.open_model_picker();
        assert!(!project_picker_has(&app, "deepseek/test-project"));
        assert!(app.model_picker_cache.is_some());

        write_project_picker_filter(dir.path(), "['openrouter']");
        app.open_model_picker();
        assert!(project_picker_has(&app, "deepseek/test-project"));
        assert!(
            project_picker_has(&app, "gpt-5.3-codex"),
            "active route remains visible"
        );
        assert!(!project_picker_has(&app, "claude-test-project"));
        assert_eq!(
            app.remote_model_options.len(),
            4,
            "presentation must not shrink the catalog"
        );

        write_project_picker_filter(dir.path(), "['anthropic']");
        app.open_model_picker();
        assert!(project_picker_has(&app, "claude-test-project"));
        assert!(!project_picker_has(&app, "deepseek/test-project"));

        std::fs::remove_file(dir.path().join(".jcode.toml")).unwrap();
        app.open_model_picker();
        assert!(!project_picker_has(&app, "claude-test-project"));
        assert!(!project_picker_has(&app, "deepseek/test-project"));
        assert!(project_picker_has(&app, "gpt-5.3-codex"));
    });
}

#[test]
fn project_model_picker_project_switch_empty_override_and_invalid_fallback() {
    with_project_picker_home(|| {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        write_project_picker_filter(first.path(), "['openrouter']");
        write_project_picker_filter(second.path(), "['anthropic']");
        let mut app = project_picker_fixture(first.path());
        app.open_model_picker();
        assert!(project_picker_has(&app, "deepseek/test-project"));

        app.session.working_dir = Some(second.path().to_string_lossy().into_owned());
        app.open_model_picker();
        assert!(project_picker_has(&app, "claude-test-project"));
        assert!(!project_picker_has(&app, "deepseek/test-project"));

        write_project_picker_filter(second.path(), "[]");
        app.open_model_picker();
        assert!(project_picker_has(&app, "claude-test-project"));
        assert!(project_picker_has(&app, "deepseek/test-project"));

        for text in [
            "not valid [toml",
            "[provider]\nmodel_picker_providers = 42",
            "[unrelated]\nsetting = true",
        ] {
            std::fs::write(second.path().join(".jcode.toml"), text).unwrap();
            app.open_model_picker();
            assert!(!project_picker_has(&app, "claude-test-project"));
            assert!(!project_picker_has(&app, "deepseek/test-project"));
        }
        app.session.working_dir = None;
        app.open_model_picker();
        assert!(!project_picker_has(&app, "deepseek/test-project"));
    });
}

#[test]
fn project_model_picker_ssh_ignores_client_project_and_global_filter() {
    with_project_picker_home(|| {
        let dir = tempfile::tempdir().unwrap();
        write_project_picker_filter(dir.path(), "['openrouter']");
        let mut app = project_picker_fixture(dir.path());
        crate::env::set_var("JCODE_SSH_REMOTE", "remote.example");
        app.open_model_picker();
        assert!(project_picker_has(&app, "claude-test-project"));
        assert!(project_picker_has(&app, "deepseek/test-project"));
    });
}

#[test]
fn project_model_picker_discards_inflight_build_after_filter_edit() {
    with_project_picker_home(|| {
        let dir = tempfile::tempdir().unwrap();
        write_project_picker_filter(dir.path(), "['openrouter']");
        let mut app = project_picker_fixture(dir.path());
        for i in 0..300 {
            let mut route = app.remote_model_options[1].clone();
            route.model = format!("deepseek/project-{i}");
            app.remote_available_entries.push(route.model.clone());
            app.remote_model_options.push(route);
        }
        app.open_model_picker();
        assert!(app.pending_model_picker_load.is_some());
        write_project_picker_filter(dir.path(), "['anthropic']");
        wait_for_model_picker_load(&mut app);
        assert!(
            app.model_picker_cache.is_none(),
            "stale background build must not seed cache"
        );

        app.open_model_picker();
        wait_for_model_picker_load(&mut app);
        assert!(project_picker_has(&app, "claude-test-project"));
        assert!(!project_picker_has(&app, "deepseek/project-0"));
        assert_eq!(app.remote_model_options.len(), 304);
    });
}
