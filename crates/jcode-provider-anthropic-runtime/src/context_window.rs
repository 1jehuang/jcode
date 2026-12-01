//! Purpose: resolve runtime context capacity from its credential/endpoint catalog.
//! Inbound: AnthropicProvider::context_window and focused context tests.
//! Outbound: jcode_base::provider scoped metadata and static core fallbacks.
//!
//! Context-window resolution for the Anthropic runtime.
//!
//! The default `Provider::context_window` uses the cache-free lookup, so a live
//! catalog limit for a Claude id that the static classifier does not know yet
//! never reached the TUI meter or the compaction budget and silently fell back
//! to 200K. Resolving through the cache-aware lookup fixes that (see #578).

/// Resolve the context window for `model` on the Anthropic route.
pub(crate) fn resolve_for_scope(model: &str, scope: &str) -> usize {
    jcode_base::provider::context_limit_for_model_in_scope(model, "claude", scope)
        .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT)
}

#[cfg(test)]
pub(crate) fn resolve(model: &str) -> usize {
    jcode_base::provider::context_limit_for_model_with_provider(model, Some("claude"))
        .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    #[test]
    fn runtime_same_future_model_keeps_endpoint_and_key_capacity() {
        let _lock = jcode_base::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        jcode_base::env::set_var("JCODE_HOME", home.path());
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                jcode_base::provider::models::reset_model_catalog_services_for_tests();
                match &self.0 {
                    Some(value) => jcode_base::env::set_var("JCODE_HOME", value),
                    None => jcode_base::env::remove_var("JCODE_HOME"),
                }
            }
        }
        let _restore = Restore(previous);
        let model = "claude-runtime-context-future-2099";
        let make = |endpoint: &str, key: &str, limit| {
            let mut runtime = AnthropicProvider::new();
            runtime.direct_transport.api_url = endpoint.to_string();
            runtime.profile_api_key = Some(Ok(key.to_string()));
            *runtime.credential_mode.try_write().unwrap() = AnthropicCredentialMode::ApiKey;
            *runtime.model.write().unwrap() = model.to_string();
            let scope = runtime.catalog_scope_for_route(false);
            let catalog = jcode_base::provider::AnthropicModelCatalog {
                available_models: vec![model.into()],
                context_limits: std::collections::HashMap::from([(model.into(), limit)]),
            };
            jcode_base::provider::persist_anthropic_model_catalog_for_scope(&scope, &catalog);
            runtime
        };
        let a = make(
            "http://127.0.0.1:31001/v1/messages",
            "fixture-key-a",
            123_456,
        );
        let b = make(
            "http://127.0.0.1:31002/v1/messages",
            "fixture-key-a",
            654_321,
        );
        let c = make(
            "http://127.0.0.1:31001/v1/messages",
            "fixture-key-b",
            345_678,
        );
        assert_eq!(a.context_window(), 123_456);
        assert_eq!(b.context_window(), 654_321);
        assert_eq!(c.context_window(), 345_678);
        assert_eq!(a.fork().context_window(), 123_456);
        assert_eq!(a.context_window(), 123_456);
    }

    #[test]
    fn known_native_1m_model_resolves_to_one_million() {
        assert_eq!(resolve("claude-opus-5"), 1_000_000);
    }

    #[test]
    fn standard_model_keeps_two_hundred_k() {
        assert_eq!(resolve("claude-sonnet-4-5"), 200_000);
    }
}
