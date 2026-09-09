fn write_new_session_default(provider: &str, model: &str) {
    let path =
        std::path::PathBuf::from(std::env::var_os("JCODE_HOME").unwrap()).join("config.toml");
    std::fs::write(
        path,
        format!("[provider]\ndefault_provider = {provider:?}\ndefault_model = {model:?}\n"),
    )
    .unwrap();
    crate::config::invalidate_config_cache();
}

#[test]
fn new_session_default_ignores_later_auth_activation() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        crate::env::set_var("OPENAI_API_KEY", "test-openai-key");
        crate::env::set_var("ANTHROPIC_API_KEY", "test-anthropic-key");
        write_new_session_default("openai-api", "gpt-5.5");
        let template = MultiProvider::new_fast();
        assert_eq!(template.initial_provider, None);
        assert_eq!(template.model(), "gpt-5.5");

        // A later /login on another session changes process-wide runtime hints.
        // That is not an explicit daemon startup option for every future pane.
        activation::select_initial_runtime_provider_key("openai");
        write_new_session_default("anthropic-api", "claude-opus-4-6");
        let new_session = template.fork_for_new_session();
        assert_eq!(new_session.model(), "claude-opus-4-6");
        assert_eq!(template.model(), "gpt-5.5", "existing sessions stay put");
        assert_eq!(template.fork().model(), "gpt-5.5", "helper forks stay put");
        assert_eq!(
            MultiProvider::initial_provider_from_env(),
            Some(ActiveProvider::OpenAI),
            "creating a session must not mutate process-wide runtime hints"
        );

        write_new_session_default("openai-api", "gpt-5.4");
        assert_eq!(template.fork_for_new_session().model(), "gpt-5.4");
        assert_eq!(new_session.model(), "claude-opus-4-6");
    });
}

#[test]
fn new_session_default_preserves_explicit_daemon_startup_selection() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        crate::env::set_var("OPENAI_API_KEY", "test-openai-key");
        crate::env::set_var("ANTHROPIC_API_KEY", "test-anthropic-key");
        activation::select_initial_runtime_provider_key("openai");
        let template = MultiProvider::new_fast();
        template.set_model("openai-api:gpt-5.5").unwrap();
        assert_eq!(template.initial_provider, Some(ActiveProvider::OpenAI));

        write_new_session_default("anthropic-api", "claude-opus-4-6");
        assert_eq!(template.fork_for_new_session().model(), "gpt-5.5");
    });
}

#[test]
fn new_session_default_meta_muse_survives_openai_auth_activation() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        // The current-thread runtime is never driven, so catalog refresh tasks
        // cannot make network requests. Only local routing is exercised.
        crate::env::set_var("OPENAI_API_KEY", "test-openai-key");
        crate::env::set_var("META_MUSE_API_KEY", "test-meta-muse-key");
        external::register_openrouter_factory(|spec| {
            use external::OpenRouterRuntimeSpec;
            use jcode_provider_openrouter_runtime::OpenRouterProvider;
            let runtime = match spec {
                OpenRouterRuntimeSpec::Default | OpenRouterRuntimeSpec::OpenRouterApiKey => {
                    OpenRouterProvider::new()?
                }
                OpenRouterRuntimeSpec::CompatibleProfile(profile) => {
                    OpenRouterProvider::new_openai_compatible_profile_runtime(profile)?
                }
                OpenRouterRuntimeSpec::NamedProfile { name, config } => {
                    OpenRouterProvider::new_named_openai_compatible(&name, &config)?
                }
            };
            Ok(Arc::new(runtime) as Arc<dyn Provider>)
        });
        write_new_session_default("openai-api", "gpt-5.5");
        let template = MultiProvider::new_fast();
        activation::select_initial_runtime_provider_key("openai");
        write_new_session_default("meta-muse", "muse-spark-1.3-contributor");

        let new_session = template.fork_for_new_session();
        assert_eq!(new_session.model(), "muse-spark-1.3-contributor");
        assert_eq!(template.model(), "gpt-5.5");
    });
}
