//! Live model discovery and persistent catalog lifecycle.

use super::*;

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

    pub(super) fn load_persisted_catalog(&self) -> Option<PersistedCatalog> {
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
                (matches_endpoint && !scoped.catalog.models.is_empty()).then_some(scoped.catalog)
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
            if let Ok(mut models) = self.fetched_models.try_write() {
                *models = catalog.models;
            }
            if let Ok(mut source) = self.catalog_source.try_write() {
                *source = CatalogSource::Cached;
            }
        }
    }

    pub(super) fn model_catalog_detail_impl(&self) -> String {
        match self
            .catalog_source
            .try_read()
            .map(|g| *g)
            .unwrap_or(CatalogSource::None)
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
