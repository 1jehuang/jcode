// Purpose: Test that documented configuration examples parse and round-trip.
use super::*;

#[cfg(test)]
#[test]
fn kagi_websearch_documented_config_parses() {
    let docs = include_str!("../../../../docs/kagi-web-search.md");
    let example = docs
        .split("```toml\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    let config: Config = toml::from_str(example).unwrap();
    assert_eq!(config.websearch.engine, WebSearchEngine::Kagi);
    assert!(!config.websearch.native_enabled());
    assert!(config.websearch.fallback_engines.is_empty());
    assert_eq!(config.websearch.kagi_api_key_env, "KAGI_API_KEY");
    let encoded = toml::to_string(&config.websearch).unwrap();
    let decoded: WebSearchConfig = toml::from_str(&encoded).unwrap();
    assert_eq!(decoded.engine, WebSearchEngine::Kagi);
    assert_eq!(decoded.kagi_api_key_env, "KAGI_API_KEY");
}

#[cfg(test)]
#[test]
fn custom_websearch_config_toml_roundtrip() {
    let input = r#"
engine = "custom"
prefer_native = false
fallback_engines = []
[custom]
endpoint = "https://search.example.test/api"
method = "POST"
query_param = "search"
count_param = "limit"
params = { format = "json" }
body = { options = { safe = true } }
headers = { Accept = "application/json" }
header_env = { Authorization = "SEARCH_AUTH" }
results_pointer = "/data/hits"
title_pointer = "/name"
url_pointer = "/link"
snippet_pointer = "/summary"
"#;
    let config: WebSearchConfig = toml::from_str(input).unwrap();
    assert_eq!(config.engine, WebSearchEngine::Custom);
    assert!(!config.native_enabled());
    assert_eq!(
        WebSearchEngine::parse("custom"),
        Some(WebSearchEngine::Custom)
    );
    assert!(WebSearchEngine::Custom.is_local());
    assert_eq!(WebSearchEngine::Custom.as_str(), "custom");
    let encoded = toml::to_string(&config).unwrap();
    let decoded: WebSearchConfig = toml::from_str(&encoded).unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap(),
        serde_json::to_value(decoded).unwrap()
    );
    let no_count: CustomWebSearchConfig =
        toml::from_str("endpoint = 'https://example.test'").unwrap();
    assert!(no_count.count_param.is_none());
    assert_eq!(no_count.method, CustomWebSearchMethod::Get);
    assert!(WebSearchConfig::default().custom.is_none());
}

#[cfg(test)]
#[test]
fn agents_jev_models_parse_and_default_unset() {
    let config: AgentsConfig = toml::from_str(
        r#"
memory_jev_model = "typesafe/jev-1.14"
browser_jev_model = "typesafe/jev-1.14"
voice_jev_model = "typesafe/jev-1.14"
"#,
    )
    .unwrap();
    assert_eq!(
        config.memory_jev_model.as_deref(),
        Some("typesafe/jev-1.14")
    );
    assert_eq!(
        config.browser_jev_model.as_deref(),
        Some("typesafe/jev-1.14")
    );
    assert_eq!(config.voice_jev_model.as_deref(), Some("typesafe/jev-1.14"));
    let defaults = AgentsConfig::default();
    assert!(defaults.memory_jev_model.is_none());
    assert!(defaults.browser_jev_model.is_none());
    assert!(defaults.voice_jev_model.is_none());
}
