//! Purpose: Load configuration snapshots and compose strict preference updates, trust decisions and migrations.
//! Invariants: Targeted writers read disk under a stable writer lock without environment overrides; explicit snapshot saves retain whole-config replacement semantics.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/config/config_hotkeys.rs
//! ├── crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_preference_tests.rs
//! ├── crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/config/config_trust.rs
//! ├── crates/jcode-base/src/config/role_transaction_tests.rs
//! ├── crates/jcode-base/src/config/trust_tests.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: std [runtime]
//! └── external: toml [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_hotkeys.rs
//! ├── crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_preference_tests.rs
//! ├── crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/config/config_trust.rs
//! └── crates/jcode-base/src/config/role_transaction_tests.rs
use super::*;
use crate::storage::jcode_dir;
use std::path::PathBuf;
#[path = "config_hotkeys.rs"]
mod hotkeys;
#[path = "config_migrations.rs"]
mod migrations;
#[path = "config_preferences.rs"]
mod preferences;
#[path = "config_transaction.rs"]
mod transaction;
#[path = "config_trust.rs"]
mod trust;

type TrustedExternalAuthKey = (Option<PathBuf>, [u8; 32], Option<String>);
type TrustedExternalAuthLists = std::sync::Arc<(Vec<String>, Vec<String>)>;
static TRUSTED_EXTERNAL_AUTH_MEMO: std::sync::Mutex<
    Option<(TrustedExternalAuthKey, TrustedExternalAuthLists)>,
> = std::sync::Mutex::new(None);

impl Config {
    pub fn path() -> Option<PathBuf> {
        jcode_dir()
            .ok()
            .map(|directory| directory.join("config.toml"))
    }

    pub fn load() -> Self {
        let mut config = Self::load_from_file().unwrap_or_default();
        Self::apply_global_agent_defaults(&mut config);
        config.apply_env_overrides();
        config
    }

    pub fn load_strict() -> anyhow::Result<Self> {
        let mut config = Self::load_from_file_strict()?.unwrap_or_default();
        Self::apply_global_agent_defaults(&mut config);
        config.apply_env_overrides();
        Ok(config)
    }

    /// Strict disk state under the writer lock, without transient environment overrides.
    fn load_for_update() -> anyhow::Result<transaction::ConfigUpdate> {
        transaction::ConfigUpdate::open(
            Self::path().ok_or_else(|| anyhow::anyhow!("No config path"))?,
        )
    }

    fn load_from_file() -> Option<Self> {
        match Self::load_from_file_strict() {
            Ok(config) => config,
            Err(error) => {
                crate::logging::error(&format!("Failed to parse config file: {error}"));
                None
            }
        }
    }

    fn load_from_file_strict() -> anyhow::Result<Option<Self>> {
        let Some(path) = Self::path() else {
            return Ok(None);
        };
        Self::load_from_path(&path)
    }

    /// Replace the complete snapshot, including defaults. For a single preference
    /// use its targeted setter so stale snapshots cannot overwrite unrelated edits.
    pub fn save(&self) -> anyhow::Result<()> {
        transaction::save_snapshot(
            Self::path().ok_or_else(|| anyhow::anyhow!("No config path"))?,
            self,
        )
    }

    pub fn invalidate_cache() {
        if let Ok(mut guard) = TRUSTED_EXTERNAL_AUTH_MEMO.lock() {
            *guard = None;
        }
        super::invalidate_config_cache();
    }

    pub fn set_agent_model_default(target: &str, model: Option<&str>) -> anyhow::Result<()> {
        let value = model
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let mut config = transaction::ConfigUpdate::open(
            Self::global_path().ok_or_else(|| anyhow::anyhow!("No config path"))?,
        )?;
        match target {
            "swarm" => config.agents.swarm_model = value,
            "review" => config.autoreview.model = value,
            "judge" => config.autojudge.model = value,
            "memory" => config.agents.memory_model = value,
            "ambient" => config.ambient.model = value,
            other => anyhow::bail!("Unknown agent model target: {other}"),
        }
        config.save()
    }

    pub(crate) fn global_path() -> Option<PathBuf> {
        std::env::var_os("JCODE_GLOBAL_HOME")
            .map(PathBuf::from)
            .map(|home| home.join("config.toml"))
            .or_else(Self::path)
    }

    fn apply_global_agent_defaults(config: &mut Self) {
        let Some(home) = std::env::var_os("JCODE_GLOBAL_HOME") else {
            return;
        };
        let Ok(Some(global)) = Self::load_from_path(&PathBuf::from(home).join("config.toml"))
        else {
            return;
        };
        config.agents.swarm_model = global.agents.swarm_model;
        config.agents.memory_model = global.agents.memory_model;
        config.autoreview.model = global.autoreview.model;
        config.autojudge.model = global.autojudge.model;
        config.ambient.model = global.ambient.model;
    }

    fn load_from_path(path: &std::path::Path) -> anyhow::Result<Option<Self>> {
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(anyhow::anyhow!(
                    "Failed to read config file {}: {error}",
                    path.display()
                ));
            }
        };
        let mut config = toml::from_str::<Self>(&content).map_err(|error| {
            anyhow::anyhow!("Failed to parse config file {}: {error}", path.display())
        })?;
        config.display.apply_legacy_compat();
        Ok(Some(config))
    }
}

#[cfg(test)]
#[path = "config_preference_tests.rs"]
mod issue_1056_tests;
#[cfg(test)]
#[path = "role_transaction_tests.rs"]
mod role_transaction_tests;
#[cfg(test)]
#[path = "trust_tests.rs"]
mod trust_tests;
