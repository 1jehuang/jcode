use super::*;

fn write_named_provider_config(jcode_home: &std::ffi::OsStr, model_entry: &str) {
    std::fs::write(
        std::path::PathBuf::from(jcode_home).join("config.toml"),
        format!(
            r#"
[provider]
default_provider = "label-gateway"

[providers.label-gateway]
type = "openai-compatible"
base_url = "https://gateway.example.test/v1"
auth = "none"
default_model = "vendor/my-model"

[[providers.label-gateway.models]]
id = "vendor/my-model"
{model_entry}

[[providers.label-gateway.models]]
id = "vendor/unnamed-model"
"#
        ),
    )
    .expect("write test config.toml");
    crate::config::invalidate_config_cache();
}

#[test]
fn named_profile_model_labels_reads_config_names() {
    with_clean_provider_test_env(|| {
        let jcode_home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
        write_named_provider_config(jcode_home.as_os_str(), "name = \"Juno\"");

        let labels = super::route_builders::named_profile_model_labels();
        assert_eq!(
            labels
                .get(&("label-gateway".to_string(), "vendor/my-model".to_string()))
                .map(String::as_str),
            Some("Juno"),
            "configured name must surface as the picker label"
        );
        assert!(
            !labels.contains_key(&("label-gateway".to_string(), "vendor/unnamed-model".to_string())),
            "models without a name must keep the raw id"
        );

        let single = super::route_builders::named_profile_model_label(
            "label-gateway",
            "vendor/my-model",
        );
        assert_eq!(single.as_deref(), Some("Juno"));
        assert_eq!(
            super::route_builders::named_profile_model_label("other-gateway", "vendor/my-model"),
            None,
            "labels must not leak across profiles"
        );
        assert_eq!(
            super::route_builders::named_profile_model_label("label-gateway", "vendor/absent"),
            None
        );
    });
}

#[test]
fn named_profile_model_labels_ignore_blank_names() {
    with_clean_provider_test_env(|| {
        let jcode_home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
        write_named_provider_config(jcode_home.as_os_str(), "name = \"   \"");

        let labels = super::route_builders::named_profile_model_labels();
        assert!(
            labels.is_empty(),
            "whitespace-only names must behave like no name: {labels:?}"
        );
    });
}

#[test]
fn active_named_profile_ids_reads_env_marker() {
    with_clean_provider_test_env(|| {
        assert!(
            super::route_builders::active_named_profile_ids().is_empty(),
            "no profile active in a clean env"
        );

        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "label-gateway");
        crate::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", "label-gateway");
        assert_eq!(
            super::route_builders::active_named_profile_ids(),
            vec!["label-gateway".to_string()],
            "duplicate env sources collapse to one id"
        );

        crate::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", "other-gateway");
        assert_eq!(
            super::route_builders::active_named_profile_ids(),
            vec![
                "label-gateway".to_string(),
                "other-gateway".to_string()
            ],
            "both sources are considered, marker first"
        );
    });
}

#[test]
fn named_profile_model_label_accepts_display_name_aliases() {
    // The serde aliases (`display_name`, `display-name`, `label`) exist so
    // users can write the key under whichever spelling they expect.
    with_clean_provider_test_env(|| {
        let jcode_home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
        std::fs::write(
            std::path::PathBuf::from(jcode_home).join("config.toml"),
            r#"
[providers.alias-gateway]
type = "openai-compatible"
base_url = "https://gateway.example.test/v1"

[[providers.alias-gateway.models]]
id = "vendor/aliased-model"
display_name = "Aliased"

[[providers.alias-gateway.models]]
id = "vendor/dashed-model"
display-name = "Dashed"

[[providers.alias-gateway.models]]
id = "vendor/labeled-model"
label = "Labeled"
"#,
        )
        .expect("write test config.toml");
        crate::config::invalidate_config_cache();

        for (model_id, expected) in [
            ("vendor/aliased-model", "Aliased"),
            ("vendor/dashed-model", "Dashed"),
            ("vendor/labeled-model", "Labeled"),
        ] {
            assert_eq!(
                super::route_builders::named_profile_model_label("alias-gateway", model_id)
                    .as_deref(),
                Some(expected),
                "{model_id} should resolve its alias key"
            );
        }
    });
}
