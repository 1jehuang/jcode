use super::*;

struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl Drop for Restore {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => jcode_base::env::set_var(key, value),
                None => jcode_base::env::remove_var(key),
            }
        }
    }
}

#[test]
fn shared_grant_native_default_joins_the_matching_sibling_not_the_active_login() {
    let _lock = jcode_base::storage::lock_test_env();
    let sandbox = AccountSandbox::new();
    let _restore = Restore(
        [
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES",
        ]
        .into_iter()
        .map(|key| (key, jcode_env::var_os(key)))
        .collect(),
    );
    let config_dir = sandbox._home.path().join("approved-external");
    std::fs::create_dir_all(&config_dir).unwrap();
    jcode_base::env::set_var("CLAUDE_CONFIG_DIR", &config_dir);
    jcode_base::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
    jcode_base::env::remove_var("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
    let external = config_dir.join(".credentials.json");
    std::fs::write(
        &external,
        serde_json::json!({"claudeAiOauth": {
            "accessToken":"shared-native-access", "refreshToken":"shared-native-old-refresh",
            "expiresAt":chrono::Utc::now().timestamp_millis()+120_000,
            "scopes":["user:inference"]
        }})
        .to_string(),
    )
    .unwrap();
    jcode_base::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &external,
    )
    .unwrap();
    let unrelated = save_account("work", "unrelated-access", "unrelated-refresh");
    let sibling = save_account(
        "sibling",
        "shared-native-access",
        "shared-native-successor-refresh",
    );
    auth::claude::set_active_account(&unrelated).unwrap();
    let mut auth = auth::claude::load_auth_file().unwrap();
    auth.anthropic_accounts
        .iter_mut()
        .find(|a| a.label == sibling)
        .unwrap()
        .expires = 1;
    auth::claude::save_auth_file(&auth).unwrap();
    let before =
        std::fs::read(jcode_base::storage::jcode_dir().unwrap().join("auth.json")).unwrap();
    let foreign = std::fs::read(&external).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let provider = AnthropicProvider::new();
        assert_eq!(provider.oauth_refresh_label(), None);
        let token = provider.get_oauth_access_token_with_refresh(|token, source| async move {
            assert!(matches!(source, auth::claude::ClaudeRefreshSource::External(_)));
            assert_eq!(token, "shared-native-successor-refresh",
                "the approved bearer must join its saved sibling's newer refresh, not its spent original or the active login");
            Ok(oauth::OAuthTokens {access_token:"verified-successor-access".into(),
                refresh_token:"verified-successor-refresh".into(),
                expires_at:chrono::Utc::now().timestamp_millis()+3_600_000,
                id_token:None,scopes:vec!["user:inference".into()]})
        }).await.unwrap();
        assert_eq!(token.0, "verified-successor-access");
    });
    assert_eq!(
        std::fs::read(jcode_base::storage::jcode_dir().unwrap().join("auth.json")).unwrap(),
        before
    );
    assert_eq!(std::fs::read(&external).unwrap(), foreign);
}

#[test]
fn access_alias_canonical_admission_and_native_reload_reuse_the_fresh_saved_grant() {
    let _lock = jcode_base::storage::lock_test_env();
    let sandbox = AccountSandbox::new();
    let _restore = Restore(
        [
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES",
        ]
        .into_iter()
        .map(|key| (key, jcode_env::var_os(key)))
        .collect(),
    );
    let config_dir = sandbox._home.path().join("approved-external");
    std::fs::create_dir_all(&config_dir).unwrap();
    jcode_base::env::set_var("CLAUDE_CONFIG_DIR", &config_dir);
    jcode_base::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
    jcode_base::env::remove_var("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
    let external = config_dir.join(".credentials.json");
    std::fs::write(
        &external,
        serde_json::json!({"claudeAiOauth": {
        "accessToken":"alias-native-access", "refreshToken":"alias-native-original-refresh",
        "expiresAt":1,"scopes":["user:inference"] }})
        .to_string(),
    )
    .unwrap();
    jcode_base::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &external,
    )
    .unwrap();
    let unrelated = save_account("work", "unrelated-access", "unrelated-refresh");
    let sibling = save_account(
        "sibling",
        "alias-native-access",
        "alias-native-saved-refresh",
    );
    auth::claude::set_active_account(&unrelated).unwrap();
    let foreign = std::fs::read(&external).unwrap();
    let default =
        serde_json::to_value(&auth::claude::load_auth_file().unwrap().anthropic_accounts[0])
            .unwrap();
    let path = jcode_base::storage::jcode_dir().unwrap().join("auth.json");
    let before = std::fs::read(&path).unwrap();
    let (_, source) = auth::claude::load_credentials_with_source().unwrap();
    assert!(matches!(
        source,
        auth::claude::ClaudeRefreshSource::External(_)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // The real coordinator reuses fresh R1 before any endpoint request.
        let tokens =
            oauth::refresh_claude_tokens_from_source("alias-native-original-refresh", &source)
                .await
                .unwrap();
        assert_eq!(tokens.refresh_token, "alias-native-saved-refresh");
        let provider = AnthropicProvider::new();
        assert_eq!(provider.oauth_refresh_label(), None);
        assert_eq!(
            provider.get_oauth_access_token().await.unwrap().0,
            "alias-native-access"
        );
        let pinned = AnthropicProvider::new();
        pinned.set_oauth_account(Some(&sibling)).unwrap();
        assert_eq!(
            pinned.get_oauth_access_token().await.unwrap().0,
            "alias-native-access"
        );
    });
    assert_eq!(
        auth::claude::load_credentials().unwrap().refresh_token,
        "alias-native-saved-refresh"
    );
    assert_eq!(
        auth::claude::load_credentials_for_account(&sibling)
            .unwrap()
            .refresh_token,
        "alias-native-saved-refresh"
    );
    assert_eq!(std::fs::read(&external).unwrap(), foreign);
    assert_eq!(
        serde_json::to_value(&auth::claude::load_auth_file().unwrap().anthropic_accounts[0])
            .unwrap(),
        default
    );
}
