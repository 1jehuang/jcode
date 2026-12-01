//! Purpose: Verify identical future model IDs cannot share context observations across endpoints or credentials.
//! Invariants: Fixtures use isolated settings and actual provider response schemas without external accounts.
//! Outbound module/file tree:
//! crates/jcode-base/src/provider/models/catalog_metadata_tests.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/provider/models/catalog_metadata.rs
//! ├── crates/jcode-base/src/provider/models/catalog_scope.rs
//! ├── crates/jcode-base/src/provider/models/model_catalog_state.rs
//! ├── crates/jcode-base/src/provider/models_catalog.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tempfile [test]

use super::*;

#[test]
fn native_metadata_same_future_id_isolated_by_endpoint_and_credential() {
    let _lock = crate::storage::lock_test_env();
    let directory = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", directory.path());
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            reset_scoped_metadata_for_tests();
            match &self.0 {
                Some(value) => crate::env::set_var("JCODE_HOME", value),
                None => crate::env::remove_var("JCODE_HOME"),
            }
        }
    }
    let _restore = Restore(previous);
    reset_scoped_metadata_for_tests();
    for provider in ["openai", "claude"] {
        let model = if provider == "openai" {
            "gpt-scoped-context-2099"
        } else {
            "claude-scoped-context-2099"
        };
        let scope = |key, endpoint| {
            if provider == "openai" {
                openai_catalog_scope_for_endpoint(false, key, endpoint)
            } else {
                anthropic_catalog_scope_for_endpoint(false, key, endpoint)
            }
        };
        let a = scope("key-a", "http://127.0.0.1:31001/v1");
        let b = scope("key-a", "http://127.0.0.1:31002/v1");
        let c = scope("key-b", "http://127.0.0.1:31001/v1");
        for (scope, limit) in [(&a, 123_456), (&b, 654_321), (&c, 345_678)] {
            if provider == "openai" {
                let catalog = catalog::parse_openai_model_catalog(
                    &serde_json::json!({"models":[{"slug":model,"context_window":limit}]}),
                );
                persist_openai_model_catalog_for_scope(scope, &catalog);
                populate_context_limits_for_scope(provider, scope, catalog.context_limits);
            } else {
                let catalog = catalog::parse_anthropic_model_catalog(
                    &serde_json::json!({"data":[{"type":"model","id":model,"max_input_tokens":limit}],"has_more":false}),
                );
                persist_anthropic_model_catalog_for_scope(scope, &catalog);
                populate_context_limits_for_scope(provider, scope, catalog.context_limits);
            }
            assert_eq!(
                context_limit_for_model_in_scope(model, provider, scope),
                Some(limit)
            );
        }
        for (scope, limit) in [(&a, 123_456), (&b, 654_321), (&c, 345_678)] {
            assert_eq!(
                context_limit_for_model_in_scope(model, provider, scope),
                Some(limit)
            );
            populate_context_limits_for_scope(provider, scope, HashMap::new());
            assert_eq!(
                context_limit_for_model_in_scope(model, provider, scope),
                Some(limit)
            );
        }
        reset_scoped_metadata_for_tests();
        assert_eq!(
            context_limit_for_model_in_scope(model, provider, &a),
            Some(123_456)
        );
        assert_eq!(
            context_limit_for_model_in_scope(model, provider, &b),
            Some(654_321)
        );
        assert_eq!(
            context_limit_for_model_in_scope(model, provider, &c),
            Some(345_678)
        );
        assert!(!CONTEXT_LIMIT_CACHE.read().unwrap().contains_key(model));
    }
}
