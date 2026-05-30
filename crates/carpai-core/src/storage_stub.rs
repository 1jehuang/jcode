//! Storage utilities — bridge to carpai-storage
//! Migrated from root src/storage.rs for session.rs compatibility

pub use carpai_storage::*;

use serde::de::DeserializeOwned;
use std::path::Path;

/// Read and deserialize a JSON file
pub fn read_json<T: DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let content = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content)?)
}

/// Get carpai data directory
pub fn carpai_dir() -> anyhow::Result<std::path::PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("No home dir"))?;
    Ok(home.join(".carpai"))
}
