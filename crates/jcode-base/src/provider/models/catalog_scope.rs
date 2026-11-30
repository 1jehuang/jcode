//! Purpose: Isolate native model catalogs by effective endpoint and credential route.
//! Invariants: Endpoint-unknown API snapshots are never reused and fixed production OAuth labels retain compatibility.
//! Outbound module/file tree:
//! crates/jcode-base/src/provider/models/catalog_scope.rs
//! ├── crates/jcode-base/src/auth/claude.rs
//! ├── crates/jcode-base/src/auth/codex.rs
//! ├── crates/jcode-base/src/provider/anthropic.rs
//! ├── crates/jcode-base/src/provider/models/catalog_scope_tests.rs
//! ├── crates/jcode-base/src/provider/openai.rs
//! ├── crates/jcode-base/src/provider_catalog.rs
//! ├── external: reqwest [runtime]
//! ├── external: sha2 [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/provider/models/catalog_scope.rs
//! ├── crates/jcode-base/src/provider/models/catalog_metadata.rs
//! └── crates/jcode-base/src/provider/models/catalog_metadata_tests.rs

use super::*;
use sha2::{Digest, Sha256};

pub(super) fn openai_account_scope_from_label(label: Option<String>) -> String {
    label
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

// The OAuth endpoint is fixed in production. Its account-labelled snapshots are safe
// to retain. API-key legacy snapshots have no endpoint provenance and are not read.
pub(super) fn current_openai_account_scope() -> String {
    openai_account_scope_from_label(auth::codex::active_account_label())
}

fn normalized_endpoint(endpoint: &str) -> String {
    let endpoint = endpoint.trim().trim_end_matches('/');
    match reqwest::Url::parse(endpoint) {
        Ok(mut url) => {
            url.set_fragment(None);
            let path = url.path().trim_end_matches('/').to_string();
            url.set_path(&path);
            url.to_string().trim_end_matches('/').to_string()
        }
        Err(_) => endpoint.to_string(),
    }
}

fn endpoint_scope(route: &str, identity: &str, endpoint: &str) -> String {
    let endpoint = normalized_endpoint(endpoint);
    let mut digest = Sha256::new();
    for field in [route, identity.trim(), &endpoint] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    format!("{route}::endpoint-v1::{:x}", digest.finalize())
}

/// Scope a credential to the actual resolved endpoint. OAuth's identity is the
/// account label, while API-key identity is the key. Neither is exposed in hashes.
pub fn openai_catalog_scope_for_endpoint(oauth: bool, identity: &str, endpoint: &str) -> String {
    if oauth && normalized_endpoint(endpoint) == "https://chatgpt.com/backend-api/codex" {
        openai_account_scope_from_label(Some(identity.to_string()))
    } else {
        endpoint_scope(if oauth { "oauth" } else { "api-key" }, identity, endpoint)
    }
}

pub fn openai_catalog_scope_for_credential(oauth: bool, credential: &str) -> String {
    if oauth {
        current_openai_account_scope()
    } else {
        openai_api_key_catalog_scope(credential)
    }
}

pub(super) fn openai_api_key_catalog_scope(key: &str) -> String {
    openai_catalog_scope_for_endpoint(false, key, &super::super::openai::resolve_api_base())
}

pub(super) fn configured_openai_api_key_catalog_scope() -> Option<String> {
    crate::provider_catalog::load_api_key_from_env_or_config("OPENAI_API_KEY", "openai.env")
        .filter(|key| !key.trim().is_empty())
        .map(|key| openai_api_key_catalog_scope(&key))
}

pub(super) fn current_claude_account_scope() -> String {
    openai_account_scope_from_label(auth::claude::active_account_label())
}

pub(super) fn anthropic_direct_endpoint() -> String {
    let base = std::env::var("JCODE_ANTHROPIC_API_BASE")
        .ok()
        .or_else(|| std::env::var("ANTHROPIC_BASE_URL").ok())
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty());
    match base {
        Some(base) if base.ends_with("/messages") => base,
        Some(base) => format!("{base}/messages"),
        None => "https://api.anthropic.com/v1/messages".to_string(),
    }
}

pub(super) fn current_anthropic_catalog_scope() -> String {
    anthropic_catalog_scope_for_route(super::super::anthropic::load_anthropic_api_key().is_err())
}

pub fn anthropic_catalog_scope_for_endpoint(oauth: bool, identity: &str, endpoint: &str) -> String {
    if oauth && normalized_endpoint(endpoint) == "https://api.anthropic.com/v1/messages?beta=true" {
        format!(
            "oauth::{}",
            openai_account_scope_from_label(Some(identity.to_string()))
        )
    } else {
        endpoint_scope(if oauth { "oauth" } else { "api-key" }, identity, endpoint)
    }
}

pub fn anthropic_catalog_scope_for_route(oauth: bool) -> String {
    if oauth {
        anthropic_catalog_scope_for_endpoint(
            true,
            &current_claude_account_scope(),
            "https://api.anthropic.com/v1/messages?beta=true",
        )
    } else {
        anthropic_catalog_scope_for_endpoint(
            false,
            &super::super::anthropic::load_anthropic_api_key().unwrap_or_default(),
            &anthropic_direct_endpoint(),
        )
    }
}

#[cfg(test)]
#[path = "catalog_scope_tests.rs"]
mod tests;
