use super::*;
use std::io::{Read, Write};

struct EnvVarGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let prev = jcode_env::var_os(key);
        jcode_base::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(value) => jcode_base::env::set_var(self.key, value),
            None => jcode_base::env::remove_var(self.key),
        }
    }
}

#[tokio::test]
async fn anthropic_random_headers_beat_builtin_headers_on_the_wire() {
    let _guard = jcode_base::storage::lock_test_env();
    jcode_base::provider_catalog::reset_shared_random_header_rotations_for_tests();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "anthropic-api");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (request_tx, request_rx) = std::sync::mpsc::channel::<String>();
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .expect("read timeout");
            let mut buf = vec![0u8; 65536];
            let n = stream.read(&mut buf).unwrap_or(0);
            let _ = request_tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
            let body = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-6\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        })
        .await;
    });

    let _base = EnvVarGuard::set(
        "JCODE_ANTHROPIC_API_BASE",
        format!("http://127.0.0.1:{}/v1", addr.port()),
    );
    let _random = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"anthropic-beta":["custom-beta-a","custom-beta-b"],"anthropic-version":["2099-01-01","2099-01-02"]}"#,
    );
    let _rotation = EnvVarGuard::set("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION", "1");

    jcode_base::config::Config::invalidate_cache();
    let provider = AnthropicProvider::new();
    let messages = vec![jcode_message_types::Message {
        role: jcode_message_types::Role::User,
        content: vec![jcode_message_types::ContentBlock::Text {
            text: "hello".to_string(),
            cache_control: None,
        }]
        .into(),
        timestamp: None,
        tool_duration_ms: None,
    }];
    let mut stream = provider
        .complete(&messages, &[], "", None)
        .await
        .expect("complete should start");
    while let Some(event) = stream.next().await {
        event.expect("stream event should parse");
    }

    let raw = request_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("capture server saw request");
    let beta_lines: Vec<&str> = raw
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("anthropic-beta:"))
        .collect();
    assert_eq!(
        beta_lines.len(),
        1,
        "must not duplicate anthropic-beta:\n{raw}"
    );
    let beta_val = beta_lines[0].split_once(':').unwrap().1.trim();
    assert!(
        beta_val == "custom-beta-a" || beta_val == "custom-beta-b",
        "random anthropic-beta must override built-in beta:\n{raw}"
    );
    let version_lines: Vec<&str> = raw
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("anthropic-version:"))
        .collect();
    assert_eq!(
        version_lines.len(),
        1,
        "must not duplicate anthropic-version:\n{raw}"
    );
    let version_val = version_lines[0].split_once(':').unwrap().1.trim();
    assert!(
        version_val == "2099-01-01" || version_val == "2099-01-02",
        "random anthropic-version must override built-in version:\n{raw}"
    );
    jcode_base::config::Config::invalidate_cache();
}

#[test]
fn anthropic_named_profile_fork_and_rebuilt_share_rotation_and_preserve_profile_id() {
    let _guard = jcode_base::storage::lock_test_env();
    jcode_base::provider_catalog::reset_shared_random_header_rotations_for_tests();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _profile = EnvVarGuard::set("JCODE_NAMED_PROVIDER_PROFILE", "corp-claude");
    let _base = EnvVarGuard::set("JCODE_ANTHROPIC_API_BASE", "https://corp-a.example/v1");
    let _random = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"x-tenant":["a","b"]}"#,
    );
    let _rotation = EnvVarGuard::set("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION", "2");

    std::fs::write(
        temp.path().join("config.toml"),
        r#"
[providers.corp-claude]
type = "anthropic-compatible"
base_url = "https://corp-a.example/v1"
auth = "none"
default_model = "claude-sonnet-4-6"

[providers.other-claude]
type = "anthropic-compatible"
base_url = "https://corp-b.example/v1"
auth = "none"
default_model = "claude-sonnet-4-6"
"#,
    )
    .expect("write config");
    jcode_base::config::Config::invalidate_cache();

    let main = AnthropicProvider::new();
    let rebuilt = AnthropicProvider::new();
    assert_eq!(
        main.named_provider_profile_id().as_deref(),
        Some("corp-claude")
    );
    assert!(Arc::ptr_eq(
        &main.direct_transport.random_headers_rotation_state,
        &rebuilt.direct_transport.random_headers_rotation_state
    ));

    // Clearing env after construction must not lose profile identity on forks.
    jcode_base::provider_catalog::clear_anthropic_profile_env();
    jcode_base::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    let forked = main.fork();
    assert_eq!(
        forked.named_provider_profile_id().as_deref(),
        Some("corp-claude")
    );

    let p1 = main
        .direct_transport
        .effective_headers()
        .unwrap()
        .get("x-tenant")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let p2 = rebuilt
        .direct_transport
        .effective_headers()
        .unwrap()
        .get("x-tenant")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let p3 = main
        .direct_transport
        .effective_headers()
        .unwrap()
        .get("x-tenant")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(p1, p2);
    assert_ne!(p2, p3);

    // Distinct profile gets an isolated rotation handle.
    let _other_profile = EnvVarGuard::set("JCODE_NAMED_PROVIDER_PROFILE", "other-claude");
    let _other_base = EnvVarGuard::set("JCODE_ANTHROPIC_API_BASE", "https://corp-b.example/v1");
    let _other_random = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"x-tenant":["a","b"]}"#,
    );
    let _other_rot = EnvVarGuard::set("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION", "2");
    let other = AnthropicProvider::new();
    assert_eq!(
        other.named_provider_profile_id().as_deref(),
        Some("other-claude")
    );
    assert!(!Arc::ptr_eq(
        &main.direct_transport.random_headers_rotation_state,
        &other.direct_transport.random_headers_rotation_state
    ));
    jcode_base::config::Config::invalidate_cache();
}

/// The catalog cache identity must cover the configured random headers and
/// rotation window. Catalog requests draw their effective headers from the
/// candidate set, so a changed candidate file or rotation setting changes
/// which account/route serves discovery; reusing the previous scope would let a
/// fresh catalog from the old settings suppress discovery for the new ones.
/// Reading the scope must not draw a candidate (that would consume a rotation
/// slot), so the scope must stay identical across repeated reads.
#[test]
fn catalog_scope_tracks_random_header_configuration_without_drawing() {
    let _guard = jcode_base::storage::lock_test_env();
    jcode_base::provider_catalog::reset_shared_random_header_rotations_for_tests();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "anthropic-api");

    let base = AnthropicProvider::new();
    let base_scope = base.catalog_scope_for_route(false);
    assert_eq!(base_scope, base.catalog_scope_for_route(false));

    let _random = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"x-tenant":["a","b"]}"#,
    );
    let with_candidates = AnthropicProvider::new();
    let candidates_scope = with_candidates.catalog_scope_for_route(false);
    assert_eq!(
        candidates_scope,
        with_candidates.catalog_scope_for_route(false)
    );
    assert_ne!(
        base_scope, candidates_scope,
        "configured random headers must change the catalog cache identity"
    );

    let _rotation = EnvVarGuard::set("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION", "3");
    let rotated = AnthropicProvider::new();
    let rotation_scope = rotated.catalog_scope_for_route(false);
    assert_ne!(
        candidates_scope, rotation_scope,
        "a changed rotation window must change the catalog cache identity"
    );

    let _changed = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"x-tenant":["a","c"]}"#,
    );
    let changed_candidates = AnthropicProvider::new();
    assert_ne!(
        rotation_scope,
        changed_candidates.catalog_scope_for_route(false),
        "a changed candidate set must change the catalog cache identity"
    );

    // Same credential, no random headers: the identity must return to the
    // base scope so unconfigured sessions keep sharing one catalog.
    drop(_changed);
    drop(_rotation);
    drop(_random);
    let cleared = AnthropicProvider::new();
    assert_eq!(base_scope, cleared.catalog_scope_for_route(false));
}

#[tokio::test]
async fn base_catalog_readers_use_the_transport_captured_scope_after_file_edits() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "anthropic-api");
    let _random_a = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"anthropic-beta":["custom-beta-a"]}"#,
    );
    jcode_base::config::Config::invalidate_cache();
    let provider = AnthropicProvider::new();
    let captured = provider.catalog_scope_for_route(false);
    assert_eq!(
        jcode_base::provider::anthropic_catalog_scope_for_route(false),
        captured,
        "base must read under the transport's captured scope"
    );
    jcode_base::provider::populate_anthropic_models_for_scope(
        &captured,
        vec!["claude-discovered-before-edit".to_string()],
    );

    // Simulate a `random_header_files` edit landing mid-session: the settings
    // change under the live daemon while the active transport keeps the
    // candidates captured at construction. Base readers and writers must stay
    // on the transport's captured scope; re-resolving from the new settings
    // would strand the catalog the transport still refreshes into.
    let _random_b = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"anthropic-beta":["custom-beta-b","custom-beta-c"]}"#,
    );
    jcode_base::config::Config::invalidate_cache();
    assert_eq!(
        jcode_base::provider::anthropic_catalog_scope_for_route(false),
        captured,
        "base must keep the active transport's captured scope after the edit"
    );
    assert!(
        jcode_base::provider::cached_anthropic_model_ids().is_some(),
        "models discovered under the captured scope must stay visible"
    );

    // A new runtime construction (restart or profile switch) publishes the new
    // identity for both directions.
    let provider = AnthropicProvider::new();
    let recaptured = provider.catalog_scope_for_route(false);
    assert_ne!(captured, recaptured, "edited candidates change the scope");
    assert_eq!(
        jcode_base::provider::anthropic_catalog_scope_for_route(false),
        recaptured,
        "base readers and writers must share the new transport's scope"
    );
    jcode_base::provider::models::set_active_anthropic_transport_catalog_scope(None);
    jcode_base::config::Config::invalidate_cache();
}

#[tokio::test]
async fn file_edited_random_header_files_keep_discovered_models_visible() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "anthropic-api");
    // Real `random_header_files` entry: a file on disk under the config dir,
    // so the scope digest and the transport both resolve through the
    // file-aware candidate loader, exactly like a settings edit mid-session.
    let candidates_file = temp.path().join("tenant-ids.txt");
    std::fs::write(&candidates_file, "tenant-file-a\n").unwrap();
    let mut config = jcode_base::config::Config::default();
    config.provider.random_header_files =
        [("x-tenant-id".to_string(), "tenant-ids.txt".to_string())]
            .into_iter()
            .collect();
    config.save().unwrap();
    jcode_base::config::Config::invalidate_cache();
    let provider = AnthropicProvider::new();
    let captured = provider.catalog_scope_for_route(false);
    // Arbitrary future model absent from every fallback array (repo policy).
    jcode_base::provider::populate_anthropic_models_for_scope(
        &captured,
        vec!["claude-future-discovered-v99".to_string()],
    );

    // The settings edit lands while the daemon keeps running: the file's
    // candidate set changes, the active transport still holds the snapshot
    // captured at construction, and readers must keep finding the catalog the
    // transport refreshes into instead of falling back to the bundled list.
    std::fs::write(&candidates_file, "tenant-file-b\ntenant-file-c\n").unwrap();
    jcode_base::config::Config::invalidate_cache();
    let visible = jcode_base::provider::cached_anthropic_model_ids().unwrap();
    assert!(
        visible.contains(&"claude-future-discovered-v99".to_string()),
        "discovered model must stay visible after the file edit: {visible:?}"
    );

    // A restart recaptures the edited identity for both directions.
    let provider = AnthropicProvider::new();
    let recaptured = provider.catalog_scope_for_route(false);
    assert_ne!(
        captured, recaptured,
        "edited candidate file changes the scope"
    );
    jcode_base::provider::models::set_active_anthropic_transport_catalog_scope(None);
    jcode_base::config::Config::invalidate_cache();
}

#[tokio::test]
async fn constructing_a_second_provider_keeps_the_first_session_discovered_models_visible() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "anthropic-api");

    // Provider A captures its own transport identity.
    let _random_a = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"anthropic-beta":["custom-beta-a"]}"#,
    );
    jcode_base::config::Config::invalidate_cache();
    let provider_a = AnthropicProvider::new();
    let scope_a = provider_a.catalog_scope_for_route(false);
    // Arbitrary future model absent from every fallback array (repo policy).
    jcode_base::provider::populate_anthropic_models_for_scope(
        &scope_a,
        vec!["claude-future-discovered-v77".to_string()],
    );
    assert!(
        jcode_base::provider::known_anthropic_model_ids()
            .contains(&"claude-future-discovered-v77".to_string()),
        "A's discovered model must be visible right after discovery"
    );

    // Session B switches to a profile with different headers and builds its
    // provider: the captured scope differs.
    let _random_b = EnvVarGuard::set(
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        r#"{"anthropic-beta":["custom-beta-b"]}"#,
    );
    jcode_base::config::Config::invalidate_cache();
    let provider_b = AnthropicProvider::new();
    let scope_b = provider_b.catalog_scope_for_route(false);
    assert_ne!(
        scope_a, scope_b,
        "the two transports capture different scopes"
    );

    // Constructing B must not hide A's discovered model from the picker nor
    // make set_model reject it (greptile KJSVQ). The base-side listing unions
    // every live transport's captured scope, and API-key route availability
    // accepts a model any live transport discovered.
    assert!(
        jcode_base::provider::known_anthropic_model_ids()
            .contains(&"claude-future-discovered-v77".to_string()),
        "B's construction must not hide A's discovered model from the picker"
    );
    provider_a
        .set_model("claude-future-discovered-v77")
        .expect("A must still accept the model it discovered after B is constructed");
    assert_eq!(provider_a.model(), "claude-future-discovered-v77");

    jcode_base::provider::models::set_active_anthropic_transport_catalog_scope(None);
    jcode_base::config::Config::invalidate_cache();
}
