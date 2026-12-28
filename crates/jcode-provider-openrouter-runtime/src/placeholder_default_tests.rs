use super::*;
use crate::tests::{ENV_LOCK, EnvVarGuard, isolate_openrouter_autodetect_env, make_provider};
use jcode_provider_openrouter::save_disk_cache_with_source_for_namespace;

const FUTURE: &str = "anthropic/claude-opus-99.1";

fn promoted(catalog: &[&str]) -> Option<String> {
    let models: Vec<_> = catalog
        .iter()
        .map(|id| ModelInfo {
            id: (*id).to_owned(),
            ..Default::default()
        })
        .collect();
    select_promoted_default("openrouter", DEFAULT_MODEL, &models)
}

fn future_catalog() -> [ModelInfo; 2] {
    [DEFAULT_MODEL, FUTURE].map(|id| ModelInfo {
        id: id.into(),
        ..Default::default()
    })
}

#[test]
fn placeholder_default_is_current_flagship() {
    assert_eq!(DEFAULT_MODEL, "anthropic/claude-opus-5.6");
}

#[test]
fn placeholder_default_promotes_to_newest_flagship() {
    let catalog = [
        "anthropic/claude-sonnet-4",
        "anthropic/claude-haiku-4.5",
        "anthropic/claude-opus-4.6",
        "anthropic/claude-opus-5.5",
        DEFAULT_MODEL,
        FUTURE,
        "anthropic/claude-opus-99.2-mini",
        "openai/gpt-5.5",
        "deepseek/deepseek-v4-pro",
    ];
    assert_eq!(promoted(&catalog).as_deref(), Some(FUTURE));
}

#[test]
fn placeholder_default_can_use_the_curated_alternative_when_the_default_is_absent() {
    let catalog = ["anthropic/claude-opus-5.5", "openai/gpt-5.5"];
    assert_eq!(
        promoted(&catalog).as_deref(),
        Some("anthropic/claude-opus-5.5")
    );
}

#[test]
fn placeholder_default_never_overrides_a_chosen_model() {
    for choice in [DEFAULT_MODEL, "deepseek/deepseek-v4-pro"] {
        let provider = make_provider();
        provider.set_model(choice).unwrap();
        provider.promote_placeholder_default_model(&future_catalog());
        assert_eq!(provider.model(), choice);
    }

    let provider = make_provider();
    provider
        .set_model(&format!("{DEFAULT_MODEL}@Anthropic"))
        .unwrap();
    provider.promote_placeholder_default_model(&future_catalog());
    assert_eq!(provider.model(), DEFAULT_MODEL);
    assert_eq!(
        provider
            .explicit_provider_pin_for_current_model()
            .as_deref(),
        Some("Anthropic")
    );
}

#[test]
fn automatic_default_can_follow_refresh_but_not_override_env_or_profile() {
    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _key = EnvVarGuard::set(DEFAULT_API_KEY_NAME, "test");
    let automatic = OpenRouterProvider::new().unwrap();
    let configured = {
        let _model = EnvVarGuard::set("JCODE_OPENROUTER_MODEL", DEFAULT_MODEL);
        OpenRouterProvider::new().unwrap()
    };
    let profile = jcode_base::config::NamedProviderConfig {
        base_url: DEFAULT_API_BASE.to_string(),
        provider_type: jcode_base::config::NamedProviderType::OpenRouter,
        auth: jcode_base::config::NamedProviderAuth::None,
        default_model: Some(DEFAULT_MODEL.into()),
        ..Default::default()
    };
    let named = OpenRouterProvider::new_named_openai_compatible("custom", &profile).unwrap();

    assert_eq!(automatic.model(), DEFAULT_MODEL);
    automatic.promote_placeholder_default_model(&[ModelInfo {
        id: "anthropic/claude-opus-5.5".into(),
        ..Default::default()
    }]);
    assert_eq!(automatic.model(), "anthropic/claude-opus-5.5");
    automatic.promote_placeholder_default_model(&future_catalog());
    assert_eq!(automatic.model(), FUTURE);
    for provider in [configured, named] {
        provider.promote_placeholder_default_model(&future_catalog());
        assert_eq!(provider.model(), DEFAULT_MODEL);
    }
}

#[tokio::test]
async fn delayed_catalog_does_not_reselect_on_resume_or_after_assistant_output() {
    for (history, resume) in [
        (vec![], Some("saved")),
        (vec![Message::assistant_text("previous")], None),
    ] {
        let provider = make_provider();
        {
            let mut cache = provider.models_cache.write().await;
            cache.models = future_catalog().to_vec();
            cache.fetched = true;
        }
        assert_eq!(
            provider.model_for_request(&history, resume).await,
            DEFAULT_MODEL
        );
        assert!(!provider.catalog_default_pending());
        assert_eq!(provider.model_for_request(&[], None).await, DEFAULT_MODEL);
    }
}

#[tokio::test]
async fn first_request_uses_a_newer_catalog_shared_by_an_unpinned_fork() {
    let provider = make_provider();
    let fork = provider.fork();
    fork.set_model(DEFAULT_MODEL).unwrap();
    {
        let mut cache = provider.models_cache.write().await;
        cache.models = future_catalog().to_vec();
        cache.fetched = true;
    }
    assert_eq!(provider.model_for_request(&[], None).await, FUTURE);
    assert_eq!(fork.model(), DEFAULT_MODEL);
    provider.promote_placeholder_default_model(&[ModelInfo {
        id: DEFAULT_MODEL.into(),
        ..Default::default()
    }]);
    assert_eq!(provider.model(), FUTURE);
}

#[test]
fn standard_openrouter_uses_its_own_warm_cache_after_a_profile_switch() {
    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _key = EnvVarGuard::set(DEFAULT_API_KEY_NAME, "test");
    jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
        "openrouter",
        &future_catalog(),
        Some(DEFAULT_API_BASE),
    );
    let normal = OpenRouterProvider::new().unwrap();
    let dedicated = OpenRouterProvider::new_openrouter_api_key_runtime().unwrap();
    let _sibling = EnvVarGuard::set("JCODE_OPENROUTER_CACHE_NAMESPACE", "other");
    for runtime in [normal, dedicated] {
        assert_eq!(runtime.model(), FUTURE);
        assert_eq!(
            runtime.foreground_cache_namespace().as_deref(),
            Some("openrouter")
        );
        assert!(runtime.load_usable_model_disk_cache_entry().is_some());
    }
}

#[test]
fn builtin_profile_uses_its_own_fresh_catalog_but_not_after_an_explicit_choice() {
    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let profile = jcode_base::provider_catalog::ZAI_PROFILE;
    let _key = EnvVarGuard::set(profile.api_key_env, "test");
    let info = |id: &str, created| ModelInfo {
        id: id.to_owned(),
        created: Some(created),
        ..Default::default()
    };
    jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
        profile.id,
        &[info("foreign-model", 10)],
        Some("https://elsewhere.example/v1"),
    );
    jcode_base::provider_catalog::force_apply_openai_compatible_profile_env(Some(profile));
    let automatic = OpenRouterProvider::new().unwrap();
    let direct = OpenRouterProvider::new_openai_compatible_profile_runtime(profile).unwrap();
    let manual = OpenRouterProvider::new().unwrap();
    let offline = profile.default_model.unwrap();
    assert_eq!(automatic.model(), offline);
    manual.set_model(offline).unwrap();
    let _sibling = EnvVarGuard::set("JCODE_OPENROUTER_CACHE_NAMESPACE", "minimax");
    let catalog = [
        info(offline, 1),
        info("glm-99.10", 4),
        info("glm-100-flash", 5),
        info("text-embedding-900", 6),
    ];
    for provider in [automatic, direct] {
        assert_eq!(
            provider.foreground_cache_namespace().as_deref(),
            Some(profile.id)
        );
        provider.promote_placeholder_default_model(&catalog);
        assert_eq!(provider.model(), "glm-99.10");
    }
    manual.promote_placeholder_default_model(&catalog);
    assert_eq!(manual.model(), offline);
    for id in [
        "openai-compatible",
        "muse-subscription",
        "unrecognized-profile",
    ] {
        assert_eq!(select_promoted_default(id, offline, &catalog), None);
    }
}

#[tokio::test]
async fn first_request_freezes_the_default_for_this_conversation() {
    let provider = make_provider();
    assert_eq!(provider.model_for_request(&[], None).await, DEFAULT_MODEL);
    provider.promote_placeholder_default_model(&future_catalog());
    assert_eq!(provider.model(), DEFAULT_MODEL);
}

#[test]
fn placeholder_default_stays_when_catalog_has_nothing_better() {
    assert_eq!(promoted(&["deepseek/deepseek-v4-pro"]), None);
    assert_eq!(promoted(&[]), None);
    assert_eq!(promoted(&[DEFAULT_MODEL]), None);
}

#[test]
fn local_profiles_never_offer_an_implicit_openrouter_model() {
    use jcode_base::provider_catalog::{
        LMSTUDIO_PROFILE, OLLAMA_PROFILE, force_apply_openai_compatible_profile_env,
    };

    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let model = "future-local:42b";
    let catalog = parse_openai_compatible_models_response(
        r#"{"object":"list","data":[{"id":"text-embedding-local","object":"model"},{"id":"future-local:42b","object":"model"}]}"#,
    ).unwrap();
    for profile in [OLLAMA_PROFILE, LMSTUDIO_PROFILE] {
        jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
            profile.id,
            &catalog,
            Some("https://foreign.example.test/v1"),
        );
        force_apply_openai_compatible_profile_env(Some(profile));
        let automatic = OpenRouterProvider::new().unwrap();
        let direct = OpenRouterProvider::new_openai_compatible_profile_runtime(profile).unwrap();
        for provider in [automatic, direct] {
            assert!(!jcode_provider_core::is_listable_model_name(
                &provider.model()
            ));
            assert!(provider.model_routes().is_empty());
            assert!(provider.available_models_for_switching().is_empty());
            provider.promote_placeholder_default_model(&catalog[..1]);
            assert!(!jcode_provider_core::is_listable_model_name(
                &provider.model()
            ));
            provider.promote_placeholder_default_model(&catalog);
            assert_eq!(provider.model(), model);
            provider
                .set_model(&format!("{}:{DEFAULT_MODEL}", profile.id))
                .unwrap();
            provider.promote_placeholder_default_model(&catalog);
            assert_eq!(provider.model(), DEFAULT_MODEL);
            assert_eq!(provider.fork().model(), DEFAULT_MODEL);
        }
        jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
            profile.id,
            &catalog,
            Some(profile.api_base),
        );
        let warm = OpenRouterProvider::new().unwrap();
        assert_eq!(warm.model(), model);
        assert!(warm.model_routes().iter().any(|r| r.available
            && r.model == model
            && r.api_method == format!("openai-compatible:{}", profile.id)));
        // A new catalog that only has embeddings must retire a previously
        // selected automatic model, not send the old cached ID to the server.
        warm.promote_placeholder_default_model(&catalog[..1]);
        assert!(warm.model().is_empty());
        assert!(warm.catalog_default_pending());
        {
            let _base = EnvVarGuard::set(
                "JCODE_OPENROUTER_API_BASE",
                "https://foreign.example.test/v1",
            );
            let foreign = OpenRouterProvider::new().unwrap();
            assert!(foreign.model().is_empty());
            assert!(!foreign.catalog_default_pending());
        }
        let _pin = EnvVarGuard::set("JCODE_OPENROUTER_MODEL", "qwen3:8b");
        let explicit = OpenRouterProvider::new().unwrap();
        explicit.promote_placeholder_default_model(&catalog);
        assert_eq!(explicit.model(), "qwen3:8b");
    }
}

#[test]
fn automatic_local_models_require_an_unambiguous_local_chat_choice() {
    let info = |id: &str| ModelInfo {
        id: id.into(),
        ..Default::default()
    };
    for id in ["ollama", "lmstudio"] {
        assert_eq!(select_promoted_default(id, "", &[info("bad\nmodel")]), None);
        let mut models = [info("future-local:42b"), info("other-future:1b")];
        for _ in 0..2 {
            assert_eq!(select_promoted_default(id, "", &models), None);
            models.reverse();
        }
    }
    for tag in ["future:cloud", "future:42b-cloud", "future:CLOUD"] {
        let mut cloud = info(tag);
        for created in [None, Some(1_900_000_000)] {
            cloud.created = created;
            assert_eq!(
                select_promoted_default("ollama", "", std::slice::from_ref(&cloud)),
                None
            );
        }
    }
    // A singleton catalog is not a license to set a custom endpoint's default.
    for id in ["openai-compatible", "custom", "muse-subscription"] {
        assert_eq!(
            select_promoted_default(id, "", &[info("future-local:42b")]),
            None
        );
    }
    // Do not translate paid model IDs based on an undated catalog.
    assert_eq!(
        select_promoted_default(
            "deepseek",
            "deepseek-v4-flash",
            &[info("deepseek-flash"), info("deepseek-v4-pro")],
        ),
        None
    );
}

#[test]
fn ollama_cloud_routes_are_selectable_but_never_implicit_after_login() {
    use jcode_base::auth::lifecycle::{
        AuthActivationResult, globally_preferred_default_route,
        provider_model_to_select_after_auth,
        provider_model_to_select_after_auth_with_configured_default,
    };
    use jcode_base::provider_catalog::OLLAMA_PROFILE;

    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    for cloud in ["future:cloud", "future:42B-CLOUD"] {
        save_disk_cache_with_source_for_namespace(
            OLLAMA_PROFILE.id,
            &[ModelInfo {
                id: cloud.into(),
                created: Some(1_900_000_000),
                ..Default::default()
            }],
            Some(OLLAMA_PROFILE.api_base),
        );
        let provider =
            OpenRouterProvider::new_openai_compatible_profile_runtime(OLLAMA_PROFILE).unwrap();
        assert!(provider.model().is_empty());
        let mut routes = provider.model_routes();
        assert_eq!(routes.len(), 1);
        assert!(routes[0].available && routes[0].model == cloud);
        let activation = AuthActivationResult {
            provider_id: Some(OLLAMA_PROFILE.id.into()),
            activated_model: Some(cloud.into()),
            ..Default::default()
        };
        assert!(globally_preferred_default_route(&routes).is_none());
        assert!(provider_model_to_select_after_auth(&activation, None, &routes).is_none());
        let configured = |spec: &str| {
            provider_model_to_select_after_auth_with_configured_default(
                &activation,
                Some(spec),
                None,
                &routes,
            )
        };
        assert!(configured(&format!("openrouter:{cloud}")).is_none());
        let pin = format!("ollama:{cloud}");
        assert_eq!(configured(&pin).as_deref(), Some(cloud));
        assert_eq!(configured(cloud).as_deref(), Some(cloud));
        provider.set_model(&pin).unwrap();
        assert_eq!(provider.fork().model(), cloud);

        let mut local = routes[0].clone();
        local.model = "future:latest".into();
        routes.push(local);
        assert_eq!(
            globally_preferred_default_route(&routes).unwrap().model,
            "future:latest"
        );
        assert_eq!(
            provider_model_to_select_after_auth(&activation, None, &routes).as_deref(),
            Some("future:latest")
        );
        let mut other = routes[0].clone();
        other.api_method = "openai-compatible:custom".into();
        routes.push(other);
        // A duplicate ID from a different route is not consent to switch.
        assert!(provider_model_to_select_after_auth(&activation, Some(cloud), &routes).is_none());
        assert_eq!(
            globally_preferred_default_route(&routes[2..])
                .unwrap()
                .model,
            cloud
        );
    }
}

#[tokio::test]
async fn local_model_required_before_any_chat_request() {
    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let mut provider = OpenRouterProvider::new_openai_compatible_profile_runtime(
        jcode_base::provider_catalog::LMSTUDIO_PROFILE,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    provider.api_base = format!("http://{}/v1", listener.local_addr().unwrap());
    provider.client = Client::builder().no_proxy().build().unwrap();
    let messages = [Message::user("test")];
    let result = tokio::select! {
        _ = listener.accept() => panic!("unselected model opened a connection"),
        result = provider.complete(&messages, &[], "", None) => result,
    };
    let Err(error) = result else {
        panic!("a local profile without a model must not start inference");
    };
    assert_eq!(
        error.to_string(),
        jcode_provider_core::models::LOCAL_CHAT_MODEL_REQUIRED
    );
    assert!(provider.catalog_default_pending());

    // Simulate the same asynchronous discovery that updates sibling forks.
    let resumed = provider.fork();
    {
        let mut cache = provider.models_cache.write().await;
        cache.models = vec![ModelInfo {
            id: "future-model:latest".into(),
            ..Default::default()
        }];
        cache.fetched = true;
    }
    assert!(
        resumed
            .complete(&messages, &[], "", Some("saved"))
            .await
            .is_err()
    );
    assert!(!resumed.catalog_default_pending());
    assert!(resumed.model().is_empty());
    assert_eq!(
        provider.model_for_request(&messages, None).await,
        "future-model:latest"
    );
    assert!(!provider.catalog_default_pending());
    provider.promote_placeholder_default_model(&[ModelInfo {
        id: "newer-local:7b".into(),
        ..Default::default()
    }]);
    assert_eq!(provider.model(), "future-model:latest");
}
