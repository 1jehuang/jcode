use super::*;

fn route(model: &str, available: bool) -> ModelRoute {
    ModelRoute {
        model: model.to_string(),
        provider: "AWS Bedrock".to_string(),
        api_method: "bedrock".to_string(),
        available,
        detail: String::new(),
        usage: None,
        cheapness: None,
    }
}

/// The newest usable Claude in the catalog wins.
#[test]
fn bedrock_placeholder_promotes_to_newest_usable_claude() {
    let routes = vec![
        route(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, true),
        route("anthropic.claude-opus-6-20270101-v1:0", true),
        route("anthropic.claude-sonnet-4-20250514-v1:0", true),
        route("amazon.nova-pro-v1:0", true),
    ];
    assert_eq!(
        bedrock_promoted_default(
            bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
            &routes,
            Some("us-east-1")
        )
        .as_deref(),
        Some("anthropic.claude-opus-6-20270101-v1:0")
    );
}

/// The placeholder is the shipped flagship (Opus 5.5). A catalog that only
/// carries older releases must not demote the default to them.
#[test]
fn bedrock_placeholder_never_demotes_to_older_catalog_release() {
    let routes = vec![
        route(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, true),
        route("anthropic.claude-sonnet-4-20250514-v1:0", true),
        route("us.anthropic.claude-opus-4-6-v1", true),
        route("amazon.nova-pro-v1:0", true),
    ];
    assert_eq!(
        bedrock_promoted_default(
            bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
            &routes,
            Some("us-east-1")
        ),
        None
    );
}

/// Newer-but-unusable routes are skipped, next newest wins.
#[test]
fn bedrock_placeholder_skips_unusable_routes() {
    // A newer Opus needing a missing profile is unusable and skipped.
    let routes = vec![
        route("anthropic.claude-opus-6-20270101-v1:0", false),
        route("anthropic.claude-opus-5-6-20260101-v1:0", true),
    ];
    assert_eq!(
        bedrock_promoted_default(
            bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
            &routes,
            Some("us-east-1")
        )
        .as_deref(),
        Some("anthropic.claude-opus-5-6-20260101-v1:0")
    );
}

/// End to end: a cached catalog promotes a strictly newer Claude release,
/// never an older one; no catalog or only-older keeps the shipped flagship.
#[test]
fn new_bedrock_provider_starts_on_newest_cached_flagship() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = [
        "JCODE_HOME",
        "JCODE_BEDROCK_MODEL",
        "JCODE_BEDROCK_REGION",
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
    ];
    let saved: Vec<_> = keys.iter().map(|k| (*k, jcode_env::var_os(k))).collect();
    for key in &keys[1..] {
        crate::env::remove_var(key);
    }
    crate::env::set_var("JCODE_HOME", temp.path());

    let fresh = new_bedrock_provider();
    assert_eq!(
        fresh.model(),
        bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
        "no catalog: keep the shipped flagship rather than guess from the known list"
    );

    let cache = crate::storage::app_config_dir()
        .expect("config dir")
        .join("bedrock_models_cache.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();

    std::fs::write(
        &cache,
        serde_json::json!({
            "models": ["anthropic.claude-3-5-sonnet-20241022-v2:0", "amazon.nova-pro-v1:0"],
            "inference_profiles": [],
            "region": null,
            "fetched_at_rfc3339": "2026-10-01T00:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
    let older_only = new_bedrock_provider().model();

    std::fs::write(
        &cache,
        serde_json::json!({
            "models": [
                "anthropic.claude-3-5-sonnet-20241022-v2:0",
                "anthropic.claude-sonnet-4-20250514-v1:0",
                "anthropic.claude-opus-6-v1:0",
            ],
            "inference_profiles": [],
            "region": null,
            "fetched_at_rfc3339": "2026-10-01T00:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
    let upgraded = new_bedrock_provider().model();

    std::fs::write(
        &cache,
        serde_json::json!({
            "models": [
                "anthropic.claude-3-5-sonnet-20241022-v2:0",
                "anthropic.claude-opus-6-20270101-v1:0",
            ],
            "inference_profiles": [],
            "region": null,
            "fetched_at_rfc3339": "2026-10-01T00:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
    let promoted = new_bedrock_provider().model();

    crate::env::set_var(
        "JCODE_BEDROCK_MODEL",
        "anthropic.claude-3-5-haiku-20241022-v1:0",
    );
    let pinned = new_bedrock_provider().model();

    for (key, value) in saved {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    assert_eq!(
        older_only,
        bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
        "only-older catalog must not demote the shipped flagship"
    );
    assert_eq!(
        upgraded, "anthropic.claude-opus-6-v1:0",
        "catalog flagship strictly newer than the shipped default promotes"
    );
    assert_eq!(
        promoted, "anthropic.claude-opus-6-20270101-v1:0",
        "a newer catalog release still upgrades the default"
    );
    assert_eq!(pinned, "anthropic.claude-3-5-haiku-20241022-v1:0");
}

#[test]
fn bedrock_defaults_never_promote_a_global_or_foreign_route() {
    let routes = [
        route("global.anthropic.claude-opus-99", true),
        route("us.anthropic.claude-opus-5-6", true),
        route("eu.anthropic.claude-opus-5-5", true),
    ];
    let pick = |region| bedrock_promoted_default("anthropic.claude-opus-5", &routes, region);
    assert_eq!(
        pick(Some("us-west-2")).as_deref(),
        Some(routes[1].model.as_str())
    );
    assert_eq!(
        pick(Some("eu-central-1")).as_deref(),
        Some(routes[2].model.as_str())
    );
    assert!(pick(None).is_none());
    assert!(pick(Some("ca-central-1")).is_none());
}

#[test]
fn bedrock_explicit_model_is_never_replaced() {
    let routes = vec![route("us.anthropic.claude-opus-6-v1", true)];
    assert_eq!(
        bedrock_promoted_default("anthropic.claude-sonnet-4-20250514-v1:0", &routes, None),
        None
    );
}
