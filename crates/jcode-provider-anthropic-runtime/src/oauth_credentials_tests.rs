use super::*;

#[tokio::test]
async fn live_cli_validation_receipt_and_cold_native_loader_serve_the_same_successor() {
    use auth::claude_cli_completion::{self, LoginSource};
    for preexisting_copy in [false, true] {
        let env = TestEnv::new();
        let default = save("default", "unrelated-validation-default");
        auth::claude::set_active_account(&default).unwrap();
        let original_account =
            auth::claude::load_auth_file().unwrap().anthropic_accounts[0].clone();
        let selection = auth::claude::get_active_account_override();
        let path = env.sandbox.root().join("claude-config/.credentials.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
        &path,
        serde_json::json!({"claudeAiOauth": {
            "accessToken":"validation-file-access", "refreshToken":"validation-file-refresh",
            "expiresAt":chrono::Utc::now().timestamp_millis()+3_600_000, "scopes":["user:inference"]
        }})
        .to_string(),
    )
    .unwrap();
        jcode_base::config::Config::allow_external_auth_source_for_path(
            auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &path,
        )
        .unwrap();
        let foreign = std::fs::read(&path).unwrap();
        let original = auth::claude::load_credentials().unwrap();
        let existing_pin = preexisting_copy.then(|| {
            let label = auth::claude::upsert_account(auth::claude::AnthropicAccount {
                record_id: None,
                label: "copied-file-login".into(),
                access: original.access_token.clone(),
                refresh: original.refresh_token.clone(),
                expires: original.expires_at,
                email: None,
                subscription_type: None,
                scopes: original.scopes.clone(),
            })
            .unwrap();
            auth::account_pins::claude_pin(&label).unwrap()
        });
        assert!(
            !env.sandbox
                .root()
                .join("claude-external-refresh.json")
                .exists()
        );
        let acquired =
            claude_cli_completion::capture(&original, LoginSource::File(path.clone()), None)
                .unwrap();
        let validated = claude_cli_completion::with_validation_refreshes_from_source(
            original.clone(),
            LoginSource::File(path.clone()),
            async {
                oauth::refresh_claude_tokens_with_request(
                    &original.refresh_token,
                    |grant| async move {
                        assert_eq!(grant, "validation-file-refresh");
                        Ok(response("validation-successor"))
                    },
                )
                .await?;
                Ok(())
            },
        )
        .await
        .unwrap();
        let completed = claude_cli_completion::capture(
            &validated,
            LoginSource::File(path.clone()),
            Some(&acquired),
        )
        .unwrap();
        let flow = claude_cli_completion::LoginFlow::new().unwrap();
        let attempt = claude_cli_completion::claim(&flow.path).unwrap();
        claude_cli_completion::finish(&flow.path, &attempt, Some(completed.clone())).unwrap();
        claude_cli_completion::with_verified_receipt(
            &flow.path,
            &attempt,
            &completed.fingerprint,
            || {
                assert_eq!(
                    claude_cli_completion::fingerprint(&auth::claude::load_credentials()?),
                    completed.fingerprint
                );
                Ok(())
            },
        )
        .unwrap();
        let provider = offline_provider();
        provider.set_oauth_account(None).unwrap();
        provider
            .set_credential_mode(AnthropicCredentialMode::OAuth)
            .unwrap();
        assert_eq!(provider.get_oauth_access_token_with_refresh(|_, _| async {
        panic!("the cold daemon loader must use the validated successor without another exchange")
    }).await.unwrap().0, "validation-successor");
        {
            let cached = provider.credentials.read().await;
            let cached = cached.as_ref().unwrap();
            assert_eq!(cached.refresh_token, "validation-successor-refresh");
            assert!(matches!(
                cached.refresh_source,
                auth::claude::ClaudeRefreshSource::External(_)
            ));
        }
        oauth::refresh_claude_tokens_with_request(
            "validation-successor-refresh",
            |grant| async move {
                assert_eq!(grant, "validation-successor-refresh");
                Ok(response("validation-second-successor"))
            },
        )
        .await
        .unwrap();
        let current = auth::claude::load_credentials().unwrap();
        assert_eq!(current.refresh_token, "validation-second-successor-refresh");
        let continued = claude_cli_completion::capture(
            &current,
            LoginSource::File(path.clone()),
            Some(&completed),
        )
        .unwrap();
        assert_eq!(continued.saved_account, completed.saved_account);
        let next_flow = claude_cli_completion::LoginFlow::new().unwrap();
        let next_attempt = claude_cli_completion::claim(&next_flow.path).unwrap();
        claude_cli_completion::finish(&next_flow.path, &next_attempt, Some(continued.clone()))
            .unwrap();
        claude_cli_completion::with_verified_receipt(
            &next_flow.path,
            &next_attempt,
            &continued.fingerprint,
            || {
                assert_eq!(
                    claude_cli_completion::fingerprint(&auth::claude::load_credentials()?),
                    continued.fingerprint
                );
                Ok(())
            },
        )
        .unwrap();
        let fresh_daemon = offline_provider();
        for daemon in [&provider, &fresh_daemon] {
            daemon
                .set_credential_mode(AnthropicCredentialMode::OAuth)
                .unwrap();
            assert_eq!(
            daemon
                .get_oauth_access_token_with_refresh(|_, _| async {
                    panic!(
                        "a fresh daemon must follow R2 through the unchanged original file proof"
                    )
                })
                .await
                .unwrap()
                .0,
            "validation-second-successor"
        );
            let cached = daemon.credentials.read().await;
            assert_eq!(
                cached.as_ref().unwrap().refresh_token,
                "validation-second-successor-refresh"
            );
            assert!(matches!(
                cached.as_ref().unwrap().refresh_source,
                auth::claude::ClaudeRefreshSource::External(_)
            ));
        }
        assert!(provider.oauth_account_pin().is_none());
        if let Some(pin) = existing_pin {
            assert_eq!(completed.saved_account.as_deref(), Some(pin.label.as_str()));
            assert_eq!(
                auth::account_pins::claude_pin(&pin.label)
                    .unwrap()
                    .record_id,
                pin.record_id
            );
        }
        assert_eq!(auth::claude::list_accounts().unwrap().len(), 2);
        assert_eq!(
            auth::claude::load_auth_file()
                .unwrap()
                .active_anthropic_account,
            Some(default)
        );
        assert_eq!(
            serde_json::to_value(&auth::claude::load_auth_file().unwrap().anthropic_accounts[0])
                .unwrap(),
            serde_json::to_value(original_account).unwrap()
        );
        assert_eq!(auth::claude::get_active_account_override(), selection);
        assert_eq!(std::fs::read(path).unwrap(), foreign);
    }
}

struct EnvGuard(&'static str, Option<std::ffi::OsString>);
impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = jcode_env::var_os(key);
        jcode_base::env::set_var(key, value);
        Self(key, previous)
    }
    fn remove(key: &'static str) -> Self {
        let guard = Self::set(key, "");
        jcode_base::env::remove_var(key);
        guard
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.1 {
            Some(value) => jcode_base::env::set_var(self.0, value),
            None => jcode_base::env::remove_var(self.0),
        }
    }
}
struct TestEnv {
    _guards: Vec<EnvGuard>,
    sandbox: auth::test_sandbox::AuthTestSandbox,
    previous_override: Option<String>,
}
impl TestEnv {
    fn new() -> Self {
        let sandbox = auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let previous_override = auth::claude::get_active_account_override();
        auth::claude::set_active_account_override(None);
        let config = sandbox.root().join("claude-config");
        Self {
            _guards: vec![
                EnvGuard::set("HOME", sandbox.root()),
                EnvGuard::set("JCODE_GLOBAL_HOME", sandbox.root().join("global")),
                EnvGuard::set("XDG_CONFIG_HOME", sandbox.root().join("config")),
                EnvGuard::remove("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES"),
                EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", ""),
                EnvGuard::set("CLAUDE_CONFIG_DIR", config),
                EnvGuard::set("JCODE_TEST_SESSION", "1"),
            ],
            sandbox,
            previous_override,
        }
    }
}
impl Drop for TestEnv {
    fn drop(&mut self) {
        auth::claude::set_active_account_override(self.previous_override.take());
    }
}
// Construct outside Tokio so the constructor cannot spawn its usage prewarm.
fn offline_provider() -> AnthropicProvider {
    std::thread::spawn(AnthropicProvider::new).join().unwrap()
}

fn account(label: &str, token: &str) -> auth::claude::AnthropicAccount {
    auth::claude::AnthropicAccount {
        record_id: None,
        label: label.into(),
        access: token.into(),
        refresh: format!("{token}-refresh"),
        expires: chrono::Utc::now().timestamp_millis() + 3_600_000,
        email: Some(format!("{token}@example.invalid")),
        subscription_type: Some("max".into()),
        scopes: vec!["user:inference".into()],
    }
}
fn save(label: &str, token: &str) -> String {
    auth::claude::upsert_account(account(label, token)).unwrap()
}
fn response(token: &str) -> oauth::OAuthTokens {
    oauth::OAuthTokens {
        access_token: token.into(),
        refresh_token: format!("{token}-refresh"),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        id_token: None,
        scopes: vec!["user:inference".into()],
    }
}

#[tokio::test]
async fn live_credentials_same_label_relogin_reaches_independent_session_caches() {
    let _env = TestEnv::new();
    let label = save("work", "old-login");
    let sessions = [offline_provider(), offline_provider()];
    for provider in &sessions {
        assert_eq!(
            provider.get_oauth_access_token().await.unwrap().0,
            "old-login"
        );
    }
    save(&label, "new-login");
    for provider in &sessions {
        assert_eq!(
            provider.get_oauth_access_token().await.unwrap().0,
            "new-login"
        );
    }
}

#[tokio::test]
async fn live_credentials_default_changes_preserve_explicit_bindings_and_removed_binding_fails() {
    let _env = TestEnv::new();
    let first = save("work", "first");
    let second = save("personal", "second");
    auth::claude::set_active_account(&first).unwrap();
    let default = offline_provider();
    let bound = offline_provider();
    bound.set_oauth_account(Some(&first)).unwrap();
    assert_eq!(default.get_oauth_access_token().await.unwrap().0, "first");
    assert_eq!(bound.get_oauth_access_token().await.unwrap().0, "first");
    auth::claude::set_active_account(&second).unwrap();
    assert_eq!(default.get_oauth_access_token().await.unwrap().0, "second");
    assert_eq!(bound.get_oauth_access_token().await.unwrap().0, "first");
    auth::claude::remove_account(&first).unwrap();
    assert!(bound.get_oauth_access_token().await.is_err());
}

#[tokio::test]
async fn live_credentials_external_rewrite_and_revocation_replace_a_fresh_cache() {
    let env = TestEnv::new();
    let path = env.sandbox.root().join("claude-config/.credentials.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let write = |token: &str| {
        std::fs::write(
            &path,
            serde_json::json!({"claudeAiOauth":{
                "accessToken": token, "refreshToken": format!("{token}-refresh"),
                "expiresAt": chrono::Utc::now().timestamp_millis()+3_600_000,
                "scopes":["user:inference"]
            }})
            .to_string(),
        )
        .unwrap();
    };
    write("external-first");
    jcode_base::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    let provider = offline_provider();
    assert_eq!(
        provider.get_oauth_access_token().await.unwrap().0,
        "external-first"
    );
    write("external-second");
    assert_eq!(
        provider.get_oauth_access_token().await.unwrap().0,
        "external-second"
    );
    jcode_base::config::Config::revoke_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    assert!(provider.get_oauth_access_token().await.is_err());
}

#[tokio::test]
async fn live_credentials_forced_refresh_joins_new_login_without_network_or_old_refresh() {
    let _env = TestEnv::new();
    let label = save("work", "first");
    let provider = offline_provider();
    provider.get_oauth_access_token().await.unwrap();
    save(&label, "replacement");
    for token in ["first-refresh", "replacement-refresh"] {
        auth::refresh_state::record_permanent_rejection("claude", token, "synthetic rejection")
            .unwrap();
    }
    assert_eq!(
        force_refresh_oauth_token(
            provider.credentials.clone(),
            &jcode_provider_core::AccountScope::Legacy
        )
        .await
        .unwrap(),
        "replacement"
    );
    let mut auth = auth::claude::load_auth_file().unwrap();
    auth.anthropic_accounts[0].scopes = vec!["user:profile".into()];
    auth::claude::save_auth_file(&auth).unwrap();
    assert!(provider.get_oauth_access_token().await.is_err());
    assert!(
        force_refresh_oauth_token(
            provider.credentials.clone(),
            &jcode_provider_core::AccountScope::Legacy
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn live_credentials_finished_refresh_does_not_restore_old_choice_or_removed_login() {
    let _env = TestEnv::new();
    let first = save("work", "first");
    let second = save("personal", "second");
    auth::claude::set_active_account(&first).unwrap();
    let source = ("first".into(), "first-refresh".into());
    let credentials = Arc::new(RwLock::new(None));
    auth::claude::set_active_account(&second).unwrap();
    assert_eq!(
        commit_claude_refresh(
            &credentials,
            &jcode_provider_core::AccountScope::Legacy,
            source.clone(),
            response("rotated-first")
        )
        .await
        .unwrap(),
        "second"
    );
    assert!(credentials.read().await.is_none());
    let pin = auth::account_pins::claude_pin(&first).unwrap();
    auth::claude::remove_account(&first).unwrap();
    assert!(
        commit_claude_refresh(
            &credentials,
            &jcode_provider_core::AccountScope::Pinned(pin),
            source,
            response("rotated-first")
        )
        .await
        .is_err()
    );
    assert!(credentials.read().await.is_none());
}

#[tokio::test]
async fn live_credentials_finished_refresh_keeps_external_rotation_and_persisted_rotation() {
    let _env = TestEnv::new();
    let label = save("work", "first");
    let source = ("first".into(), "first-refresh".into());
    let credentials = Arc::new(RwLock::new(None));
    assert_eq!(
        commit_claude_refresh(
            &credentials,
            &jcode_provider_core::AccountScope::Legacy,
            source.clone(),
            response("rotated-first")
        )
        .await
        .unwrap(),
        "rotated-first"
    );
    assert_eq!(
        resolve_oauth_access_token(&credentials, &jcode_provider_core::AccountScope::Legacy)
            .await
            .unwrap()
            .0,
        "rotated-first"
    );
    save(&label, "persisted-rotation");
    assert_eq!(
        commit_claude_refresh(
            &credentials,
            &jcode_provider_core::AccountScope::Legacy,
            source,
            response("persisted-rotation")
        )
        .await
        .unwrap(),
        "persisted-rotation"
    );
    assert_eq!(
        resolve_oauth_access_token(&credentials, &jcode_provider_core::AccountScope::Legacy)
            .await
            .unwrap()
            .0,
        "persisted-rotation"
    );
}

async fn request_bearer(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let mut reader = BufReader::new(stream);
    let mut bearer = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("authorization") {
                bearer = value.trim().into();
            }
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    bearer
}
async fn send_response(stream: &mut tokio::net::TcpStream, status: u16, body: &str) {
    use tokio::io::AsyncWriteExt;
    let response = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}
const SUCCESS: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

#[tokio::test]
async fn live_credentials_real_fork_and_retry_use_the_latest_default_bearer() {
    let _env = TestEnv::new();
    for follows_saved_default in [false, true] {
        let first = save("work", "first");
        let second = save("personal", "second");
        auth::claude::set_active_account(&first).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/messages", listener.local_addr().unwrap());
        let mut provider = offline_provider();
        provider.direct_transport.oauth_api_url = Some(url);
        provider.oauth_preflight_done.store(true, Ordering::Relaxed);
        provider.set_model("claude-sonnet-4-6").unwrap();
        if follows_saved_default {
            provider.set_oauth_account(None).unwrap();
        }
        let fork = provider.fork();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for index in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                seen.push(request_bearer(&mut stream).await);
                if index == 1 {
                    send_response(
                        &mut stream,
                        503,
                        r#"{"error":{"type":"overloaded_error","message":"overloaded"}}"#,
                    )
                    .await;
                } else {
                    send_response(&mut stream, 200, SUCCESS).await;
                }
            }
            seen
        });
        let run = async {
            let mut stream = fork.complete(&[], &[], "fixture", None).await.unwrap();
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
            let mut stream = fork.complete(&[], &[], "fixture", None).await.unwrap();
            let mut changed = false;
            while let Some(event) = stream.next().await {
                if matches!(
                    event.unwrap(),
                    StreamEvent::ConnectionPhase {
                        phase: jcode_message_types::ConnectionPhase::Retrying { .. }
                    }
                ) {
                    if follows_saved_default {
                        auth::claude::set_default_account(&second).unwrap();
                    } else {
                        auth::claude::set_active_account(&second).unwrap();
                    }
                    changed = true;
                }
            }
            assert!(changed);
            assert_eq!(
                server.await.unwrap(),
                ["Bearer first", "Bearer first", "Bearer second"]
            );
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), run)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn live_credentials_waiting_for_the_cache_lock_observe_the_current_login() {
    let _env = TestEnv::new();
    let label = save("work", "first");
    let provider = Arc::new(offline_provider());
    for forced in [false, true] {
        save(&label, "first");
        provider.get_oauth_access_token().await.unwrap();
        let held = provider.credentials.write().await;
        let task_provider = provider.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            started_tx.send(()).unwrap();
            if forced {
                force_refresh_oauth_token(
                    task_provider.credentials.clone(),
                    &jcode_provider_core::AccountScope::Legacy,
                )
                .await
            } else {
                task_provider
                    .get_oauth_access_token()
                    .await
                    .map(|result| result.0)
            }
        });
        started_rx.await.unwrap();
        tokio::task::yield_now().await;
        save(&label, "replacement");
        // A regression must fail before contacting an OAuth endpoint.
        for token in ["first-refresh", "replacement-refresh"] {
            auth::refresh_state::record_permanent_rejection("claude", token, "synthetic rejection")
                .unwrap();
        }
        drop(held);
        assert_eq!(task.await.unwrap().unwrap(), "replacement");
    }
}

#[test]
fn live_credentials_rejected_stale_refresh_can_use_a_new_login_but_not_stale_or_invalid_credentials()
 {
    let _env = TestEnv::new();
    let label = save("work", "first");
    let source = ("first".into(), "first-refresh".into());
    assert_eq!(
        replacement_after_refresh_failure(&jcode_provider_core::AccountScope::Legacy, &source)
            .unwrap(),
        None
    );
    save(&label, "replacement");
    assert_eq!(
        replacement_after_refresh_failure(&jcode_provider_core::AccountScope::Legacy, &source)
            .unwrap()
            .as_deref(),
        Some("replacement")
    );
    let mut saved = auth::claude::load_auth_file().unwrap();
    saved.anthropic_accounts[0].expires = 1;
    auth::claude::save_auth_file(&saved).unwrap();
    assert!(
        replacement_after_refresh_failure(&jcode_provider_core::AccountScope::Legacy, &source)
            .is_err()
    );
    saved.anthropic_accounts[0].expires = chrono::Utc::now().timestamp_millis() + 3_600_000;
    saved.anthropic_accounts[0].scopes = vec!["user:profile".into()];
    auth::claude::save_auth_file(&saved).unwrap();
    assert!(
        replacement_after_refresh_failure(&jcode_provider_core::AccountScope::Legacy, &source)
            .is_err()
    );
    let pin = auth::account_pins::claude_pin(&label).unwrap();
    auth::claude::remove_account(&label).unwrap();
    assert!(
        replacement_after_refresh_failure(&jcode_provider_core::AccountScope::Pinned(pin), &source)
            .is_err()
    );
}

#[tokio::test]
async fn live_credentials_401_after_own_persisted_refresh_does_not_reuse_rejected_bearer() {
    let _env = TestEnv::new();
    let label = save("work", "first");
    let mut provider = offline_provider();
    provider.set_model("claude-sonnet-4-6").unwrap();
    let rotated = response("rotated");
    auth::claude::update_account_tokens(
        &label,
        &rotated.access_token,
        &rotated.refresh_token,
        rotated.expires_at,
    )
    .unwrap();
    let token = commit_claude_refresh(
        &provider.credentials,
        &jcode_provider_core::AccountScope::Legacy,
        ("first".into(), "first-refresh".into()),
        rotated,
    )
    .await
    .unwrap();
    // Force refresh must reach the coordinator, which this guard stops before HTTP.
    auth::refresh_state::record_permanent_rejection(
        "claude",
        "rotated-refresh",
        "synthetic rejection prevents live OAuth",
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    provider.direct_transport.oauth_api_url = Some(format!(
        "http://{}/v1/messages",
        listener.local_addr().unwrap()
    ));
    let server = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let Ok(accepted) =
                tokio::time::timeout(std::time::Duration::from_secs(2), listener.accept()).await
            else {
                break;
            };
            let (mut stream, _) = accepted.unwrap();
            seen.push(request_bearer(&mut stream).await);
            send_response(
                &mut stream,
                401,
                r#"{"error":{"type":"authentication_error","message":"invalid token"}}"#,
            )
            .await;
        }
        seen
    });
    let request = ApiRequest {
        model: "claude-sonnet-4-6".into(),
        max_tokens: 1,
        system: None,
        messages: vec![ApiMessage {
            role: "user".into(),
            content: vec![ApiContentBlock::Text {
                text: "fixture".into(),
                cache_control: None,
            }],
        }],
        tools: None,
        metadata: None,
        thinking: None,
        output_config: None,
        temperature: None,
        service_tier: None,
        stream: true,
    };
    let (tx, mut rx) = mpsc::channel(100);
    let task = tokio::spawn(run_stream_with_retries(
        provider.client.clone(),
        token,
        true,
        request,
        tx,
        provider.credentials.clone(),
        jcode_provider_core::AccountScope::Legacy,
        "claude-sonnet-4-6".into(),
        provider.oauth_session_id.clone(),
        provider.model.clone(),
        provider.direct_transport.clone(),
        reasoning_request::RetrySettings::from_provider(&provider),
    ));
    let run = async {
        let mut errors = Vec::new();
        while let Some(event) = rx.recv().await {
            if let Err(error) = event {
                errors.push(error.to_string());
            }
        }
        task.await.unwrap();
        let seen = server.await.unwrap();
        assert_eq!(
            seen,
            ["Bearer rotated"],
            "a rejected bearer must not be replayed as a successful forced refresh"
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("Automatic Claude OAuth refresh failed"))
        );
        assert_eq!(
            provider.credentials.read().await.as_ref().unwrap().source,
            ("rotated".into(), "rotated-refresh".into())
        );
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), run)
        .await
        .unwrap();
}

#[path = "oauth_identity_tests.rs"]
mod identity;

#[tokio::test]
async fn window_default_ignores_legacy_override_and_preserves_pinned_windows() {
    for strict in [false, true] {
        use jcode_provider_core::AccountScope;
        let _env = TestEnv::new();
        let first = save("first", "first-token");
        let second = save("second", "second-token");
        auth::claude::set_active_account(&first).unwrap();
        let legacy = offline_provider();
        let follower = offline_provider();
        follower.set_oauth_account(None).unwrap();
        if strict {
            follower
                .set_credential_mode(AnthropicCredentialMode::OAuth)
                .unwrap();
        }
        let pinned = offline_provider();
        pinned.set_oauth_account(Some(&first)).unwrap();
        assert_eq!(
            follower.get_oauth_access_token().await.unwrap().0,
            "first-token"
        );
        auth::claude::set_default_account(&second).unwrap();
        assert!(follower.active_oauth_account_email().is_none());
        assert!(
            follower.serving_oauth_account_label().is_none(),
            "stale source must not identify the new default"
        );
        assert_eq!(
            auth::claude::get_active_account_override(),
            Some(first.clone())
        );
        assert_eq!(
            legacy.get_oauth_access_token().await.unwrap().0,
            "first-token"
        );
        assert_eq!(
            pinned.get_oauth_access_token().await.unwrap().0,
            "first-token"
        );
        assert_eq!(
            follower.get_oauth_access_token().await.unwrap().0,
            "second-token"
        );
        assert_eq!(follower.serving_oauth_account_label(), Some(second.clone()));
        assert_eq!(
            follower.active_oauth_account_email().as_deref(),
            if strict {
                Some("second-token@example.invalid")
            } else {
                None
            }
        );
        assert_eq!(follower.fork().oauth_account_scope(), AccountScope::Default);
        pinned.set_oauth_account(None).unwrap();
        assert_eq!(
            pinned.get_oauth_access_token().await.unwrap().0,
            "second-token"
        );
        auth::claude::remove_account(&first).unwrap();
        // Another process removes the row without clearing this process's override.
        auth::claude::set_active_account_override(Some(first.clone()));
        assert!(legacy.get_oauth_access_token().await.is_err());
        assert_eq!(
            follower.get_oauth_access_token().await.unwrap().0,
            "second-token"
        );
    }
}

#[tokio::test]
async fn window_default_refresh_commit_rechecks_the_stored_default() {
    use jcode_provider_core::AccountScope;
    let _env = TestEnv::new();
    let _mode = EnvGuard::set("JCODE_RUNTIME_PROVIDER", "claude-oauth");
    let first = save("first", "first-token");
    let second = save("second", "second-token");
    auth::claude::set_active_account(&first).unwrap();
    let provider = offline_provider();
    provider.set_oauth_account(None).unwrap();
    provider.get_oauth_access_token().await.unwrap();
    let old = ("first-token".into(), "first-token-refresh".into());
    auth::claude::set_default_account(&second).unwrap();
    assert_eq!(
        commit_claude_refresh(
            &provider.credentials,
            &AccountScope::Default,
            old,
            response("late-first")
        )
        .await
        .unwrap(),
        "second-token"
    );
    assert_eq!(
        provider.get_oauth_access_token().await.unwrap().0,
        "second-token"
    );
    let _key = EnvGuard::set("ANTHROPIC_API_KEY", "fixture-api-key");
    provider
        .set_credential_mode(AnthropicCredentialMode::ApiKey)
        .unwrap();
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("fixture-api-key".into(), false)
    );
    provider
        .set_account_pin(
            jcode_provider_core::AccountProviderKind::Claude,
            Some(auth::account_pins::claude_pin(&first).unwrap()),
        )
        .unwrap();
    assert_eq!(provider.oauth_account_pin().unwrap().label, first);
    assert_eq!(
        provider.request_credential.load(Ordering::Acquire),
        2,
        "an API window's retained OAuth pin must not invalidate its request credential"
    );
    provider.set_oauth_account(None).unwrap();
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("fixture-api-key".into(), false)
    );
    assert_eq!(
        jcode_env::var("JCODE_RUNTIME_PROVIDER").unwrap(),
        "claude-oauth",
        "a window's billing choice must not become another window's startup preference"
    );
}

#[test]
fn session_constructor_uses_stored_default_quota_instead_of_legacy_override() {
    let _env = TestEnv::new();
    let _model = EnvGuard::remove("JCODE_ANTHROPIC_MODEL");
    let _mode = EnvGuard::set("JCODE_RUNTIME_PROVIDER", "claude-oauth");
    let _base = EnvGuard::remove("JCODE_ANTHROPIC_API_BASE");
    let first = save("first", "constructor-first");
    let second = save("second", "constructor-second");
    let mut headers = reqwest::header::HeaderMap::new();
    for window in ["5h", "7d"] {
        headers.insert(
            reqwest::header::HeaderName::from_bytes(
                format!("anthropic-ratelimit-unified-{window}-utilization").as_bytes(),
            )
            .unwrap(),
            "1".parse().unwrap(),
        );
        headers.insert(
            reqwest::header::HeaderName::from_bytes(
                format!("anthropic-ratelimit-unified-{window}-reset").as_bytes(),
            )
            .unwrap(),
            (chrono::Utc::now() + chrono::Duration::days(1))
                .timestamp()
                .to_string()
                .parse()
                .unwrap(),
        );
    }
    jcode_base::usage::record_anthropic_response_limits(
        "constructor-first",
        Some(&first),
        &headers,
    );
    auth::claude::set_active_account(&first).unwrap();
    auth::claude::set_default_account(&second).unwrap();
    let ready = std::thread::spawn(AnthropicProvider::new_for_session)
        .join()
        .unwrap();
    assert_eq!(ready.model(), DEFAULT_MODEL);
    assert_eq!(
        ready.oauth_account_scope(),
        jcode_provider_core::AccountScope::Default
    );
    auth::claude::set_active_account(&second).unwrap();
    auth::claude::set_default_account(&first).unwrap();
    let spent = std::thread::spawn(AnthropicProvider::new_for_session)
        .join()
        .unwrap();
    assert_eq!(spent.model(), "claude-sonnet-4-6");
    let _mode = EnvGuard::set("JCODE_RUNTIME_PROVIDER", "anthropic-api");
    assert_eq!(
        std::thread::spawn(AnthropicProvider::new_for_session)
            .join()
            .unwrap()
            .model(),
        DEFAULT_MODEL
    );
}

#[tokio::test]
async fn restored_retained_pin_keeps_api_billing_and_rejects_reused_label_on_oauth() {
    let _env = TestEnv::new();
    let _key = EnvGuard::set("ANTHROPIC_API_KEY", "fixture-retained-api");
    let label = save("retained", "original-retained");
    let pin = auth::account_pins::claude_pin(&label).unwrap();
    let provider = offline_provider();
    provider.set_oauth_account(None).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::ApiKey)
        .unwrap();
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("fixture-retained-api".into(), false)
    );
    auth::claude::remove_account(&label).unwrap();
    let mut replacement = account(&label, "reused-retained");
    replacement.email = Some("original-retained@example.invalid".into());
    auth::claude::upsert_account(replacement).unwrap();
    provider
        .restore_account_pin(jcode_provider_core::AccountProviderKind::Claude, &pin)
        .unwrap();
    assert_eq!(provider.oauth_account_pin(), Some(pin.clone()));
    assert_eq!(provider.fork().oauth_account_pin(), Some(pin));
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("fixture-retained-api".into(), false)
    );
    assert!(
        provider
            .set_credential_mode(AnthropicCredentialMode::OAuth)
            .is_err()
    );
    assert_eq!(
        provider.credential_mode_snapshot(),
        AnthropicCredentialMode::ApiKey
    );
    provider.set_oauth_account(Some(&label)).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    assert_eq!(
        provider.get_oauth_access_token().await.unwrap().0,
        "reused-retained"
    );
}

#[tokio::test]
async fn default_external_refresh_joins_its_saved_grant_instead_of_another_default() {
    let env = TestEnv::new();
    let default = save("default", "unrelated-default");
    let mut rotated = account("external", "external-login");
    rotated.refresh = "external-rotated-refresh".into();
    let external = auth::claude::upsert_account(rotated).unwrap();
    auth::claude::set_active_account(&default).unwrap();
    let path = env.sandbox.root().join("claude-config/.credentials.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::json!({"claudeAiOauth": {
            "accessToken": "external-login", "refreshToken": "external-login-refresh",
            "expiresAt": chrono::Utc::now().timestamp_millis() + 120_000,
            "scopes": ["user:inference"]
        }})
        .to_string(),
    )
    .unwrap();
    jcode_base::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    let provider = offline_provider();
    provider.set_oauth_account(None).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    assert_eq!(
        provider
            .get_oauth_access_token_with_refresh(|_, _| async {
                anyhow::bail!("fixture must not contact a provider")
            })
            .await
            .unwrap()
            .0,
        "external-login"
    );
    assert_eq!(
        provider
            .credentials
            .read()
            .await
            .as_ref()
            .unwrap()
            .refresh_token,
        "external-rotated-refresh"
    );
    assert_eq!(
        auth::claude::default_account_label().unwrap(),
        Some(default)
    );
    assert_eq!(
        provider.serving_oauth_account_label(),
        Some(external.clone())
    );
    assert!(provider.oauth_account_pin().is_none());
    assert_ne!(auth::claude::active_account_label(), Some(external));
}

#[tokio::test]
async fn default_serving_identity_follows_a_rotated_external_grant_only_while_source_matches() {
    let env = TestEnv::new();
    let default = save("default", "source-proof-default");
    let path = env.sandbox.root().join("claude-config/.credentials.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::json!({"claudeAiOauth": {
        "accessToken": "source-proof-external", "refreshToken": "source-proof-external-refresh",
        "expiresAt": chrono::Utc::now().timestamp_millis()+3_600_000, "scopes": ["user:inference"]
    }}).to_string()).unwrap();
    jcode_base::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    let provider = offline_provider();
    provider.set_oauth_account(None).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    assert_eq!(
        provider
            .get_oauth_access_token_with_refresh(|_, _| async {
                anyhow::bail!("fixture must not contact a provider")
            })
            .await
            .unwrap()
            .0,
        "source-proof-external"
    );
    let rotated = save("rotated", "source-proof-rotated");
    commit_claude_refresh(
        &provider.credentials,
        &jcode_provider_core::AccountScope::Default,
        (
            "source-proof-external".into(),
            "source-proof-external-refresh".into(),
        ),
        response("source-proof-rotated"),
    )
    .await
    .unwrap();
    assert_eq!(provider.serving_oauth_account_label(), Some(rotated));
    assert_eq!(
        provider
            .get_oauth_access_token_with_refresh(|_, _| async {
                anyhow::bail!("fixture must not contact a provider")
            })
            .await
            .unwrap()
            .0,
        "source-proof-rotated"
    );
    assert!(provider.oauth_account_pin().is_none());
    jcode_base::config::Config::revoke_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    assert!(provider.serving_oauth_account_label().is_none());
    assert_eq!(
        provider
            .get_oauth_access_token_with_refresh(|_, _| async {
                anyhow::bail!("fixture must not contact a provider")
            })
            .await
            .unwrap()
            .0,
        "source-proof-default"
    );
    assert_eq!(provider.serving_oauth_account_label(), Some(default));
}
