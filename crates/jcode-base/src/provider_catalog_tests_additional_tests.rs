use super::*;

#[test]
fn named_provider_profile_resolves_endpoint_auth_and_default_model() {
    let profile = crate::config::NamedProviderConfig {
        base_url: " http://127.0.0.1:8080/v1/ ".to_string(),
        api_key_env: Some("MY_LOCAL_KEY".to_string()),
        default_model: Some("qwen3-coder".to_string()),
        models: vec![crate::config::NamedProviderModelConfig {
            id: "vision-only".to_string(),
            input: vec!["image".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    };

    let resolved =
        resolve_named_provider_openai_compatible_profile("local-llm", &profile).expect("resolved");
    assert_eq!(resolved.id, "local-llm");
    assert_eq!(resolved.display_name, "local-llm");
    assert_eq!(resolved.api_base, "http://127.0.0.1:8080/v1");
    assert_eq!(resolved.api_key_env, "MY_LOCAL_KEY");
    assert_eq!(resolved.default_model.as_deref(), Some("qwen3-coder"));
    assert!(!resolved.requires_api_key);
    assert_eq!(resolved.auth_header, None);
}

#[test]
fn named_provider_profile_falls_back_to_first_text_model_and_inline_key_env() {
    let profile = crate::config::NamedProviderConfig {
        base_url: "https://gateway.example.com/v1".to_string(),
        models: vec![
            crate::config::NamedProviderModelConfig {
                id: "vision-only".to_string(),
                input: vec!["image".to_string()],
                ..Default::default()
            },
            crate::config::NamedProviderModelConfig {
                id: "text-model".to_string(),
                input: vec!["text".to_string()],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let resolved =
        resolve_named_provider_openai_compatible_profile("My Gateway", &profile).expect("resolved");
    assert_eq!(resolved.default_model.as_deref(), Some("text-model"));
    assert!(resolved.requires_api_key);
    assert_eq!(resolved.api_key_env, "JCODE_PROVIDER_MY_GATEWAY_API_KEY");
    assert_eq!(resolved.auth_header, None);
}

#[test]
fn named_provider_header_auth_uses_configured_or_default_header() {
    let custom = crate::config::NamedProviderConfig {
        base_url: "https://gateway.example.com/v1".to_string(),
        auth: crate::config::NamedProviderAuth::Header,
        auth_header: Some("x-api-key".to_string()),
        ..Default::default()
    };
    let resolved =
        resolve_named_provider_openai_compatible_profile("custom", &custom).expect("resolved");
    assert_eq!(resolved.auth_header.as_deref(), Some("x-api-key"));

    let defaulted = crate::config::NamedProviderConfig {
        base_url: "https://gateway.example.com/v1".to_string(),
        auth: crate::config::NamedProviderAuth::Header,
        ..Default::default()
    };
    let resolved = resolve_named_provider_openai_compatible_profile("defaulted", &defaulted)
        .expect("resolved");
    assert_eq!(resolved.auth_header.as_deref(), Some("api-key"));
}

#[test]
fn named_provider_none_auth_never_requires_key() {
    let profile = crate::config::NamedProviderConfig {
        base_url: "https://gateway.example.com/v1".to_string(),
        auth: crate::config::NamedProviderAuth::None,
        requires_api_key: Some(true),
        ..Default::default()
    };
    let resolved =
        resolve_named_provider_openai_compatible_profile("no-auth", &profile).expect("resolved");
    assert!(!resolved.requires_api_key);
    assert_eq!(resolved.auth_header, None);
}

#[test]
fn anthropic_compatible_named_provider_is_not_doctor_drivable() {
    let profile = crate::config::NamedProviderConfig {
        provider_type: crate::config::NamedProviderType::AnthropicCompatible,
        base_url: "https://anthropic.example.com".to_string(),
        ..Default::default()
    };
    assert!(resolve_named_provider_openai_compatible_profile("claude-proxy", &profile).is_none());
}

#[test]
fn conifer_static_fallback_preserves_catalog_except_unverified_together_alias() {
    let profile = openai_compatible_profile_by_id("conifer").expect("Conifer profile");
    let models = openai_compatible_profile_static_models(profile);

    assert_eq!(models.len(), 95);
    assert_eq!(models.first().map(String::as_str), Some("claude-fable-5"));
    assert_eq!(models.last().map(String::as_str), Some("gemma-3-27b"));
    assert!(models.iter().any(|model| model == "gpt-5.6-sol"));
    assert!(models.iter().any(|model| model == "nemotron-3-ultra"));
    assert!(
        !models
            .iter()
            .any(|model| model == "nemotron-3-ultra-together")
    );
    assert_eq!(
        openai_compatible_profile_context_limit("conifer", "nemotron-3-ultra-together"),
        None,
        "an undocumented Together route must not inherit DeepInfra's window"
    );
}

#[test]
fn conifer_context_limits_match_public_catalog_snapshot() {
    // Exact observations from /v1/catalog, 2026-09-16. Source/hash and refresh
    // policy are documented in docs/CONIFER_PROVIDER.md (issue #1274).
    let expected = [
        ("grok-4.6", 500_000),
        ("grok-4.5", 500_000),
        ("grok-4.3", 1_000_000),
        ("seed-2.0-pro", 256_000),
        ("seed-2.0-code", 256_000),
        ("seed-2.0-mini", 256_000),
        ("step-3.7-flash", 262_144),
        ("step-3.7-flash-novita", 262_144),
        ("hy3", 262_144),
        ("hy3-tencent", 262_144),
        ("hy3-novita", 262_144),
        ("ling-3.0-flash", 131_072),
        ("inkling", 524_288),
        ("inkling-small", 524_288),
        ("nemotron-3-ultra", 262_144),
        ("nemotron-3-super-120b", 262_144),
        ("nemotron-3.5-lightning", 262_144),
        ("mistral-large-latest", 256_000),
        ("mistral-medium-latest", 256_000),
        ("mistral-small-latest", 256_000),
        ("command-a-cohere", 256_000),
        ("llama-4-maverick", 1_048_576),
        ("llama-4-scout", 327_680),
        ("gemma-4-31b", 128_000),
    ];
    let limits = openai_compatible_profile_static_context_limits(CONIFER_PROFILE);
    for (model, limit) in expected {
        assert_eq!(limits.get(model), Some(&limit), "{model}");
        assert_eq!(
            openai_compatible_profile_context_limit(" CONIFER ", &model.to_uppercase()),
            Some(limit),
            "{model}"
        );
        assert_eq!(
            openai_compatible_profile_context_limit("openrouter", model),
            jcode_provider_core::models::open_weight_family_context_limit(model),
            "Conifer metadata must not leak into other profiles: {model}"
        );
    }
    assert_eq!(
        openai_compatible_profile_context_limit("conifer", "grok-4.6-unknown"),
        None
    );
    assert_eq!(
        openai_compatible_profile_context_limit("conifer", "kimi-k3"),
        jcode_provider_core::models::open_weight_family_context_limit("kimi-k3"),
        "existing shared family fallback must remain intact"
    );
}
