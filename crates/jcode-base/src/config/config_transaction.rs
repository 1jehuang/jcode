//! Purpose: Serialize targeted configuration edits and raw migrations while atomically committing preserved TOML.
//! Invariants: The stable sibling file lock spans strict read through durable replacement; snapshot replacement remains an explicit separate operation.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_transaction_tests.rs
//! ├── crates/jcode-base/src/config/role_transaction_tests.rs
//! ├── external: anyhow [runtime]
//! ├── external: std [runtime]
//! ├── external: tempfile [runtime]
//! ├── external: toml [runtime]
//! └── external: toml_edit [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_hotkeys.rs
//! ├── crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/config/config_transaction_tests.rs
//! ├── crates/jcode-base/src/config/config_trust.rs
//! └── crates/jcode-base/src/config/role_transaction_tests.rs

use super::Config;
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use toml_edit::{Document, Item, Table};

/// A raw-file transaction. Dropping it before `save` changes nothing.
pub(super) struct ConfigUpdate {
    path: PathBuf,
    _lock: File,
    document: Document,
    before: toml::Value,
    config: Config,
}

/// Own the same sibling lock used by preference updates while changing raw TOML.
/// Migrations use this guard so their marker checks and edits cannot race a setter.
pub(super) struct RawConfigUpdate {
    path: PathBuf,
    _lock: File,
    pub(super) content: String,
}

impl RawConfigUpdate {
    pub(super) fn open(path: PathBuf) -> Result<Self> {
        let lock = acquire_lock(&path)?;
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).context("Failed to read config file"),
        };
        // Raw edits must not turn a malformed file into a migration success.
        toml::from_str::<Config>(&content)
            .with_context(|| format!("Failed to parse config file {}", path.display()))?;
        #[cfg(test)]
        super::role_transaction_tests::loaded();
        Ok(Self {
            path,
            _lock: lock,
            content,
        })
    }

    pub(super) fn save(&self, content: &str) -> Result<()> {
        toml::from_str::<Config>(content).context("Invalid updated configuration")?;
        atomic_replace(&self.path, content.as_bytes())?;
        Config::invalidate_cache();
        Ok(())
    }
}

fn acquire_lock(path: &Path) -> Result<File> {
    let parent = path.parent().context("No config directory")?;
    std::fs::create_dir_all(parent)?;
    let name = path.file_name().context("No config file name")?;
    let mut lock_name = name.to_os_string();
    lock_name.push(".lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(lock_name))?;
    let started = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => {
                #[cfg(test)]
                super::role_transaction_tests::contended();
                anyhow::ensure!(
                    started.elapsed() < Duration::from_secs(30),
                    "Timed out waiting for config update lock"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

impl ConfigUpdate {
    pub(super) fn open(path: PathBuf) -> Result<Self> {
        let raw = RawConfigUpdate::open(path)?;
        let RawConfigUpdate {
            path,
            _lock: lock,
            content,
        } = raw;
        let mut config: Config = toml::from_str(&content)
            .with_context(|| format!("Failed to parse config file {}", path.display()))?;
        config.display.apply_legacy_compat();
        let before = toml::Value::try_from(&config)?;
        let document = content
            .parse::<Document>()
            .with_context(|| format!("Failed to parse config file {}", path.display()))?;
        Ok(Self {
            path,
            _lock: lock,
            document,
            before,
            config,
        })
    }

    pub(super) fn save(&self) -> Result<()> {
        let after = toml::Value::try_from(&self.config)?;
        let mut document = self.document.clone();
        apply_table_diff(
            document.as_table_mut(),
            self.before.as_table().context("Invalid config root")?,
            after.as_table().context("Invalid config root")?,
        )?;
        atomic_replace(&self.path, document.to_string().as_bytes())?;
        Config::invalidate_cache();
        Ok(())
    }
}

impl Deref for ConfigUpdate {
    type Target = Config;
    fn deref(&self) -> &Self::Target {
        &self.config
    }
}
impl DerefMut for ConfigUpdate {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.config
    }
}

/// Explicit whole-snapshot replacement, serialized against preference writers.
/// This intentionally writes defaults too. A stale snapshot can overwrite a
/// newer known field, so callers changing one preference must use ConfigUpdate.
pub(super) fn save_snapshot(path: PathBuf, config: &Config) -> Result<()> {
    let _lock = acquire_lock(&path)?;
    atomic_replace(&path, toml::to_string_pretty(config)?.as_bytes())?;
    Config::invalidate_cache();
    Ok(())
}

fn apply_table_diff(
    table: &mut dyn toml_edit::TableLike,
    before: &toml::Table,
    after: &toml::Table,
) -> Result<()> {
    for key in before
        .keys()
        .chain(after.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let old = before.get(key);
        let new = after.get(key);
        if old == new {
            continue;
        }
        match (old, new) {
            (Some(toml::Value::Array(old)), Some(toml::Value::Array(new)))
                if table.get(key).and_then(Item::as_array_of_tables).is_some()
                    && old
                        .iter()
                        .all(|value| value.as_table().and_then(|t| t.get("id")).is_some())
                    && new
                        .iter()
                        .all(|value| value.as_table().and_then(|t| t.get("id")).is_some()) =>
            {
                let previous = table.get(key).and_then(Item::as_array_of_tables).unwrap();
                let mut replacement = toml_edit::ArrayOfTables::new();
                for value in new {
                    let next = value.as_table().context("Invalid model table")?;
                    let id = next.get("id");
                    if let Some(index) = old
                        .iter()
                        .position(|value| value.as_table().and_then(|t| t.get("id")) == id)
                    {
                        let mut entry = previous
                            .get(index)
                            .context("Missing raw model table")?
                            .clone();
                        apply_table_diff(&mut entry, old[index].as_table().unwrap(), next)?;
                        replacement.push(entry);
                    } else {
                        let mut entry = Table::new();
                        apply_table_diff(&mut entry, &toml::Table::new(), next)?;
                        replacement.push(entry);
                    }
                }
                *table.get_mut(key).unwrap() = Item::ArrayOfTables(replacement);
            }
            (Some(toml::Value::Table(old)), Some(toml::Value::Table(new))) => {
                if table.get(key).is_none() {
                    table.insert(key, Item::Table(Table::new()));
                }
                let child = table
                    .get_mut(key)
                    .and_then(Item::as_table_like_mut)
                    .with_context(|| format!("Config field {key} is not a table"))?;
                apply_table_diff(child, old, new)?;
            }
            (_, Some(value)) => {
                let encoded =
                    toml::to_string(&std::collections::BTreeMap::from([("value", value)]))?;
                let parsed = encoded.parse::<Document>()?;
                let mut replacement = parsed
                    .get("value")
                    .context("Missing encoded config value")?
                    .clone();
                if let (Some(previous), Some(next)) = (
                    table.get(key).and_then(Item::as_value),
                    replacement.as_value_mut(),
                ) {
                    *next.decor_mut() = previous.decor().clone();
                }
                if let Some(item) = table.get_mut(key) {
                    *item = replacement;
                } else {
                    table.insert(key, replacement);
                }
            }
            (_, None) => {
                table.remove(key);
            }
        }
    }
    Ok(())
}

fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("No config directory")?;
    let mut replacement = tempfile::NamedTempFile::new_in(parent)?;
    match std::fs::metadata(path) {
        Ok(metadata) => replacement
            .as_file()
            .set_permissions(metadata.permissions())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    replacement.write_all(bytes)?;
    replacement.as_file().sync_all()?;
    replacement.persist(path)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[path = "config_transaction_tests.rs"]
mod tests;
