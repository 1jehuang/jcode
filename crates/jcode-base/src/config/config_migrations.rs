//! Purpose: Migrate legacy spawn mode and idle animation preferences under the shared configuration writer lock.
//! Invariants: Invalid source TOML is unchanged; marker checks and writes share the writer lock and follow successful durable config edits.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: std [runtime]
//! └── external: toml_edit [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_preference_tests.rs
//! └── crates/jcode-base/src/config/role_transaction_tests.rs
use super::{Config, transaction::RawConfigUpdate};
use anyhow::Result;
use toml_edit::{Document, Item, Value};

impl Config {
    pub fn migrate_legacy_swarm_spawn_mode_once() -> bool {
        migrate_once(
            "swarm-spawn-mode-inline",
            "swarm_spawn_mode",
            "visible -> inline",
            |value| {
                matches!(value.as_str(), Some("visible" | "headed")).then(|| Value::from("inline"))
            },
        )
    }

    pub fn migrate_idle_animation_off_once() -> bool {
        migrate_once(
            "idle-animation-off",
            "idle_animation",
            "true -> false",
            |value| (value.as_bool() == Some(true)).then(|| Value::from(false)),
        )
    }
}

fn migrate_once(
    marker: &str,
    key: &str,
    description: &str,
    replacement: impl Fn(&Value) -> Option<Value>,
) -> bool {
    let result = (|| -> Result<bool> {
        let directory = crate::storage::jcode_dir()?;
        let update = RawConfigUpdate::open(directory.join("config.toml"))?;
        let marker = directory.join("migrations").join(marker);
        // Check only after locking, including when another process is migrating.
        if marker.exists() {
            return Ok(false);
        }
        let mut document = update.content.parse::<Document>()?;
        let mut changed = false;
        for section in ["agents", "display"] {
            if let Some(value) = document
                .get_mut(section)
                .and_then(Item::as_table_like_mut)
                .and_then(|table| table.get_mut(key))
                .and_then(Item::as_value_mut)
                && let Some(mut next) = replacement(value)
            {
                *next.decor_mut() = value.decor().clone();
                *value = next;
                changed = true;
                break;
            }
        }
        if changed {
            update.save(&document.to_string())?;
        }
        std::fs::create_dir_all(marker.parent().unwrap())?;
        std::fs::write(marker, format!("{key} migration: {description}\n"))?;
        Ok(changed)
    })();
    match result {
        Ok(changed) => changed,
        Err(error) => {
            crate::logging::warn(&format!("{key} migration failed: {error}"));
            false
        }
    }
}
