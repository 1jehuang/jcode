//! Regression tests for static-model / live-catalog merge behavior
//! across built-in and user-declared OpenAI-compatible provider profiles.

use crate::tests::{ENV_LOCK, EnvVarGuard};

/// Minimal one-shot `/models` endpoint: serves `body` to the first request.
fn spawn_models_server(body: &'static str) -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake provider server");
    let addr = listener.local_addr().expect("fake provider addr");
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut buf = vec![0u8; 8192];
        let _ = stream.read(&mut buf);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    });
    format!("http://{addr}/v1")
}

use crate::*;

#[test]
fn grok_subscription_discovers_models_in_its_own_cache_namespace() {
    let provider = OpenRouterProvider::new_grok_build_subscription("grok-4.6");
    assert!(provider.supports_model_catalog);
    assert_eq!(
        provider.foreground_cache_namespace().as_deref(),
        Some("grok-build")
    );
    provider.models_cache.blocking_write().models = vec![jcode_provider_openrouter::ModelInfo {
        id: "grok-future-release".into(),
        context_length: Some(900_000),
        ..Default::default()
    }];
    provider.models_cache.blocking_write().fetched = true;
    assert!(
        provider
            .available_models_display()
            .contains(&"grok-future-release".into())
    );
}

#[tokio::test]
async fn static_only_named_profile_refresh_never_resolves_auth_or_fetches() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let _key = EnvVarGuard::set("TEST_STATIC_ONLY_KEY", "test-key");
    let profile = jcode_base::config::NamedProviderConfig {
        base_url: "http://127.0.0.1:1/v1".to_string(),
        api_key_env: Some("TEST_STATIC_ONLY_KEY".to_string()),
        model_catalog: false,
        default_model: Some("configured-model".to_string()),
        ..Default::default()
    };
    let mut provider = OpenRouterProvider::new_named_openai_compatible("static-only", &profile)
        .expect("static-only profile initializes");
    provider.auth = Arc::new(|| anyhow::bail!("catalog must not resolve credentials"));
    assert!(provider.refresh_models().await.unwrap().is_empty());
    let summary = provider.refresh_model_catalog().await.unwrap();
    assert_eq!(
        provider.available_models_display(),
        vec!["configured-model"]
    );
    let _ = summary;
}

#[test]
fn named_profile_static_models_survive_live_catalog_refresh() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let _key = EnvVarGuard::set("TEST_NAMED_MERGE_KEY", "test-key");

    let profile = jcode_base::config::NamedProviderConfig {
        base_url: "https://llm.example.test/v1".to_string(),
        api_key_env: Some("TEST_NAMED_MERGE_KEY".to_string()),
        model_catalog: true,
        default_model: Some("my-custom-model".to_string()),
        models: vec![jcode_base::config::NamedProviderModelConfig {
            id: "my-custom-model".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let provider = OpenRouterProvider::new_named_openai_compatible("user-compat", &profile)
        .expect("named profile should initialize");
    assert!(provider.is_user_named_profile());
    assert!(provider.should_merge_static_models_with_live_catalog());

    // Simulate a completed background `/models` catalog refresh that does not
    // include the user's config-declared model.
    {
        let mut cache = provider.models_cache.blocking_write();
        cache.models = vec![jcode_provider_openrouter::ModelInfo {
            id: "vendor-live-model".to_string(),
            name: "vendor live model".to_string(),
            context_length: Some(128_000),
            pricing: Default::default(),
            created: None,
            ..Default::default()
        }];
        cache.fetched = true;
        cache.cached_at = Some(1);
    }

    let models = provider.available_models_display();
    assert!(
        models.iter().any(|m| m == "my-custom-model"),
        "config-declared model should survive live catalog refresh: {models:?}"
    );
    assert!(models.iter().any(|m| m == "vendor-live-model"));
}

/// A built-in profile keeps replace-after-fetch semantics: its `static_models`
/// are a pre-catalog fallback, not a user-authored list.
#[test]
fn builtin_profile_is_not_treated_as_user_named() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let _key = EnvVarGuard::set("CEREBRAS_API_KEY", "test-key");

    let profile = jcode_base::config::NamedProviderConfig {
        base_url: "https://api.cerebras.ai/v1".to_string(),
        api_key_env: Some("CEREBRAS_API_KEY".to_string()),
        model_catalog: true,
        ..Default::default()
    };

    let provider = OpenRouterProvider::new_named_openai_compatible("cerebras", &profile)
        .expect("builtin-shaped profile should initialize");
    assert!(!provider.is_user_named_profile());
    assert!(!provider.should_merge_static_models_with_live_catalog());
}

/// A `[providers.cerebras]` block that shadows a built-in name but points at a
/// different endpoint is still user-declared, so its models must be preserved.
#[test]
fn profile_shadowing_builtin_name_with_other_base_is_user_named() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let _key = EnvVarGuard::set("TEST_SHADOW_KEY", "test-key");

    let profile = jcode_base::config::NamedProviderConfig {
        base_url: "https://proxy.internal.test/v1".to_string(),
        api_key_env: Some("TEST_SHADOW_KEY".to_string()),
        model_catalog: true,
        models: vec![jcode_base::config::NamedProviderModelConfig {
            id: "shadowed-model".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let provider = OpenRouterProvider::new_named_openai_compatible("cerebras", &profile)
        .expect("shadowing profile should initialize");
    assert!(provider.is_user_named_profile());
    assert!(provider.should_merge_static_models_with_live_catalog());
}

/// End-to-end guard for issue #579: parse a real `config.toml` snippet, build
/// the provider from it, perform a live `/models` fetch whose catalog omits the
/// user's declared model, and assert the picker still offers it.
#[tokio::test]
async fn config_toml_models_survive_a_real_catalog_fetch() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");

    let api_base = spawn_models_server(
        r#"{
            "object": "list",
            "data": [
                {"id": "vendor-live-model", "object": "model", "context_length": 131072}
            ]
        }"#,
    );

    // Exactly the shape a user writes in ~/.jcode/config.toml.
    let toml_src = format!(
        r#"
base_url = "{api_base}"
auth = "none"
model_catalog = true
default_model = "vendor-live-model"

[[models]]
id = "my-custom-model"
context_window = 128000
"#
    );
    let profile: jcode_base::config::NamedProviderConfig =
        toml::from_str(&toml_src).expect("config.toml profile should parse");

    let provider = OpenRouterProvider::new_named_openai_compatible("mylocal", &profile)
        .expect("named profile should initialize");

    // Real HTTP catalog fetch, mirroring the background refresh that used to
    // drop config-declared models.
    provider
        .fetch_models()
        .await
        .expect("live catalog fetch should succeed");

    let models = provider.available_models_display();
    assert!(
        models.iter().any(|m| m == "my-custom-model"),
        "config.toml model must survive a live catalog fetch (and must not rely \
         on the current-model fallback): {models:?}"
    );
    assert!(
        models.iter().any(|m| m == "vendor-live-model"),
        "live catalog models must still be offered: {models:?}"
    );
}

/// A pinned `<model>@<Provider>` variant is routing syntax, not the catalog id.
/// OpenRouter's `/models` lists `stealth/space-bunny-alpha` while the pinned runtime
/// model is `stealth/space-bunny-alpha@Stealth`. Matching only the pinned form missed
/// every catalog entry, so `context_window()` fell through to the 200K default even
/// though the catalog entry carries `context_length` 1000000. Measured live: the panel
/// reported 200K while the on-disk catalog already carried the correct number.
#[tokio::test]
async fn pinned_variant_suffix_still_matches_the_catalog_entry() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let temp = tempfile::tempdir().expect("temp jcode home");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path().to_str().expect("utf8 temp path"));

    let api_base = spawn_models_server(
        r#"{
            "object": "list",
            "data": [
                {"id": "stealth/space-bunny-alpha", "object": "model", "context_length": 1000000}
            ]
        }"#,
    );

    let toml_src = format!(
        r#"
base_url = "{api_base}"
auth = "none"
model_catalog = true
default_model = "stealth/space-bunny-alpha"
"#
    );
    let profile: jcode_base::config::NamedProviderConfig =
        toml::from_str(&toml_src).expect("config.toml profile should parse");

    let provider = OpenRouterProvider::new_named_openai_compatible("orvariant", &profile)
        .expect("named profile should initialize");

    provider
        .fetch_models()
        .await
        .expect("live catalog fetch should succeed");

    // The pinned form the runtime actually carries.
    {
        let mut model = provider.model.try_write().expect("model lock");
        *model = "stealth/space-bunny-alpha@Stealth".to_string();
    }

    assert_eq!(
        provider.context_window(),
        1_000_000,
        "a pinned @Provider suffix must not hide the model from the catalog"
    );
}

/// Regression test for issue #607.
///
/// Every `new_named_openai_compatible()` constructor sets the process-global
/// `JCODE_OPENROUTER_CACHE_NAMESPACE` env var, so with several named profiles
/// in one process the last one constructed wins and every profile's foreground
/// cache read/write collides on a single `<last-profile>_models.json`. The
/// picker then shows another provider's catalog, or refetches and clobbers it,
/// which is why the model list did not survive a relaunch.
#[test]
fn named_profiles_keep_distinct_disk_cache_namespaces() {
    let _lock = ENV_LOCK.lock();
    let temp = tempfile::tempdir().expect("temp jcode home");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path().to_str().expect("utf8 temp path"));
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let _key = EnvVarGuard::set("TEST_NS_KEY", "test-key");

    let make_profile = |base_url: &str| jcode_base::config::NamedProviderConfig {
        base_url: base_url.to_string(),
        api_key_env: Some("TEST_NS_KEY".to_string()),
        model_catalog: true,
        ..Default::default()
    };

    // Construct "first" then "second"; the env var now points at "second".
    let first = OpenRouterProvider::new_named_openai_compatible(
        "first",
        &make_profile("https://first.models.test/v1"),
    )
    .expect("first profile");
    let second = OpenRouterProvider::new_named_openai_compatible(
        "second",
        &make_profile("https://second.models.test/v1"),
    )
    .expect("second profile");

    assert!(first.is_user_named_profile());
    assert!(second.is_user_named_profile());
    assert_eq!(
        first.foreground_cache_namespace().as_deref(),
        Some("first"),
        "each named profile must use its own namespace, not the env var winner"
    );
    assert_eq!(
        second.foreground_cache_namespace().as_deref(),
        Some("second")
    );

    // Write a distinct on-disk cache for each namespace.
    let cache_dir = temp.path().join("cache");
    std::fs::create_dir_all(&cache_dir).expect("create cache dir");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    for (namespace, api_base, model_id) in [
        ("first", "https://first.models.test/v1", "first-only-model"),
        (
            "second",
            "https://second.models.test/v1",
            "second-only-model",
        ),
    ] {
        let cache = serde_json::json!({
            "cached_at": now,
            "source_api_base": api_base,
            "models": [{ "id": model_id }],
        });
        std::fs::write(
            cache_dir.join(format!("{namespace}_models.json")),
            serde_json::to_string(&cache).expect("serialize cache"),
        )
        .expect("write cache");
    }

    // Each provider must read only its own cache, even though the env var
    // points at "second".
    let first_entry = first
        .load_usable_model_disk_cache_entry()
        .expect("first profile should find its own cache");
    assert_eq!(first_entry.models.len(), 1);
    assert_eq!(first_entry.models[0].id, "first-only-model");

    let second_entry = second
        .load_usable_model_disk_cache_entry()
        .expect("second profile should find its own cache");
    assert_eq!(second_entry.models[0].id, "second-only-model");
}

/// Regression test for issue #2754: OpenCode Go returns context, input, and
/// output token limits under a nested `limit` object. Verify both live fetches
/// and cold-start disk-cache reads resolve the advertised context window
/// instead of falling back to DEFAULT_CONTEXT_LIMIT (200_000).
#[tokio::test]
async fn opencode_go_nested_limit_resolves_context_window_live_and_from_disk_cache() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let temp = tempfile::tempdir().expect("temp jcode home");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path().to_str().expect("utf8 temp path"));

    let api_base = spawn_models_server(
        r#"{
            "object": "list",
            "data": [
                {
                    "id": "muse-ember-1.1",
                    "object": "model",
                    "owned_by": "opencode",
                    "name": "Muse Ember 1.1",
                    "limit": {"context": 1048576, "output": 270000}
                },
                {
                    "id": "hy4-flash",
                    "object": "model",
                    "owned_by": "opencode",
                    "name": "Hy4 flash",
                    "limit": {"context": 1048576, "input": 983040, "output": 65536}
                },
                {
                    "id": "input-only-model",
                    "object": "model",
                    "owned_by": "opencode",
                    "name": "Input Only Model",
                    "limit": {"input": 983040, "output": 65536}
                }
            ]
        }"#,
    );

    let profile = jcode_base::config::NamedProviderConfig {
        base_url: api_base,
        auth: jcode_base::config::NamedProviderAuth::None,
        model_catalog: true,
        default_model: Some("muse-ember-1.1".to_string()),
        ..Default::default()
    };

    let provider = OpenRouterProvider::new_named_openai_compatible("opencode-go-test", &profile)
        .expect("provider should initialize");
    provider
        .fetch_models()
        .await
        .expect("OpenCode Go catalog fetch should succeed");

    let fresh = OpenRouterProvider::new_named_openai_compatible("opencode-go-test", &profile)
        .expect("cold-start provider should initialize");
    assert!(fresh.models_cache.try_read().unwrap().models.is_empty());

    let persisted = fresh
        .load_usable_model_disk_cache_entry()
        .expect("persisted disk cache should load");
    let persisted_hy4 = persisted
        .models
        .iter()
        .find(|m| m.id == "hy4-flash")
        .expect("hy4-flash persisted");
    assert_eq!(persisted_hy4.context_length, Some(1_048_576));
    assert_eq!(persisted_hy4.max_input_tokens, Some(983_040));
    assert_eq!(persisted_hy4.max_output_tokens, Some(65_536));

    for (model_id, expected_window) in [
        ("muse-ember-1.1", 1_048_576usize),
        ("hy4-flash", 1_048_576usize),
        ("input-only-model", 983_040usize),
    ] {
        provider.set_model(model_id).expect("select live model");
        fresh.set_model(model_id).expect("select cold model");
        assert_eq!(
            provider.context_window(),
            expected_window,
            "live: {model_id}"
        );
        assert_eq!(fresh.context_window(), expected_window, "disk: {model_id}");
    }
}
