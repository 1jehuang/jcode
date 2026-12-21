use super::*;
use tokio_tungstenite::tungstenite::handshake::server::Request;

struct TestHome {
    _home: jcode_env::EnvVarGuard,
    _dir: tempfile::TempDir,
    // Declared last so env and directory cleanup finish before the lock is
    // released to the next test.
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl TestHome {
    fn new() -> Self {
        let lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().expect("temp jcode home");
        let home = jcode_env::EnvVarGuard::set("JCODE_HOME", dir.path());
        Self {
            _home: home,
            _dir: dir,
            _lock: lock,
        }
    }
}

#[test]
fn test_device_registry_pairing() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();

    // Generate pairing code
    let code = registry.generate_pairing_code();
    assert_eq!(code.len(), 6);
    assert_eq!(registry.pending_codes.len(), 1);

    // Validate correct code
    assert!(registry.validate_code(&code));
    assert_eq!(registry.pending_codes.len(), 0); // consumed

    // Validate again should fail (consumed)
    assert!(!registry.validate_code(&code));
}

#[test]
fn test_device_registry_token_auth() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();

    // Pair a device
    let token = registry.pair_device("test-device-1".to_string(), "Test iPhone".to_string(), None);

    // Validate correct token
    assert!(registry.validate_token(&token).is_some());
    let device = registry.validate_token(&token).unwrap();
    assert_eq!(device.name, "Test iPhone");
    assert_eq!(device.id, "test-device-1");

    // Validate wrong token
    assert!(registry.validate_token("wrong-token").is_none());

    // Token hash should be stored, not raw token
    assert!(registry.devices[0].token_hash.starts_with("sha256:"));
}

#[test]
fn test_device_re_pairing() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();

    // Pair same device twice
    let token1 = registry.pair_device("device-1".to_string(), "iPhone v1".to_string(), None);
    let token2 = registry.pair_device("device-1".to_string(), "iPhone v2".to_string(), None);

    // Only one device entry (old one replaced)
    assert_eq!(registry.devices.len(), 1);
    assert_eq!(registry.devices[0].name, "iPhone v2");

    // Old token should be invalid
    assert!(registry.validate_token(&token1).is_none());
    // New token should be valid
    assert!(registry.validate_token(&token2).is_some());
}

#[test]
fn test_parse_bearer_token() {
    assert_eq!(parse_bearer_token("Bearer abc"), Some("abc"));
    assert_eq!(parse_bearer_token("bearer abc"), Some("abc"));
    assert_eq!(parse_bearer_token("BEARER abc"), Some("abc"));
    assert_eq!(parse_bearer_token("Bearer"), None);
    assert_eq!(parse_bearer_token("Basic abc"), None);
    assert_eq!(parse_bearer_token("Bearer abc def"), None);
}

#[test]
fn test_parse_query_token() {
    assert_eq!(parse_query_token("token=abc"), Some("abc"));
    assert_eq!(parse_query_token("foo=bar&token=abc123"), Some("abc123"));
    assert_eq!(parse_query_token("token="), None);
    assert_eq!(parse_query_token("foo=bar"), None);
}

#[test]
fn test_hex_token_validation() {
    assert!(is_valid_hex_token(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    ));
    assert!(!is_valid_hex_token("abc"));
    assert!(!is_valid_hex_token(
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
    ));
}

#[test]
fn test_extract_ws_auth_prefers_header_and_falls_back_to_query() {
    let token_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let token_b = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    let header_request = Request::builder()
        .uri("ws://example.com/ws")
        .header("authorization", format!("Bearer {token_a}"))
        .body(())
        .expect("request");
    let header_auth = extract_ws_auth(&header_request).expect("header auth");
    assert_eq!(header_auth.token, token_a);
    assert_eq!(header_auth.source, WsAuthSource::Header);

    let query_request = Request::builder()
        .uri(format!("ws://example.com/ws?token={token_b}"))
        .body(())
        .expect("request");
    let query_auth = extract_ws_auth(&query_request).expect("query auth");
    assert_eq!(query_auth.token, token_b);
    assert_eq!(query_auth.source, WsAuthSource::Query);
}

#[test]
fn test_extract_ws_auth_rejects_conflicting_sources() {
    let token_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let token_b = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    let request = Request::builder()
        .uri(format!("ws://example.com/ws?token={token_b}"))
        .header("authorization", format!("Bearer {token_a}"))
        .body(())
        .expect("request");
    assert!(extract_ws_auth(&request).is_err());
}

#[test]
fn test_find_header_end() {
    assert_eq!(
        super::find_header_end(b"POST /pair HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}"),
        Some(38)
    );
    assert_eq!(
        super::find_header_end(b"POST /pair HTTP/1.1\r\nContent-"),
        None
    );
    assert_eq!(super::find_header_end(b""), None);
}

#[test]
fn test_authorize_ws_device_valid_token() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let token = registry.pair_device("dev-1".to_string(), "iPhone".to_string(), None);

    let device = auth::authorize_ws_device(&registry, &token).expect("valid token authorizes");
    assert_eq!(device.name, "iPhone");
    assert_eq!(device.id, "dev-1");
}

#[test]
fn test_authorize_ws_device_rejects_unknown_and_revoked_with_401() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let token = registry.pair_device("dev-1".to_string(), "iPhone".to_string(), None);

    // Unknown token -> 401 at handshake time.
    let unknown = "a".repeat(64);
    let err =
        auth::authorize_ws_device(&registry, &unknown).expect_err("unknown token must be rejected");
    assert_eq!(err.status(), 401);
    assert!(
        err.body()
            .as_deref()
            .unwrap_or_default()
            .contains("re-pair"),
        "401 body should tell the client to re-pair"
    );

    // Revoked device -> same 401 path.
    registry.devices.retain(|d| d.id != "dev-1");
    let err =
        auth::authorize_ws_device(&registry, &token).expect_err("revoked token must be rejected");
    assert_eq!(err.status(), 401);
}

#[test]
fn failed_pairing_attempts_revoke_pending_codes() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let code = registry.generate_pairing_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };

    for attempt in 1..5 {
        assert!(!registry.validate_code(wrong));
        assert_eq!(registry.pending_codes.len(), 1, "attempt {attempt}");
        assert_eq!(registry.failed_pairing_attempts, attempt);
    }

    // The fifth miss revokes every pending code, including the real one.
    assert!(!registry.validate_code(wrong));
    assert!(registry.pending_codes.is_empty());
    assert!(!registry.validate_code(&code));

    let reloaded = DeviceRegistry::load();
    assert!(reloaded.pending_codes.is_empty());
    assert_eq!(reloaded.failed_pairing_attempts, 0);
}

#[test]
fn pairing_attempt_counter_persists_and_resets_on_success() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let code = registry.generate_pairing_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };

    for _ in 0..4 {
        assert!(!registry.validate_code(wrong));
    }
    let mut reloaded = DeviceRegistry::load();
    assert_eq!(reloaded.failed_pairing_attempts, 4);
    assert_eq!(reloaded.pending_codes.len(), 1);
    assert!(reloaded.validate_code(&code));
    assert_eq!(reloaded.failed_pairing_attempts, 0);

    // Misses without a pending code are not accumulated.
    assert!(!reloaded.validate_code(wrong));
    assert_eq!(reloaded.failed_pairing_attempts, 0);
    let fresh = reloaded.generate_pairing_code();
    assert_eq!(reloaded.failed_pairing_attempts, 0);
    assert!(reloaded.validate_code(&fresh));
}

#[tokio::test]
async fn failed_pairing_save_preserves_lockout_and_refuses_pairing() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let code = registry.generate_pairing_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..4 {
        assert!(!registry.validate_code(wrong));
    }
    assert_eq!(registry.failed_pairing_attempts, 4);

    // Make the registry path unwritable in a way that fails even for root:
    // the atomic rename target is now a directory.
    let path = crate::storage::jcode_dir()
        .expect("temp jcode home")
        .join("devices.json");
    std::fs::remove_file(&path).expect("remove devices file");
    std::fs::create_dir(&path).expect("create blocking directory");

    // The fifth miss clears pending codes in memory, but cannot be persisted.
    assert!(!registry.validate_code(wrong));
    assert!(registry.unsaved_changes);
    assert!(registry.pending_codes.is_empty());

    let registry = Arc::new(tokio::sync::RwLock::new(registry));
    let request = serde_json::json!({
        "code": code,
        "device_id": "blocked-device",
        "device_name": "Blocked Device",
    })
    .to_string();
    let response = handle_pair_request(&request, &registry).await;
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");

    // Once persistence works again, the lockout is saved and the real code
    // remains invalid instead of falling back to the stale disk state.
    std::fs::remove_dir(&path).expect("remove blocking directory");
    let response = handle_pair_request(&request, &registry).await;
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");

    let reloaded = DeviceRegistry::load();
    assert!(reloaded.pending_codes.is_empty());
    assert_eq!(reloaded.failed_pairing_attempts, 0);
    assert!(reloaded.devices.is_empty());
}

#[tokio::test]
async fn pairing_retry_preserves_newer_revocations_and_codes() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let code = registry.generate_pairing_code();
    let _token = registry.pair_device(
        "existing-device".to_string(),
        "Existing Device".to_string(),
        None,
    );
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..4 {
        assert!(!registry.validate_code(wrong));
    }
    let mut disk = DeviceRegistry::load();
    assert_eq!(disk.devices.len(), 1);
    assert_eq!(disk.failed_pairing_attempts, 4);

    let path = crate::storage::jcode_dir()
        .expect("temp jcode home")
        .join("devices.json");
    std::fs::remove_file(&path).expect("remove devices file");
    std::fs::create_dir(&path).expect("create blocking directory");
    assert!(!registry.validate_code(wrong));
    assert!(registry.unsaved_changes);
    assert!(registry.pending_codes.is_empty());
    std::fs::remove_dir(&path).expect("remove blocking directory");

    // Simulate an operator revoking the old device and issuing a fresh code
    // while the gateway cache still holds the failed lockout write.
    disk.devices.clear();
    let fresh = disk.generate_pairing_code();
    let registry = Arc::new(tokio::sync::RwLock::new(registry));

    let old_request = serde_json::json!({
        "code": code,
        "device_id": "old-code-device",
        "device_name": "Old Code Device",
    })
    .to_string();
    let response = handle_pair_request(&old_request, &registry).await;
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    let reloaded = DeviceRegistry::load();
    assert!(reloaded.devices.is_empty(), "revocation must be preserved");
    assert_eq!(reloaded.pending_codes.len(), 1);
    assert_eq!(reloaded.pending_codes[0].code, fresh);
    assert_eq!(reloaded.failed_pairing_attempts, 1);

    let fresh_request = serde_json::json!({
        "code": fresh,
        "device_id": "new-device",
        "device_name": "New Device",
    })
    .to_string();
    let response = handle_pair_request(&fresh_request, &registry).await;
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let reloaded = DeviceRegistry::load();
    assert_eq!(reloaded.devices.len(), 1);
    assert_eq!(reloaded.devices[0].id, "new-device");
    assert!(reloaded.pending_codes.is_empty());
}

#[tokio::test]
async fn pairing_retry_keeps_fresh_code_reusing_revoked_value() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    let code = registry.generate_pairing_code();
    let original = registry.pending_codes[0].clone();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..4 {
        assert!(!registry.validate_code(wrong));
    }

    let path = crate::storage::jcode_dir()
        .expect("temp jcode home")
        .join("devices.json");
    std::fs::remove_file(&path).expect("remove devices file");
    std::fs::create_dir(&path).expect("create blocking directory");
    assert!(!registry.validate_code(wrong));
    assert!(registry.unsaved_changes);
    assert!(registry.pending_codes.is_empty());
    std::fs::remove_dir(&path).expect("remove blocking directory");

    // A new `jcode pair` happens to issue the same six-digit value after the
    // failed lockout write. Its timestamps identify it as a fresh entry.
    let mut disk = DeviceRegistry::load();
    let now = chrono::Utc::now();
    disk.pending_codes = vec![jcode_gateway_types::PairingCode {
        code: original.code.clone(),
        created_at: (now + chrono::Duration::seconds(1)).to_rfc3339(),
        expires_at: (now + chrono::Duration::minutes(5)).to_rfc3339(),
    }];
    disk.failed_pairing_attempts = 0;
    disk.save().expect("save fresh code");

    let registry = Arc::new(tokio::sync::RwLock::new(registry));
    let request = serde_json::json!({
        "code": original.code,
        "device_id": "fresh-device",
        "device_name": "Fresh Device",
    })
    .to_string();
    let response = handle_pair_request(&request, &registry).await;
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");

    let reloaded = DeviceRegistry::load();
    assert_eq!(reloaded.devices.len(), 1);
    assert_eq!(reloaded.devices[0].id, "fresh-device");
    assert!(reloaded.pending_codes.is_empty());
    assert_eq!(reloaded.failed_pairing_attempts, 0);
}

#[test]
fn websocket_reload_preserves_unsaved_pairing_lockout() {
    let _home = TestHome::new();
    let mut registry = DeviceRegistry::default();
    registry.generate_pairing_code();
    let token = registry.pair_device(
        "existing-device".to_string(),
        "Existing Device".to_string(),
        None,
    );
    let code = registry.generate_pairing_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..4 {
        assert!(!registry.validate_code(wrong));
    }

    let path = crate::storage::jcode_dir()
        .expect("temp jcode home")
        .join("devices.json");
    let saved = std::fs::read(&path).expect("read devices file");
    std::fs::remove_file(&path).expect("remove devices file");
    std::fs::create_dir(&path).expect("create blocking directory");
    assert!(!registry.validate_code(wrong));
    assert!(registry.unsaved_changes);
    std::fs::remove_dir(&path).expect("remove blocking directory");
    std::fs::write(&path, saved).expect("restore devices file");

    // A paired device reconnecting through WebSocket reloads the shared
    // registry. That reload must not discard the failed lockout write.
    registry.reload_preserving_unsaved_lockout();
    registry.touch_device(&token);

    let reloaded = DeviceRegistry::load();
    assert!(reloaded.pending_codes.is_empty());
    assert_eq!(reloaded.failed_pairing_attempts, 0);
    assert_eq!(reloaded.devices.len(), 1);
    assert_eq!(reloaded.devices[0].id, "existing-device");
}
