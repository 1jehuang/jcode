//! Purpose: Authorize current external credential-source trust decisions and persist grants or revocations.
//! Invariants: Trust checks hash and parse identical current file bytes; saved trust decisions use strict writer transactions.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_trust.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: sha2 [runtime]
//! ├── external: std [runtime]
//! └── external: toml [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/config/config_trust.rs
//! └── crates/jcode-base/src/config/config_file.rs
use super::*;

impl Config {
    fn normalize_external_auth_source_id(source_id: &str) -> String {
        source_id.trim().to_ascii_lowercase()
    }

    pub(crate) fn trusted_external_auth_path_entry(
        source_id: &str,
        path: &std::path::Path,
    ) -> anyhow::Result<String> {
        let source_id = Self::normalize_external_auth_source_id(source_id);
        anyhow::ensure!(
            !source_id.is_empty(),
            "External auth source id cannot be empty"
        );
        let canonical = crate::storage::validate_external_auth_file(path)?;
        Ok(format!(
            "{}|{}",
            source_id,
            canonical.to_string_lossy().to_ascii_lowercase()
        ))
    }

    pub fn external_auth_source_allowed(source_id: &str) -> bool {
        let source_id = Self::normalize_external_auth_source_id(source_id);
        !source_id.is_empty()
            && Self::trusted_external_auth_lists()
                .0
                .iter()
                .any(|value| value.trim().eq_ignore_ascii_case(&source_id))
    }

    pub fn external_auth_source_allowed_for_path(source_id: &str, path: &std::path::Path) -> bool {
        let Ok(entry) = Self::trusted_external_auth_path_entry(source_id, path) else {
            return false;
        };
        Self::trusted_external_auth_lists()
            .1
            .iter()
            .any(|value| value.trim().eq_ignore_ascii_case(&entry))
    }

    /// Hash and parse the same current bytes. File timestamps cannot authorize trust.
    pub(super) fn trusted_external_auth_lists() -> TrustedExternalAuthLists {
        use sha2::{Digest, Sha256};
        let empty = || std::sync::Arc::new((Vec::new(), Vec::new()));
        let path = Self::path();
        let content = match path.as_ref().map(std::fs::read_to_string) {
            Some(Ok(content)) => content,
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => return empty(),
            _ => String::new(),
        };
        let key: TrustedExternalAuthKey = (
            path,
            Sha256::digest(content.as_bytes()).into(),
            std::env::var("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES").ok(),
        );
        if let Ok(guard) = TRUSTED_EXTERNAL_AUTH_MEMO.lock()
            && let Some((cached_key, lists)) = guard.as_ref()
            && *cached_key == key
        {
            return lists.clone();
        }
        let mut cfg = match toml::from_str::<Self>(&content) {
            Ok(cfg) => cfg,
            Err(_) if key.2.is_some() => Self::default(),
            Err(_) => return empty(),
        };
        if let Some(value) = &key.2 {
            (
                cfg.auth.trusted_external_sources,
                cfg.auth.trusted_external_source_paths,
            ) = value
                .split([',', '\n'])
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_ascii_lowercase)
                .partition(|value| !value.contains('|'));
        }
        let lists = std::sync::Arc::new((
            cfg.auth.trusted_external_sources,
            cfg.auth.trusted_external_source_paths,
        ));
        if let Ok(mut guard) = TRUSTED_EXTERNAL_AUTH_MEMO.lock() {
            *guard = Some((key, lists.clone()));
        }
        lists
    }

    pub fn external_auth_source_allowed_for_path_cached(
        source_id: &str,
        path: &std::path::Path,
    ) -> bool {
        Self::external_auth_source_allowed_for_path(source_id, path)
    }

    pub fn allow_external_auth_source(source_id: &str) -> anyhow::Result<()> {
        let source_id = Self::normalize_external_auth_source_id(source_id);
        anyhow::ensure!(
            !source_id.is_empty(),
            "External auth source id cannot be empty"
        );
        let mut cfg = Self::load_for_update()?;
        if !cfg
            .auth
            .trusted_external_sources
            .iter()
            .any(|value| value.trim().eq_ignore_ascii_case(&source_id))
        {
            cfg.auth.trusted_external_sources.push(source_id.clone());
            cfg.auth.trusted_external_sources.sort();
            cfg.auth.trusted_external_sources.dedup();
            cfg.save()?;
        }
        crate::logging::info(&format!(
            "Saved trusted external auth source to config: {source_id}"
        ));
        Ok(())
    }

    pub fn allow_external_auth_source_for_path(
        source_id: &str,
        path: &std::path::Path,
    ) -> anyhow::Result<()> {
        let entry = Self::trusted_external_auth_path_entry(source_id, path)?;
        let mut cfg = Self::load_for_update()?;
        if !cfg
            .auth
            .trusted_external_source_paths
            .iter()
            .any(|value| value.trim().eq_ignore_ascii_case(&entry))
        {
            cfg.auth.trusted_external_source_paths.push(entry.clone());
            cfg.auth.trusted_external_source_paths.sort();
            cfg.auth.trusted_external_source_paths.dedup();
            cfg.save()?;
        }
        crate::logging::info(&format!("Saved trusted external auth source path: {entry}"));
        Ok(())
    }

    pub fn revoke_external_auth_source_for_path(
        source_id: &str,
        path: &std::path::Path,
    ) -> anyhow::Result<()> {
        let entry = Self::trusted_external_auth_path_entry(source_id, path)?;
        let mut cfg = Self::load_for_update()?;
        let before = cfg.auth.trusted_external_source_paths.len();
        cfg.auth
            .trusted_external_source_paths
            .retain(|value| !value.trim().eq_ignore_ascii_case(&entry));
        if cfg.auth.trusted_external_source_paths.len() != before {
            cfg.save()?;
            crate::logging::info(&format!(
                "Removed trusted external auth source path: {entry}"
            ));
        }
        Ok(())
    }

    pub fn revoke_external_auth_source(source_id: &str) -> anyhow::Result<()> {
        let source_id = Self::normalize_external_auth_source_id(source_id);
        if source_id.is_empty() {
            return Ok(());
        }
        let mut cfg = Self::load_for_update()?;
        let before = cfg.auth.trusted_external_sources.len();
        cfg.auth
            .trusted_external_sources
            .retain(|value| !value.trim().eq_ignore_ascii_case(&source_id));
        if cfg.auth.trusted_external_sources.len() != before {
            cfg.save()?;
            crate::logging::info(&format!(
                "Removed trusted external auth source: {source_id}"
            ));
        }
        Ok(())
    }
}
