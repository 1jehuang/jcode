fn write_model_name_config() {
    let home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
    std::fs::write(
        std::path::PathBuf::from(home).join("config.toml"),
        r#"
[providers.owner-profile]
type = "openai-compatible"
name = "Friendly Gateway"
base_url = "https://owner.example.test/v1"
auth = "none"

[[providers.owner-profile.models]]
id = "vendor/shared-model"
name = "Owner Label"

[providers.active-profile]
type = "openai-compatible"
base_url = "https://active.example.test/v1"
auth = "none"

[[providers.active-profile.models]]
id = "vendor/shared-model"
name = "Active Label"
"#,
    )
    .expect("write model-name test config");
    crate::config::invalidate_config_cache();
}

fn write_model_name_config_with_key_collision() {
    let home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
    std::fs::write(
        std::path::PathBuf::from(home).join("config.toml"),
        r#"
[providers.a]
type = "openai-compatible"
name = "z"
base_url = "https://first.example.test/v1"
auth = "none"

[[providers.a.models]]
id = "vendor/shared-model"
name = "A Label"

[providers.z]
type = "openai-compatible"
base_url = "https://exact.example.test/v1"
auth = "none"

[[providers.z.models]]
id = "vendor/shared-model"
name = "Exact Key Label"
"#,
    )
    .expect("write colliding model-name test config");
    crate::config::invalidate_config_cache();
}

#[test]
fn explicit_provider_owner_wins_over_active_profile_marker() {
    with_temp_jcode_home(|| {
        write_model_name_config();
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "active-profile");

        assert_eq!(
            super::helpers::model_names::model_display_name(
                "vendor/shared-model",
                Some("owner-profile"),
            ),
            "Owner Label"
        );
    });
}

#[test]
fn provider_display_name_resolves_to_profile_key_before_model_label_lookup() {
    with_temp_jcode_home(|| {
        write_model_name_config();
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "active-profile");

        assert_eq!(
            super::helpers::model_names::model_display_name(
                "vendor/shared-model",
                Some("Friendly Gateway"),
            ),
            "Owner Label"
        );
    });
}

#[test]
fn unmatched_provider_owner_falls_back_to_model_and_active_profile_lookup() {
    with_temp_jcode_home(|| {
        write_model_name_config();
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "active-profile");

        assert_eq!(
            super::helpers::model_names::model_display_name(
                "owner-profile:vendor/shared-model",
                Some("unconfigured-provider"),
            ),
            "Owner Label"
        );
        assert_eq!(
            super::helpers::model_names::model_display_name(
                "vendor/shared-model",
                Some("unconfigured-provider"),
            ),
            "Active Label"
        );
    });
}

#[test]
fn model_profile_prefix_wins_over_active_profile_marker() {
    with_temp_jcode_home(|| {
        write_model_name_config();
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "active-profile");

        assert_eq!(
            super::helpers::model_names::model_display_name(
                "owner-profile:vendor/shared-model",
                None,
            ),
            "Owner Label"
        );
    });
}

#[test]
fn exact_provider_key_wins_over_another_profiles_display_name() {
    with_temp_jcode_home(|| {
        write_model_name_config_with_key_collision();

        assert_eq!(
            super::helpers::model_names::model_display_name(
                "vendor/shared-model",
                Some("z"),
            ),
            "Exact Key Label"
        );
    });
}
