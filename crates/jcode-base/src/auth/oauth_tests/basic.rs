use super::*;
use anyhow::{Result, anyhow};

#[test]
fn claude_profile_live_organization_schema_detects_max_subscription_tiers() {
    for (kind, rate, expected) in [
        ("claude_max", "default_claude_max_20x", Some("max_20x")),
        ("claude_max", "default_claude_max_5x", Some("max_5x")),
        ("claude_max", "future_rate", Some("max")),
        ("claude_pro", "default_claude_pro", Some("pro")),
        ("claude_free", "default", Some("free")),
        ("claude_team", "default_claude_max_20x", Some("team")),
        ("claude_business", "default", Some("business")),
        (" Claude_Enterprise ", "default", Some("enterprise")),
        ("claude_edu", "default", Some("edu")),
        ("claude_education", "default", Some("edu")),
        ("future_org", "default_claude_max_20x", None),
    ] {
        let profile: ClaudeProfileResponse = serde_json::from_value(serde_json::json!({
            "account": {},
            "organization": {"organization_type": kind, "rate_limit_tier": rate,
                "billing_type": "stripe_subscription", "has_extra_usage_enabled": false}
        }))
        .unwrap();
        assert_eq!(profile.subscription_type().as_deref(), expected);
    }
}

#[test]
fn claude_profile_organization_defaults_after_free_unless_overridden() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new()?;
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let mut pool = crate::auth::account_pool::AccountPool::default();
    for (label, kind) in [("claude-1", "claude_team"), ("claude-2", "claude_free")] {
        let profile: ClaudeProfileResponse = serde_json::from_value(serde_json::json!({
            "organization": {"organization_type": kind}
        }))?;
        let label = claude_auth::upsert_account(claude_auth::AnthropicAccount {
            label: label.into(),
            access: format!("synthetic-{label}"),
            refresh: String::new(),
            expires: 0,
            email: None,
            subscription_type: profile.subscription_type(),
            scopes: vec![],
        })?;
        pool.members.push(format!("claude:{label}"));
    }
    let (work, free) = ("claude:claude-1", "claude:claude-2");
    assert_eq!(pool.ordered_members(), [free, work]);
    pool.set_priority(work, 0);
    assert_eq!(pool.ordered_members(), [work, free]);
    pool.clear_priority(work);
    assert_eq!(pool.ordered_members(), [free, work]);
    Ok(())
}

#[test]
fn pkce_verifier_and_challenge_are_different() {
    let (verifier, challenge) = generate_pkce();
    assert_ne!(verifier, challenge);
    assert_eq!(verifier.len(), 64);
    assert!(!challenge.is_empty());
}

#[test]
fn pkce_challenge_is_base64url() {
    let (_, challenge) = generate_pkce();
    assert!(!challenge.contains('+'));
    assert!(!challenge.contains('/'));
    assert!(!challenge.contains('='));
}

#[test]
fn pkce_challenge_is_sha256_of_verifier() {
    let (verifier, challenge) = generate_pkce();
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let hash = hasher.finalize();
    let expected = URL_SAFE_NO_PAD.encode(hash);
    assert_eq!(challenge, expected);
}

#[test]
fn pkce_generates_unique_values() {
    let (v1, c1) = generate_pkce();
    let (v2, c2) = generate_pkce();
    assert_ne!(v1, v2);
    assert_ne!(c1, c2);
}

#[test]
fn state_is_random_hex() {
    let state = generate_state();
    assert_eq!(state.len(), 32);
    assert!(state.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn state_generates_unique_values() {
    let s1 = generate_state();
    let s2 = generate_state();
    assert_ne!(s1, s2);
}

#[test]
fn oauth_tokens_serialization_roundtrip() -> Result<()> {
    let tokens = OAuthTokens {
        access_token: "at_abc".to_string(),
        refresh_token: "rt_def".to_string(),
        expires_at: 1234567890,
        id_token: Some("idt_ghi".to_string()),
        scopes: Vec::new(),
    };
    let json = serde_json::to_string(&tokens)?;
    let parsed: OAuthTokens = serde_json::from_str(&json)?;
    assert_eq!(parsed.access_token, "at_abc");
    assert_eq!(parsed.refresh_token, "rt_def");
    assert_eq!(parsed.expires_at, 1234567890);
    assert_eq!(parsed.id_token, Some("idt_ghi".to_string()));
    Ok(())
}

#[test]
fn oauth_tokens_without_id_token() -> Result<()> {
    let tokens = OAuthTokens {
        access_token: "at".to_string(),
        refresh_token: "rt".to_string(),
        expires_at: 0,
        id_token: None,
        scopes: Vec::new(),
    };
    let json = serde_json::to_string(&tokens)?;
    assert!(!json.contains("id_token"));
    let parsed: OAuthTokens = serde_json::from_str(&json)?;
    assert!(parsed.id_token.is_none());
    Ok(())
}

#[test]
fn save_openai_tokens_uses_jcode_home_sandbox() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().map_err(|e| anyhow!(e))?;
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());

    let tokens = OAuthTokens {
        access_token: "at_sandbox".to_string(),
        refresh_token: "rt_sandbox".to_string(),
        expires_at: 1234567890,
        id_token: Some("id_sandbox".to_string()),
        scopes: Vec::new(),
    };

    save_openai_tokens(&tokens)?;

    let auth_path = temp.path().join("openai-auth.json");
    assert!(auth_path.exists(), "expected {}", auth_path.display());

    let creds = crate::auth::codex::load_credentials()?;
    assert_eq!(creds.access_token, "at_sandbox");
    assert_eq!(creds.refresh_token, "rt_sandbox");
    assert_eq!(creds.id_token.as_deref(), Some("id_sandbox"));
    assert_eq!(creds.expires_at, Some(1234567890));
    Ok(())
}

#[test]
fn save_claude_tokens_preserves_existing_account_metadata() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().map_err(|e| anyhow!(e))?;
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());

    let assigned = crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
        label: "claude-1".to_string(),
        access: "old_access".to_string(),
        refresh: "old_refresh".to_string(),
        expires: 1,
        email: Some("user@example.com".to_string()),
        subscription_type: Some("pro".to_string()),
        scopes: vec!["user:inference".to_string()],
    })?;

    let mut renamed = crate::auth::claude::load_auth_file()?;
    renamed
        .anthropic_accounts
        .iter_mut()
        .find(|account| account.label == assigned)
        .unwrap()
        .label = "claude-otter".into();
    renamed.active_anthropic_account = Some("claude-otter".into());
    crate::auth::claude::save_auth_file(&renamed)?;

    let refreshed = OAuthTokens {
        access_token: "new_access".to_string(),
        refresh_token: "new_refresh".to_string(),
        expires_at: 2,
        id_token: None,
        scopes: Vec::new(),
    };
    save_claude_tokens_for_account(&refreshed, "claude-otter")?;

    let account = crate::auth::claude::list_accounts()?
        .into_iter()
        .find(|account| account.label == "claude-otter")
        .expect("claude account should exist");
    assert_eq!(account.access, "new_access");
    assert_eq!(account.refresh, "new_refresh");
    assert_eq!(account.email.as_deref(), Some("user@example.com"));
    assert_eq!(account.subscription_type.as_deref(), Some("pro"));
    assert_eq!(account.scopes, vec!["user:inference".to_string()]);
    Ok(())
}

#[test]
fn save_claude_tokens_updates_fox_without_touching_otter() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().map_err(|e| anyhow!(e))?;
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    // New logins get numbered storage keys, independent of the account's email.
    let (otter_label, fox_label) = ("claude-1", "claude-2");
    for (label, email) in [
        (otter_label, "otter@example.invalid"),
        (fox_label, "fox@example.invalid"),
    ] {
        let assigned =
            crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
                label: label.to_string(),
                access: format!("synthetic-old-access-{label}"),
                refresh: format!("synthetic-old-refresh-{label}"),
                expires: 1,
                email: Some(email.to_string()),
                subscription_type: Some("pro".to_string()),
                scopes: vec!["user:inference".to_string()],
            })?;
        let mut renamed = crate::auth::claude::load_auth_file()?;
        renamed
            .anthropic_accounts
            .iter_mut()
            .find(|account| account.label == assigned)
            .unwrap()
            .label = label.into();
        if renamed.active_anthropic_account.as_deref() == Some(&assigned) {
            renamed.active_anthropic_account = Some(label.into());
        }
        crate::auth::claude::save_auth_file(&renamed)?;
        let stored = crate::auth::claude::load_auth_file()?;
        let renamed = stored
            .anthropic_accounts
            .iter()
            .find(|account| account.access == format!("synthetic-old-access-{label}"))
            .unwrap();
        assert_eq!(renamed.label, label);
    }
    let mut initial = crate::auth::claude::load_auth_file()?;
    initial.active_anthropic_account = Some(fox_label.to_string());
    crate::auth::claude::save_auth_file(&initial)?;
    assert_eq!(initial.anthropic_accounts[0].label, otter_label);
    let otter_before = serde_json::to_value(&initial.anthropic_accounts[0])?;
    let refreshed = OAuthTokens {
        access_token: "synthetic-new-fox-access".to_string(),
        refresh_token: "synthetic-new-fox-refresh".to_string(),
        expires_at: 2,
        id_token: None,
        scopes: Vec::new(),
    };
    save_claude_tokens_for_account(&refreshed, fox_label)?;
    let saved = crate::auth::claude::load_auth_file()?;
    assert_eq!(saved.anthropic_accounts.len(), 2);
    assert_eq!(saved.active_anthropic_account.as_deref(), Some(fox_label));
    assert_eq!(
        serde_json::to_value(&saved.anthropic_accounts[0])?,
        otter_before
    );
    let fox = &saved.anthropic_accounts[1];
    assert_eq!(fox.label, fox_label);
    assert_eq!(fox.access, refreshed.access_token);
    assert_eq!(fox.refresh, refreshed.refresh_token);
    assert_eq!(fox.expires, refreshed.expires_at);
    assert_eq!(fox.email.as_deref(), Some("fox@example.invalid"));
    assert_eq!(fox.subscription_type.as_deref(), Some("pro"));
    assert_eq!(fox.scopes, vec!["user:inference".to_string()]);
    Ok(())
}

#[test]
fn claude_oauth_constants() {
    assert!(!claude::CLIENT_ID.is_empty());
    assert_eq!(
        claude::AUTHORIZE_URL,
        "https://claude.com/cai/oauth/authorize"
    );
    assert_eq!(
        claude::CONSOLE_AUTHORIZE_URL,
        "https://platform.claude.com/oauth/authorize"
    );
    assert_eq!(
        claude::TOKEN_URL,
        "https://platform.claude.com/v1/oauth/token"
    );
    assert!(claude::PROFILE_URL.starts_with("https://"));
    assert_eq!(
        claude::REDIRECT_URI,
        "https://platform.claude.com/oauth/code/callback"
    );
    assert!(claude::SCOPES.contains("user:inference"));
    assert!(claude::SCOPES.contains("user:sessions:claude_code"));
    assert!(claude::REFRESH_SCOPES.contains("user:file_upload"));
}

#[tokio::test]
async fn fetch_claude_profile_email_reads_account_email() -> Result<()> {
    let body = serde_json::json!({
        "account": {
            "email": "user@example.com"
        }
    })
    .to_string();
    let (port, _handle) = mock_token_server(200, &body).await;

    let url = format!("http://127.0.0.1:{}/api/oauth/profile", port);
    let email = fetch_claude_profile_at_url("token", &url).await?;

    assert_eq!(email.account.email, Some("user@example.com".to_string()));
    Ok(())
}

#[tokio::test]
async fn fetch_claude_profile_email_handles_missing_email() -> Result<()> {
    let body = serde_json::json!({
        "account": {}
    })
    .to_string();
    let (port, _handle) = mock_token_server(200, &body).await;

    let url = format!("http://127.0.0.1:{}/api/oauth/profile", port);
    let email = fetch_claude_profile_at_url("token", &url).await?;

    assert!(email.account.email.is_none());
    assert!(email.subscription_type().is_none());
    Ok(())
}

#[tokio::test]
async fn claude_profile_subscription_metadata_merges_without_clobbering_tokens() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new()?;
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let label = claude_auth::upsert_account(claude_auth::AnthropicAccount {
        label: "profile-test".into(),
        access: "old_access".into(),
        refresh: "old_refresh".into(),
        expires: 1,
        email: Some("old@example.com".into()),
        subscription_type: Some("pro".into()),
        scopes: vec!["user:profile".into()],
    })?;

    let body = serde_json::json!({
        "account": {"email": "new@example.com"},
        "organization": {"subscription_type": "max", "organization_type": "claude_team",
            "rate_limit_tier": "default_claude_max_5x"}
    })
    .to_string();
    let (port, _handle) = mock_token_server(200, &body).await;
    let profile = fetch_claude_profile_at_url(
        "old_access",
        &format!("http://127.0.0.1:{port}/api/oauth/profile"),
    )
    .await?;
    assert_eq!(profile.subscription_type().as_deref(), Some("max"));
    // A refresh completed while the profile request was in flight.
    claude_auth::update_account_tokens(&label, "new_access", "new_refresh", 2)?;
    let subscription_type = profile.subscription_type();
    claude_auth::update_account_profile_metadata(&label, profile.account.email, subscription_type)?;

    for organization in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!({"subscription_type": null}),
        serde_json::json!({"subscription_type": "  "}),
        serde_json::json!({"subscription_type": 42}),
        serde_json::json!({"subscription_type": {"unexpected": true}}),
    ] {
        let profile: ClaudeProfileResponse = serde_json::from_value(serde_json::json!({
            "account": {}, "organization": organization
        }))?;
        assert!(profile.subscription_type().is_none());
        let subscription_type = profile.subscription_type();
        claude_auth::update_account_profile_metadata(
            &label,
            profile.account.email,
            subscription_type,
        )?;
    }
    let account = claude_auth::list_accounts()?
        .into_iter()
        .find(|account| account.label == label)
        .unwrap();
    assert_eq!(account.email.as_deref(), Some("new@example.com"));
    assert_eq!(account.subscription_type.as_deref(), Some("max"));
    assert_eq!(account.access, "new_access");
    assert_eq!(account.refresh, "new_refresh");
    assert_eq!(account.expires, 2);
    assert_eq!(account.scopes, vec!["user:profile"]);
    Ok(())
}

#[test]
fn claude_profile_prefetch_throttles_per_home_and_label() {
    let mut attempts = ClaudeProfilePrefetchAttempts::new();
    let home = std::path::Path::new("/auth/home-one");
    let other_home = std::path::Path::new("/auth/home-two");
    let now = std::time::Instant::now();
    assert!(reserve_claude_profile_prefetch(
        &mut attempts,
        home,
        "claude-otter",
        now
    ));
    assert!(!reserve_claude_profile_prefetch(
        &mut attempts,
        home,
        "claude-otter",
        now
    ));
    assert!(reserve_claude_profile_prefetch(
        &mut attempts,
        home,
        "claude-fox",
        now
    ));
    assert!(reserve_claude_profile_prefetch(
        &mut attempts,
        other_home,
        "claude-otter",
        now
    ));
    assert!(!reserve_claude_profile_prefetch(
        &mut attempts,
        home,
        "claude-otter",
        now + CLAUDE_PROFILE_PREFETCH_INTERVAL - Duration::from_secs(1)
    ));
    assert!(reserve_claude_profile_prefetch(
        &mut attempts,
        home,
        "claude-otter",
        now + CLAUDE_PROFILE_PREFETCH_INTERVAL
    ));
    assert_eq!(attempts.len(), 1, "expired homes and labels are pruned");
}

#[test]
fn claude_profile_prefetch_without_runtime_is_safe() {
    prefetch_missing_claude_subscription_metadata();
}

#[tokio::test]
async fn fetch_claude_profile_email_propagates_http_error() -> Result<()> {
    let body = serde_json::json!({
        "error": "bad_token"
    })
    .to_string();
    let (port, _handle) = mock_token_server(401, &body).await;

    let url = format!("http://127.0.0.1:{}/api/oauth/profile", port);
    let err = fetch_claude_profile_at_url("token", &url)
        .await
        .expect_err("Profile fetch should fail")
        .to_string();

    assert!(err.contains("Profile fetch failed"));
    Ok(())
}

#[test]
fn openai_oauth_constants() {
    assert!(!openai::CLIENT_ID.is_empty());
    assert!(openai::AUTHORIZE_URL.starts_with("https://"));
    assert!(openai::TOKEN_URL.starts_with("https://"));
    assert!(openai::redirect_uri(openai::DEFAULT_PORT).starts_with("http"));
    assert!(!openai::SCOPES.is_empty());
}

#[tokio::test]
async fn wait_for_callback_async_parses_code() -> Result<()> {
    let state = "test_state_abc";
    let listener = bind_callback_listener(0)?;
    let port = listener.local_addr().map_err(|e| anyhow!(e))?.port();

    let state_clone = state.to_string();
    let handle =
        tokio::spawn(
            async move { wait_for_callback_async_on_listener(listener, &state_clone).await },
        );

    let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    use tokio::io::AsyncWriteExt;
    stream
        .write_all(
            format!(
                "GET /callback?code=test_code_123&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
                state
            )
            .as_bytes(),
        )
        .await
        .map_err(|e| anyhow!(e))?;

    let result = handle.await.map_err(|e| anyhow!(e))?;
    assert!(result.is_ok());
    assert_eq!(result?, "test_code_123");
    Ok(())
}

#[tokio::test]
async fn wait_for_callback_async_on_prebound_listener_parses_code() -> Result<()> {
    let state = "test_state_prebound";
    let listener = bind_callback_listener(0)?;
    let port = listener.local_addr().map_err(|e| anyhow!(e))?.port();

    let state_clone = state.to_string();
    let handle =
        tokio::spawn(
            async move { wait_for_callback_async_on_listener(listener, &state_clone).await },
        );

    let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    use tokio::io::AsyncWriteExt;
    stream
        .write_all(
            format!(
                "GET /callback?code=prebound_code&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
                state
            )
            .as_bytes(),
        )
        .await
        .map_err(|e| anyhow!(e))?;

    let result = handle.await.map_err(|e| anyhow!(e))?;
    assert!(result.is_ok());
    assert_eq!(result?, "prebound_code");
    Ok(())
}

#[tokio::test]
async fn wait_for_callback_async_ignores_wrong_state_until_valid_callback() -> Result<()> {
    let listener = bind_callback_listener(0)?;
    let port = listener.local_addr().map_err(|e| anyhow!(e))?.port();

    let handle = tokio::spawn(async move {
        wait_for_callback_async_on_listener(listener, "expected_state").await
    });

    let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    use tokio::io::AsyncWriteExt;
    stream
        .write_all(
            b"GET /callback?code=code123&state=wrong_state HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await
        .map_err(|e| anyhow!(e))?;
    drop(stream);

    let mut valid_stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    valid_stream
        .write_all(
            b"GET /callback?code=code123&state=expected_state HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await
        .map_err(|e| anyhow!(e))?;

    let result = handle.await.map_err(|e| anyhow!(e))?;
    assert!(result.is_ok());
    assert_eq!(result?, "code123");
    Ok(())
}

#[tokio::test]
async fn wait_for_callback_async_ignores_missing_code_until_valid_callback() -> Result<()> {
    let listener = bind_callback_listener(0)?;
    let port = listener.local_addr().map_err(|e| anyhow!(e))?.port();

    let handle =
        tokio::spawn(
            async move { wait_for_callback_async_on_listener(listener, "state123").await },
        );

    let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    use tokio::io::AsyncWriteExt;
    stream
        .write_all(b"GET /callback?state=state123 HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .map_err(|e| anyhow!(e))?;
    drop(stream);

    let mut valid_stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    valid_stream
        .write_all(
            b"GET /callback?code=valid_code&state=state123 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await
        .map_err(|e| anyhow!(e))?;

    let result = handle.await.map_err(|e| anyhow!(e))?;
    assert!(result.is_ok());
    assert_eq!(result?, "valid_code");
    Ok(())
}

#[tokio::test]
async fn wait_for_callback_async_surfaces_provider_error() -> Result<()> {
    let listener = bind_callback_listener(0)?;
    let port = listener.local_addr().map_err(|e| anyhow!(e))?.port();

    let handle = tokio::spawn(async move {
        wait_for_callback_async_on_listener(listener, "expected_state").await
    });

    let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", port))
        .await
        .map_err(|e| anyhow!(e))?;
    use tokio::io::AsyncWriteExt;
    stream
            .write_all(
                b"GET /callback?error=access_denied&state=expected_state HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .await
            .map_err(|e| anyhow!(e))?;

    let result = handle.await.map_err(|e| anyhow!(e))?;
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("OAuth provider returned error")
    );
    Ok(())
}
