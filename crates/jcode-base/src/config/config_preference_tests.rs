//! Purpose: Exercise public preference APIs against unknown model fields, environment overrides and malformed configuration.
//! Invariants: Each fixture owns a temporary home and restores environment state; malformed migrations leave source bytes and markers unchanged.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_preference_tests.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: toml [test]
use super::Config;
struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}
impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        crate::env::set_var(key, value);
        Self { key, previous }
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => crate::env::set_var(self.key, value),
            None => crate::env::remove_var(self.key),
        }
        Config::invalidate_cache();
    }
}
#[test]
fn update_channel_save_is_persistent_and_preserves_unrelated_preferences() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let _channel = EnvGuard::set("JCODE_UPDATE_CHANNEL", "main");
    let path = home.path().join("config.toml");
    std::fs::write(
        &path,
        "[features]\nmemory = false\n[display]\ncentered = true\n",
    )
    .unwrap();
    Config::set_update_channel(super::UpdateChannel::Preview).unwrap();
    let saved: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.features.update_channel, super::UpdateChannel::Preview);
    assert!(!saved.features.memory);
    assert!(saved.display.centered);
    Config::set_update_channel(super::UpdateChannel::Stable).unwrap();
    let saved: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.features.update_channel, super::UpdateChannel::Stable);
    std::fs::write(&path, "[broken").unwrap();
    assert!(Config::set_update_channel(super::UpdateChannel::Preview).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[broken");
}
#[test]
fn effort_update_preserves_profile_with_capitalized_bearer_auth() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let path = home.path().join("config.toml");
    std::fs::write(&path, PROFILE).unwrap();
    Config::set_openai_reasoning_effort(Some("high")).unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(saved.contains("[providers.mistral]"));
    assert!(saved.contains("mistral-medium-latest"));
    let parsed = Config::load_strict().unwrap();
    assert_eq!(
        parsed.provider.openai_reasoning_effort.as_deref(),
        Some("high")
    );
    assert_eq!(parsed.providers["mistral"].models.len(), 2);
}
const PROFILE: &str = r#"
[provider]
openai_reasoning_effort = "low"
[providers.mistral]
type = "openai-compatible"
base_url = "https://example.invalid/v1"
auth = "Bearer"
api_key_env = "JCODE_TEST_UNUSED_KEY"
disable_reasoning_heuristics = true
# first model note
[[providers.mistral.models]]
id = "mistral-medium-latest"
reasoning = true
reasoning_effort = "max" # preserve effort note
future_capability = "keep"
[providers.mistral.models.future_options]
value = 42
# second model note
[[providers.mistral.models]]
id = "other-model"
future_capability = "other"
"#;
#[test]
fn named_effort_preserves_unknown_model_tables_and_comments() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let path = home.path().join("config.toml");
    std::fs::write(&path, PROFILE).unwrap();
    for effort in [Some("high"), None] {
        Config::set_named_provider_model_reasoning_effort(
            "MISTRAL",
            "mistral-medium-latest",
            effort,
        )
        .unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# first model note"));
        assert!(saved.contains("# second model note"));
        if effort.is_some() {
            assert!(saved.contains("# preserve effort note"));
        }
        let raw: toml::Value = toml::from_str(&saved).unwrap();
        let models = raw["providers"]["mistral"]["models"].as_array().unwrap();
        assert_eq!(models[0]["future_capability"].as_str(), Some("keep"));
        assert_eq!(models[0]["future_options"]["value"].as_integer(), Some(42));
        assert_eq!(models[1]["future_capability"].as_str(), Some("other"));
        assert_eq!(
            models[0]
                .get("reasoning_effort")
                .and_then(toml::Value::as_str),
            effort
        );
    }
    Config::set_named_provider_model_reasoning_effort("mistral", "new-model", Some("low")).unwrap();
    let raw: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(
        raw["providers"]["mistral"]["models"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}
#[test]
fn effort_update_refuses_to_overwrite_malformed_config() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let path = home.path().join("config.toml");
    let original = "[providers.broken]\nauth = \"invalid-auth-mode\"\n";
    std::fs::write(&path, original).unwrap();
    assert!(
        Config::set_openai_reasoning_effort(Some("high"))
            .unwrap_err()
            .to_string()
            .contains("Failed to parse config file")
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}
#[test]
fn global_agent_defaults_override_private_instance_config() {
    let _lock = crate::storage::lock_test_env();
    let instance = tempfile::tempdir().unwrap();
    let global = tempfile::tempdir().unwrap();
    std::fs::write(
        instance.path().join("config.toml"),
        "[agents]\nswarm_model = \"private\"\n",
    )
    .unwrap();
    std::fs::write(
        global.path().join("config.toml"),
        "[agents]\nswarm_model = \"shared\"\n",
    )
    .unwrap();
    let _home = EnvGuard::set("JCODE_HOME", instance.path());
    let _global = EnvGuard::set("JCODE_GLOBAL_HOME", global.path());
    assert_eq!(Config::load().agents.swarm_model.as_deref(), Some("shared"));
    Config::set_agent_model_default("swarm", Some("updated")).unwrap();
    let saved: Config =
        toml::from_str(&std::fs::read_to_string(global.path().join("config.toml")).unwrap())
            .unwrap();
    assert_eq!(saved.agents.swarm_model.as_deref(), Some("updated"));
}
#[test]
fn migrations_refuse_invalid_raw_config_without_markers() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let original = "[display\nidle_animation = true\n";
    let path = home.path().join("config.toml");
    std::fs::write(&path, original).unwrap();
    assert!(!Config::migrate_idle_animation_off_once());
    assert!(!Config::migrate_legacy_swarm_spawn_mode_once());
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    assert!(!home.path().join("migrations").exists());
}
