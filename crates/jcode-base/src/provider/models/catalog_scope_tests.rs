//! Purpose: regress endpoint and credential isolation without external accounts.
//! Inbound: hermetic native catalog unit tests.
//! Outbound: in-memory catalog services and actual provider response parsers.

use super::*;

struct IsolatedHome {
    previous: Option<std::ffi::OsString>,
    _directory: tempfile::TempDir,
}

#[test]
fn captured_endpoint_survives_in_flight_configuration_change() {
    let _guard = crate::storage::lock_test_env();
    let _home = IsolatedHome::new();
    let previous = std::env::var_os("JCODE_OPENAI_API_BASE");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => crate::env::set_var("JCODE_OPENAI_API_BASE", value),
                None => crate::env::remove_var("JCODE_OPENAI_API_BASE"),
            }
        }
    }
    let _restore = Restore(previous);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let changed = format!("http://{}/v1", other.local_addr().unwrap());
    crate::env::set_var("JCODE_OPENAI_API_BASE", &endpoint);
    let scope = openai_catalog_scope_for_credential(false, "fixture-key");
    let (received_tx, received_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        stream.read(&mut request).unwrap();
        received_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        let body = r#"{"object":"list","data":[{"id":"gpt-inflight-future-2099","object":"model","created":1,"owned_by":"fixture"}]}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let fetched_scope = scope.clone();
    let task = runtime.spawn(async move {
        let catalog = fetch_openai_api_key_model_catalog_at_endpoint("fixture-key", &endpoint)
            .await
            .unwrap();
        persist_openai_model_catalog_for_scope(&fetched_scope, &catalog);
    });
    received_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    crate::env::set_var("JCODE_OPENAI_API_BASE", &changed);
    let changed_scope = openai_catalog_scope_for_credential(false, "fixture-key");
    assert_ne!(scope, changed_scope);
    release_tx.send(()).unwrap();
    runtime.block_on(task).unwrap();
    server.join().unwrap();
    assert_eq!(
        cached_openai_model_ids_for_scope(&scope).unwrap(),
        ["gpt-inflight-future-2099"]
    );
    assert!(cached_openai_model_ids_for_scope(&changed_scope).is_none());
    assert_eq!(
        other.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
impl IsolatedHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", directory.path());
        reset_model_catalog_services_for_tests();
        Self {
            previous,
            _directory: directory,
        }
    }
}
impl Drop for IsolatedHome {
    fn drop(&mut self) {
        reset_model_catalog_services_for_tests();
        match &self.previous {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }
}

#[test]
fn endpoint_scopes_are_opaque_normalized_and_route_specific() {
    let scope =
        openai_catalog_scope_for_endpoint(false, "test-secret", "https://EXAMPLE.test:443/v1/");
    assert_eq!(
        scope,
        openai_catalog_scope_for_endpoint(false, "test-secret", "https://example.test/v1")
    );
    assert!(!scope.contains("test-secret"));
    assert!(!scope.contains("example"));
    assert_ne!(
        scope,
        openai_catalog_scope_for_endpoint(false, "test-secret", "https://other.test/v1")
    );
    assert_ne!(
        scope,
        openai_catalog_scope_for_endpoint(false, "other-key", "https://example.test/v1")
    );
    assert_ne!(
        scope,
        openai_catalog_scope_for_endpoint(true, "test-secret", "https://example.test/v1")
    );
    assert_ne!(
        scope,
        format!("api-key::{:x}", Sha256::digest(b"test-secret"))
    );
    assert_eq!(
        openai_catalog_scope_for_endpoint(true, "work", "https://chatgpt.com/backend-api/codex"),
        "work"
    );
    assert_eq!(
        anthropic_catalog_scope_for_endpoint(
            true,
            "work",
            "https://api.anthropic.com/v1/messages?beta=true"
        ),
        "oauth::work"
    );
    assert_ne!(
        anthropic_catalog_scope_for_endpoint(true, "work", "http://127.0.0.1:1234/messages"),
        "oauth::work"
    );
}

#[test]
fn profile_snapshot_without_credential_provenance_cannot_seed_native_scope() {
    let _guard = crate::storage::lock_test_env();
    let _home = IsolatedHome::new();
    let profile = crate::provider_catalog::OPENAI_NATIVE_OPENAI_COMPAT_PROFILE;
    jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
        profile.id,
        &[jcode_provider_openrouter::ModelInfo {
            id: "gpt-profile-unknown-key-2099".to_string(),
            ..Default::default()
        }],
        Some(profile.api_base),
    );
    assert!(jcode_provider_openrouter::load_disk_cache_entry_for_namespace(profile.id).is_some());
    for key in ["fixture-old-key", "fixture-rotated-key"] {
        let scope = openai_catalog_scope_for_endpoint(false, key, profile.api_base);
        assert!(cached_openai_model_ids_for_scope(&scope).is_none());
    }
}

#[test]
fn future_schema_models_stay_with_their_endpoint() {
    let _guard = crate::storage::lock_test_env();
    let _home = IsolatedHome::new();
    let a = openai_catalog_scope_for_endpoint(false, "fixture-key", "http://127.0.0.1:32001/v1");
    let b = openai_catalog_scope_for_endpoint(false, "fixture-key", "http://127.0.0.1:32002/v1");
    let catalog = catalog::parse_openai_model_catalog(&serde_json::json!({
        "object": "list", "data": [{"id": "gpt-future-scope-2099", "object": "model", "created": 1, "owned_by": "fixture"}]
    }));
    assert_eq!(catalog.available_models, ["gpt-future-scope-2099"]);
    assert!(!ALL_OPENAI_MODELS.contains(&"gpt-future-scope-2099"));
    populate_account_models_for_scope(&a, catalog.available_models);
    assert!(known_openai_model_ids_for_scope(&a).contains(&"gpt-future-scope-2099".to_string()));
    assert!(!known_openai_model_ids_for_scope(&b).contains(&"gpt-future-scope-2099".to_string()));
    let a = anthropic_catalog_scope_for_endpoint(
        false,
        "fixture-key",
        "http://127.0.0.1:32001/v1/messages",
    );
    let b = anthropic_catalog_scope_for_endpoint(
        false,
        "fixture-key",
        "http://127.0.0.1:32002/v1/messages",
    );
    let catalog = catalog::parse_anthropic_model_catalog(&serde_json::json!({
        "data": [{"type": "model", "id": "claude-future-scope-2099", "display_name": "Future", "created_at": "2099-01-01T00:00:00Z"}], "has_more": false
    }));
    assert!(!ALL_CLAUDE_MODELS.contains(&"claude-future-scope-2099"));
    populate_anthropic_models_for_scope(&a, catalog.available_models);
    assert!(
        known_anthropic_model_ids_for_scope(&a).contains(&"claude-future-scope-2099".to_string())
    );
    assert!(
        !known_anthropic_model_ids_for_scope(&b).contains(&"claude-future-scope-2099".to_string())
    );
    reset_model_catalog_services_for_tests();
}

#[test]
fn endpoint_disk_snapshots_force_refresh_and_failure_keep_last_good() {
    let _guard = crate::storage::lock_test_env();
    let _home = IsolatedHome::new();
    let a = openai_catalog_scope_for_endpoint(false, "fixture-key", "http://127.0.0.1:32001/v1");
    let b = openai_catalog_scope_for_endpoint(false, "fixture-key", "http://127.0.0.1:32002/v1");
    let old = format!("api-key::{:x}", Sha256::digest(b"fixture-key"));
    for (scope, model) in [
        (&a, "gpt-future-a-2099"),
        (&b, "gpt-future-b-2099"),
        (&old, "gpt-unsafe-legacy-2099"),
    ] {
        let catalog = catalog::parse_openai_model_catalog(&serde_json::json!({
            "object": "list", "data": [{"id": model, "object": "model"}]
        }));
        persist_openai_model_catalog_for_scope(scope, &catalog);
    }
    reset_model_catalog_services_for_tests();
    assert_eq!(
        cached_openai_model_ids_for_scope(&a).unwrap(),
        ["gpt-future-a-2099"]
    );
    assert_eq!(
        cached_openai_model_ids_for_scope(&b).unwrap(),
        ["gpt-future-b-2099"]
    );
    let third =
        openai_catalog_scope_for_endpoint(false, "fixture-key", "http://127.0.0.1:32003/v1");
    assert!(cached_openai_model_ids_for_scope(&third).is_none());
    assert!(!OPENAI_MODEL_CATALOG_SERVICE.begin_refresh(&a));
    assert!(OPENAI_MODEL_CATALOG_SERVICE.begin_forced_refresh(&a));
    assert!(!OPENAI_MODEL_CATALOG_SERVICE.begin_forced_refresh(&a));

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/models", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        stream.read(&mut request).unwrap();
        stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let _endpoint = openai_catalog_test_endpoint(endpoint).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    assert!(
        runtime
            .block_on(fetch_openai_model_catalog("fixture-token"))
            .is_err()
    );
    server.join().unwrap();
    finish_openai_model_catalog_refresh_for_scope(&a);
    assert_eq!(
        cached_openai_model_ids_for_scope(&a).unwrap(),
        ["gpt-future-a-2099"]
    );
    assert_eq!(
        cached_openai_model_ids_for_scope(&b).unwrap(),
        ["gpt-future-b-2099"]
    );

    let a = anthropic_catalog_scope_for_endpoint(
        false,
        "fixture-key",
        "http://127.0.0.1:32001/v1/messages",
    );
    let b = anthropic_catalog_scope_for_endpoint(
        false,
        "fixture-key",
        "http://127.0.0.1:32002/v1/messages",
    );
    for (scope, model) in [(&a, "claude-future-a-2099"), (&b, "claude-future-b-2099")] {
        persist_anthropic_model_catalog_for_scope(
            scope,
            &catalog::parse_anthropic_model_catalog(
                &serde_json::json!({"data": [{"type": "model", "id": model}], "has_more": false}),
            ),
        );
    }
    reset_model_catalog_services_for_tests();
    assert_eq!(
        cached_anthropic_model_ids_for_scope(&a).unwrap(),
        ["claude-future-a-2099"]
    );
    assert_eq!(
        cached_anthropic_model_ids_for_scope(&b).unwrap(),
        ["claude-future-b-2099"]
    );
    assert!(!begin_anthropic_model_catalog_refresh_for_scope(&a));
    assert!(begin_forced_anthropic_model_catalog_refresh_for_scope(&a));
    finish_anthropic_model_catalog_refresh_for_scope(&a);
    populate_anthropic_models_for_scope(&a, Vec::new());
    assert_eq!(
        cached_anthropic_model_ids_for_scope(&a).unwrap(),
        ["claude-future-a-2099"]
    );
}
