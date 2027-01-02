use super::*;

struct SourceFixture {
    sandbox: auth::test_sandbox::AuthTestSandbox,
    env: [(&'static str, Option<std::ffi::OsString>); 3],
    file: std::path::PathBuf,
    original: auth::claude::ClaudeCredentials,
}

impl SourceFixture {
    fn new() -> Self {
        let sandbox = auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let env = [
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES",
        ]
        .map(|key| (key, jcode_env::var_os(key)));
        for (key, _) in &env {
            crate::env::remove_var(key);
        }
        let config = sandbox.root().join("claude");
        crate::env::set_var("CLAUDE_CONFIG_DIR", &config);
        std::fs::create_dir_all(&config).unwrap();
        let file = config.join(".credentials.json");
        let id = uuid::Uuid::new_v4();
        std::fs::write(
            &file,
            serde_json::json!({"claudeAiOauth": {
                "accessToken": format!("usage-original-{id}"),
                "refreshToken": format!("usage-refresh-{id}"),
                "expiresAt": 1,
                "scopes": ["user:inference"]
            }})
            .to_string(),
        )
        .unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &file,
        )
        .unwrap();
        // A usage cache miss must fail before HTTP, including in a broken implementation.
        std::fs::write(sandbox.root().join("anthropic_usage_locks"), b"no probes").unwrap();
        let original = auth::claude::load_credentials().unwrap();
        Self {
            sandbox,
            env,
            file,
            original,
        }
    }

    async fn rotate_and_cache(&self) -> auth::oauth::OAuthTokens {
        let tokens = auth::oauth::refresh_claude_tokens_with_request(
            &self.original.refresh_token,
            |refresh| async move {
                assert_eq!(refresh, self.original.refresh_token);
                Ok(auth::oauth::OAuthTokens {
                    access_token: format!("{}-successor", self.original.access_token),
                    refresh_token: format!("{}-successor", refresh),
                    expires_at: i64::MAX,
                    id_token: None,
                    scopes: vec!["user:inference".into()],
                })
            },
        )
        .await
        .unwrap();
        for refresh in [&self.original.refresh_token, &tokens.refresh_token] {
            auth::refresh_state::record_permanent_rejection(
                "claude",
                refresh,
                "test guard forbids another OAuth exchange",
            )
            .unwrap();
        }
        let old_key = anthropic_usage_cache_key(&self.original.access_token, Some("default"));
        let key = anthropic_usage_cache_key(&tokens.access_token, Some("default"));
        assert_ne!(old_key, key);
        assert!(cached_or_shared_anthropic_usage(&old_key).is_none());
        store_anthropic_usage(
            key,
            UsageData {
                five_hour: 0.37,
                fetched_at: Some(Instant::now()),
                ..Default::default()
            },
        );
        assert!(disk_cache::lock_probe("unexpected-key").await.is_err());
        tokens
    }

    fn add_unrelated_default(&self) {
        auth::claude::upsert_account(auth::claude::AnthropicAccount {
            record_id: None,
            label: "unrelated-default".into(),
            access: "unrelated-usage-access".into(),
            refresh: "unrelated-usage-refresh".into(),
            expires: i64::MAX,
            email: None,
            subscription_type: None,
            scopes: Vec::new(),
        })
        .unwrap();
    }
}

impl Drop for SourceFixture {
    fn drop(&mut self) {
        for (key, value) in &self.env {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

#[tokio::test]
async fn queued_default_usage_follows_its_captured_external_successor() {
    for unrelated in [false, true] {
        let fixture = SourceFixture::new();
        let foreign = std::fs::read(&fixture.file).unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        assert_eq!(enqueue_anthropic_usage_tasks(&mut tasks), 1);
        // This current-thread task is queued until the other worker has published R1.
        let tokens = fixture.rotate_and_cache().await;
        if unrelated {
            fixture.add_unrelated_default();
        }
        let auth_file = fixture.sandbox.root().join("auth.json");
        let auth_before = std::fs::read(&auth_file).ok();
        let report = tasks.join_next().await.unwrap().unwrap().unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
        assert!(
            report
                .limits
                .iter()
                .any(|limit| limit.usage_percent == 37.0)
        );
        assert!(tasks.join_next().await.is_none());
        assert_eq!(std::fs::read(&fixture.file).unwrap(), foreign);
        assert_eq!(std::fs::read(auth_file).ok(), auth_before);
        assert_eq!(
            auth::claude::load_credentials().unwrap().access_token,
            tokens.access_token
        );
    }
}

#[tokio::test]
async fn queued_default_usage_revalidates_its_original_source_before_cached_successor() {
    for change in ["approval", "member"] {
        let fixture = SourceFixture::new();
        let mut tasks = tokio::task::JoinSet::new();
        assert_eq!(enqueue_anthropic_usage_tasks(&mut tasks), 1);
        fixture.rotate_and_cache().await;
        fixture.add_unrelated_default();
        if change == "approval" {
            crate::config::Config::revoke_external_auth_source_for_path(
                auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &fixture.file,
            )
            .unwrap();
        } else {
            let original = std::fs::read_to_string(&fixture.file).unwrap();
            std::fs::write(
                &fixture.file,
                original.replace("usage-original-", "replacement-"),
            )
            .unwrap();
        }
        let before = std::fs::read(fixture.sandbox.root().join("auth.json")).unwrap();
        let report = tasks.join_next().await.unwrap().unwrap().unwrap();
        assert!(
            report.error.is_some(),
            "changed original source reused cached grant"
        );
        assert!(report.limits.is_empty());
        assert_eq!(
            std::fs::read(fixture.sandbox.root().join("auth.json")).unwrap(),
            before
        );
    }
}
