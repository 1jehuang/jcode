//! Purpose: own native catalog snapshot schema and storage reads for scoped metadata.
//! Invariants: one schema validates every reader and missing or malformed storage yields no catalog.
//! Inbound: model_catalog_state.rs persistence and catalog_metadata.rs scoped context lookup.
//! Outbound: crate::storage JSON reads and app configuration directory resolution.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct PersistedModelCatalogStore {
    pub(super) scopes: HashMap<String, PersistedModelCatalogScope>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedModelCatalogScope {
    pub(super) models: Vec<String>,
    #[serde(default)]
    pub(super) context_limits: HashMap<String, usize>,
    #[serde(default)]
    pub(super) reasoning_efforts: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub(super) service_tiers: HashMap<String, Vec<String>>,
    pub(super) observed_at_unix_secs: u64,
}

pub(super) fn model_catalog_cache_path(file_name: &str) -> anyhow::Result<PathBuf> {
    Ok(crate::storage::app_config_dir()?.join(file_name))
}

pub(super) fn load_persisted_model_catalog_store(
    file_name: &str,
) -> Option<PersistedModelCatalogStore> {
    let path = model_catalog_cache_path(file_name).ok()?;
    crate::storage::read_json(&path).ok()
}
