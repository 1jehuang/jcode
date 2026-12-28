//! Live model discovery and persistent catalog lifecycle.

use super::*;

#[derive(Clone, Default)]
pub(super) enum ModelSelection {
    #[default]
    Automatic,
    /// An onboarding suggestion is a placeholder until a catalog is known.
    Onboarding(String),
    /// A started or restored automatic conversation follows retirements,
    /// not upgrades. An explicit pin never follows either.
    Conversation(String),
    /// Manual, config and environment selections must never silently change.
    Pinned(String),
}

impl ModelSelection {
    pub(super) fn from_env() -> Self {
        match jcode_env::var("JCODE_COPILOT_MODEL") {
            Ok(id) => {
                let model = jcode_provider_core::strip_own_model_prefix(&id, "copilot:");
                if !model.is_empty() {
                    return Self::Pinned(model.to_owned());
                }
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => {
                jcode_base::logging::warn("Ignoring non-Unicode JCODE_COPILOT_MODEL");
            }
        }
        Self::Automatic
    }

    pub(super) fn resolve(&self, catalog: &ModelCatalog) -> String {
        match self {
            Self::Pinned(id) => id.clone(),
            Self::Onboarding(id)
                if catalog.source == CatalogSource::None && catalog.models.contains(id) =>
            {
                id.clone()
            }
            Self::Conversation(id)
                if catalog.models.contains(id)
                    || (catalog.source == CatalogSource::None
                        && jcode_base::provider::copilot::is_selectable_model_id(id)) =>
            {
                id.clone()
            }
            _ => catalog.default.clone(),
        }
    }
}

/// Publish the picker rows, provenance and automatic selection together. An
/// unpinned fork sees a newly discovered catalog without copying a stale ID.
pub(super) struct ModelCatalog {
    pub(super) models: Vec<String>,
    pub(super) default: String,
    pub(super) source: CatalogSource,
}

impl Default for ModelCatalog {
    fn default() -> Self {
        Self {
            models: FALLBACK_MODELS.iter().map(|id| id.to_string()).collect(),
            default: DEFAULT_MODEL.to_owned(),
            source: CatalogSource::None,
        }
    }
}

impl ModelCatalog {
    pub(super) fn from_cache(mut models: Vec<String>) -> Option<Self> {
        models.retain(|id| jcode_base::provider::copilot::is_selectable_model_id(id));
        let ids: Vec<_> = models.iter().map(String::as_str).collect();
        let default = jcode_base::auth::lifecycle::ranked_flagship_for_provider("copilot", &ids)
            .or_else(|| models.first().cloned())?;
        Some(Self {
            models,
            default,
            source: CatalogSource::Cached,
        })
    }

    pub(super) fn from_live(entries: &[copilot_auth::CopilotModelInfo]) -> Result<Self> {
        let default = copilot_auth::choose_default_model(entries).ok_or_else(|| {
            anyhow::anyhow!(
                "Copilot returned no selectable models. Check access and run `/refresh-model-list`."
            )
        })?;
        let models = entries
            .iter()
            .filter(|m| m.is_selectable())
            .map(|m| m.id.clone())
            .collect();
        Ok(Self {
            models,
            default,
            source: CatalogSource::Live,
        })
    }
}

#[derive(serde::Serialize)]
struct PersistedCatalogRef<'a> {
    models: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    api_base: Option<&'a str>,
    fetched_at_rfc3339: String,
}

#[derive(serde::Deserialize)]
struct ScopedCatalog {
    #[serde(flatten)]
    catalog: PersistedCatalog,
    api_base: Option<String>,
}

impl CopilotApiProvider {
    pub(super) fn model_for_request(&self) -> String {
        let mut selection = self.selection.write().unwrap_or_else(|p| p.into_inner());
        let model = selection.resolve(&self.catalog.read().unwrap_or_else(|p| p.into_inner()));
        if !matches!(*selection, ModelSelection::Pinned(_)) {
            *selection = ModelSelection::Conversation(model.clone());
        }
        model
    }

    pub(super) fn persisted_catalog_path(&self) -> Result<std::path::PathBuf> {
        let filename = if self.endpoints.api_base == copilot_auth::COPILOT_API_BASE {
            "copilot_models_cache.json".into()
        } else {
            format!(
                "copilot_models_cache_{:016x}.json",
                jcode_provider_core::fingerprint::stable_hash_str(&self.endpoints.api_base)
            )
        };
        Ok(jcode_base::storage::app_config_dir()?.join(filename))
    }

    pub(super) fn load_persisted_catalog(&self) -> Option<ModelCatalog> {
        // The persisted catalog is an optional warm-start hint. Missing or
        // unreadable configuration/cache data must leave live discovery usable.
        let path = match self.persisted_catalog_path() {
            Ok(path) => path,
            Err(error) => {
                jcode_base::logging::debug(&format!(
                    "Model catalog cache path unavailable: {error}"
                ));
                return None;
            }
        };
        match jcode_base::storage::read_json(&path) {
            Ok(scoped) => {
                let scoped: ScopedCatalog = scoped;
                let matches_endpoint = match scoped.api_base.as_deref() {
                    Some(api_base) => api_base == self.endpoints.api_base,
                    None => self.endpoints.api_base == copilot_auth::COPILOT_API_BASE,
                };
                (matches_endpoint && !scoped.catalog.models.is_empty())
                    .then_some(scoped.catalog)
                    .and_then(|catalog| ModelCatalog::from_cache(catalog.models))
            }
            Err(error) => {
                jcode_base::logging::debug(&format!(
                    "Model catalog cache {} unavailable: {error}",
                    path.display()
                ));
                None
            }
        }
    }

    pub(super) fn persist_catalog(&self, models: &[String]) {
        if models.is_empty() {
            return;
        }
        let Ok(path) = self.persisted_catalog_path() else {
            return;
        };
        let payload = PersistedCatalogRef {
            models,
            api_base: Some(&self.endpoints.api_base),
            fetched_at_rfc3339: Utc::now().to_rfc3339(),
        };
        if let Err(error) = jcode_base::storage::write_json(&path, &payload) {
            jcode_base::logging::warn(&format!(
                "Failed to persist Copilot model catalog {}: {}",
                path.display(),
                error
            ));
        }
    }

    pub(super) fn seed_cached_catalog(&self) {
        if let Some(catalog) = self.load_persisted_catalog() {
            *self.catalog.write().unwrap_or_else(|p| p.into_inner()) = catalog;
        }
    }

    pub(super) fn model_catalog_detail_impl(&self) -> String {
        match self
            .catalog
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .source
        {
            CatalogSource::Live => String::new(),
            CatalogSource::Cached => "cached live catalog".to_string(),
            CatalogSource::None => "catalog still loading".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_catalog_ref_matches_legacy_json_and_borrows_models() {
        for models in [
            vec![],
            vec!["copilot-future-2099".to_owned()],
            vec!["未来/🦀".to_owned(), "quoted\"\\\n\tmodel".to_owned()],
        ] {
            let timestamp = "2026-11-16T06:27:30.477+00:00".to_owned();
            let payload = PersistedCatalogRef {
                models: &models,
                api_base: None,
                fetched_at_rfc3339: timestamp.clone(),
            };
            let legacy = PersistedCatalog {
                models: models.clone(),
                fetched_at_rfc3339: timestamp,
            };
            assert!(std::ptr::eq(payload.models, models.as_slice()));
            for (borrowed, original) in payload.models.iter().zip(&models) {
                assert_eq!(borrowed.as_ptr(), original.as_ptr());
            }
            assert_eq!(
                serde_json::to_vec(&payload).unwrap(),
                serde_json::to_vec(&legacy).unwrap()
            );
            assert_eq!(
                serde_json::to_vec_pretty(&payload).unwrap(),
                serde_json::to_vec_pretty(&legacy).unwrap()
            );
        }
    }
}
