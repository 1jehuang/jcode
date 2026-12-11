use super::*;

#[test]
fn approved_external_proactive_and_401_refresh_keep_the_captured_source() {
    let _lock = jcode_base::storage::lock_test_env();
    let sandbox = AccountSandbox::new();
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
            "accessToken":"native-external-access", "refreshToken":"native-external-refresh",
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
    let saved = save_account("work", "saved-access", "saved-refresh");
    auth::claude::set_active_account(&saved).unwrap();
    let auth_path = jcode_base::storage::jcode_dir().unwrap().join("auth.json");
    let auth_before = std::fs::read(&auth_path).unwrap();
    let foreign_before = std::fs::read(&external).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let provider = AnthropicProvider::new();
        assert!(provider.oauth_account_pin().is_none());
        let token = provider
            .get_oauth_access_token_with_refresh(|token, source| async move {
                assert_eq!(token, "native-external-refresh");
                assert!(matches!(
                    source,
                    auth::claude::ClaudeRefreshSource::External(_)
                ));
                Ok(oauth::OAuthTokens {
                    access_token: "proactive-external-access".into(),
                    refresh_token: "proactive-external-refresh".into(),
                    expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
                    id_token: None,
                    scopes: vec!["user:inference".into()],
                })
            })
            .await
            .unwrap();
        assert_eq!(token, ("proactive-external-access".into(), true));
        let forced = force_refresh_oauth_token_with_refresh(
            Arc::clone(&provider.credentials),
            &jcode_provider_core::AccountScope::Legacy,
            |token, source| async move {
                assert_eq!(token, "proactive-external-refresh");
                assert!(matches!(
                    source,
                    auth::claude::ClaudeRefreshSource::External(_)
                ));
                Ok(oauth::OAuthTokens {
                    access_token: "forced-external-access".into(),
                    refresh_token: "forced-external-refresh".into(),
                    expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
                    id_token: None,
                    scopes: vec![],
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(forced, "forced-external-access");
        for change in ["replace", "revoke"] {
            if change == "replace" {
                let text = String::from_utf8(foreign_before.clone()).unwrap();
                std::fs::write(
                    &external,
                    text.replace("native-external-refresh", "replacement-source-refresh"),
                )
                .unwrap();
            } else {
                std::fs::write(&external, &foreign_before).unwrap();
                jcode_base::config::Config::revoke_external_auth_source_for_path(
                    auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                    &external,
                )
                .unwrap();
            }
            // Exercise the real forced-refresh entrypoint: it must fail before any endpoint call.
            let error = force_refresh_oauth_token(
                Arc::clone(&provider.credentials),
                &jcode_provider_core::AccountScope::Legacy,
            )
            .await
            .unwrap_err();
            assert!(!format!("{error:#}").contains("native-external-refresh"));
            assert_eq!(
                provider
                    .credentials
                    .read()
                    .await
                    .as_ref()
                    .unwrap()
                    .access_token,
                "forced-external-access"
            );
        }
    });
    assert_eq!(std::fs::read(auth_path).unwrap(), auth_before);
    assert_eq!(std::fs::read(external).unwrap(), foreign_before);
}
