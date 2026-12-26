//! Context-window resolution for the Anthropic runtime.
//!
//! The default `Provider::context_window` uses the cache-free lookup, so a live
//! catalog limit for a Claude id that the static classifier does not know yet
//! never reached the TUI meter or the compaction budget and silently fell back
//! to 200K. Resolving through the cache-aware lookup fixes that (see #578).

use super::{AnthropicProvider, catalog};
use jcode_provider_core::{Provider, ResolvedCredential};

impl AnthropicProvider {
    /// Context window from the catalog of the login or key this session uses.
    pub(crate) fn catalog_context_window(&self) -> usize {
        let oauth = match self.active_resolved_credential() {
            Some(credential) => credential == ResolvedCredential::Oauth,
            // No request has settled automatic mode yet, and it tries OAuth first.
            None => self
                .load_oauth_credentials()
                .is_ok_and(|creds| catalog::oauth_is_usable(&creds)),
        };
        let configured_first = !oauth && self.profile_api_key.is_some();
        let scope = self.catalog_scope_for_route(oauth);
        resolve(&self.model(), &scope, configured_first)
    }
}

fn resolve(model: &str, scope: &str, configured_first: bool) -> usize {
    jcode_base::provider::models::claude_context_limit_for_scope(model, scope, configured_first)
        .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_native_1m_model_resolves_to_one_million() {
        let _lock = jcode_base::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let limit = resolve("claude-opus-5", "oauth::no-catalog", false);
        assert_eq!(limit, 1_000_000);
    }

    #[test]
    fn standard_model_keeps_two_hundred_k() {
        let limit = resolve("claude-sonnet-4-5", "oauth::no-catalog", false);
        assert_eq!(limit, 200_000);
    }
}
