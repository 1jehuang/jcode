use super::*;

#[test]
fn staged_completed_login_follows_default_or_approved_source_without_mutating_old_pin() {
    for external in [false, true] {
        let env = TestEnv::new();
        let previous = save("verify-old", "verify-old-token");
        let selected = save("verify-new", "verify-new-token");
        auth::claude::set_active_account(&previous).unwrap();
        let provider = offline_provider();
        provider.set_oauth_account(Some(&previous)).unwrap();
        provider
            .set_credential_mode(AnthropicCredentialMode::OAuth)
            .unwrap();
        let old_pin = provider.oauth_account_pin();
        auth::claude::set_default_account(&selected).unwrap();
        let path = env.sandbox.root().join("claude-config/.credentials.json");
        if external {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                serde_json::json!({"claudeAiOauth": {
                    "accessToken": "verify-external", "refreshToken": "verify-external-refresh",
                    "expiresAt": i64::MAX, "scopes": ["user:inference"]
                }})
                .to_string(),
            )
            .unwrap();
            jcode_base::config::Config::allow_external_auth_source_for_path(
                auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &path,
            )
            .unwrap();
        }
        let source = auth::claude::load_default_credentials().unwrap();
        assert_eq!(
            source.access_token,
            if external {
                "verify-external"
            } else {
                "verify-new-token"
            }
        );
        let fingerprint = auth::claude_cli_completion::fingerprint(&source);
        let route = jcode_provider_core::RouteSelection {
            model: "claude-sonnet-4-6".into(),
            runtime_key: jcode_provider_core::RuntimeKey::ClaudeOAuth,
            api_method: "claude-oauth".into(),
            provider_label: "Claude".into(),
            detail: String::new(),
        };
        assert!(
            provider
                .set_route_selection_verified(&route, &fingerprint)
                .is_err()
        );
        let staged = provider.fork();
        staged.set_oauth_account(None).unwrap();
        staged
            .set_route_selection_verified(&route, &fingerprint)
            .unwrap();
        assert_eq!(staged.model(), route.model);
        assert_eq!(
            staged.oauth_account_scope(),
            jcode_provider_core::AccountScope::Default
        );
        assert!(staged.oauth_account_pin().is_none());
        assert_eq!(
            jcode_base::provider::account_routes::selected_native_credential_route(staged.as_ref())
                .as_deref(),
            Some("claude-oauth")
        );
        assert_eq!(provider.oauth_account_pin(), old_pin);
        assert_eq!(
            auth::claude::get_active_account_override(),
            Some(previous.clone())
        );
        assert_eq!(
            auth::claude::default_account_label().unwrap(),
            Some(selected)
        );
        if external {
            jcode_base::config::Config::revoke_external_auth_source_for_path(
                auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &path,
            )
            .unwrap();
        } else {
            auth::claude::set_default_account(&previous).unwrap();
        }
        assert!(
            staged
                .set_route_selection_verified(&route, &fingerprint)
                .is_err()
        );
        assert_eq!(staged.model(), route.model);
        assert_eq!(provider.oauth_account_pin(), old_pin);
    }
}

#[tokio::test]
async fn identity_pin_survives_unknown_profile_refresh_relabel_and_fork() {
    let _env = TestEnv::new();
    let mut saved = account("unknown", "original");
    saved.email = None;
    let label = auth::claude::upsert_account(saved).unwrap();
    let other = save("other", "other");
    let session = offline_provider();
    session.set_oauth_account(Some(&label)).unwrap();
    let original = session.oauth_account_pin().unwrap();
    assert_eq!(
        session.get_access_token().await.unwrap(),
        ("original".into(), true)
    );
    auth::claude::update_account_tokens(&label, "rotated", "rotated-refresh", i64::MAX).unwrap();
    auth::claude::update_account_profile(&label, Some("enriched@example.test".into())).unwrap();
    let mut store = auth::claude::load_auth_file().unwrap();
    store
        .anthropic_accounts
        .iter_mut()
        .find(|account| account.label == label)
        .unwrap()
        .label = "claude-panda".into();
    auth::claude::save_auth_file(&store).unwrap();
    auth::claude::set_active_account(&other).unwrap();
    assert_eq!(
        session.oauth_account_label().as_deref(),
        Some("claude-panda")
    );
    assert_eq!(
        session.get_access_token().await.unwrap(),
        ("rotated".into(), true)
    );
    assert_eq!(
        session.oauth_account_pin().unwrap().record_id,
        original.record_id
    );
    let fork = session.fork();
    fork.set_oauth_account(Some(&other)).unwrap();
    assert_eq!(
        session.oauth_account_label().as_deref(),
        Some("claude-panda")
    );
    assert_eq!(fork.oauth_account_label().as_deref(), Some(other.as_str()));
    auth::claude::remove_account("claude-panda").unwrap();
    save("claude-panda", "foreign-login");
    assert!(session.get_oauth_access_token().await.is_err());
}

#[tokio::test]
async fn bound_auto_identity_cannot_fall_back_to_api_billing_but_explicit_api_still_works() {
    let _env = TestEnv::new();
    let _key = EnvGuard::set("ANTHROPIC_API_KEY", "fixture-platform-key");
    let _token = EnvGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let label = save("selected", "selected");
    let session = offline_provider();
    session.set_oauth_account(Some(&label)).unwrap();
    let pin = session.oauth_account_pin();
    assert_eq!(session.credential_mode(), AnthropicCredentialMode::Auto);
    auth::claude::remove_account(&label).unwrap();
    assert!(
        session.get_access_token().await.is_err(),
        "an unavailable selected subscription cannot silently spend an API key"
    );
    session
        .set_credential_mode(AnthropicCredentialMode::ApiKey)
        .unwrap();
    assert_eq!(
        session.get_access_token().await.unwrap(),
        ("fixture-platform-key".into(), false)
    );
    assert_eq!(session.oauth_account_pin(), pin);
    let fork = session.fork();
    assert_eq!(
        fork.credential_mode(),
        jcode_provider_core::CredentialMode::ApiKey
    );
    assert_eq!(
        fork.active_resolved_credential(),
        Some(jcode_provider_core::ResolvedCredential::ApiKey)
    );
    assert_eq!(fork.oauth_account_pin(), pin);
}

#[tokio::test]
async fn cross_process_rename_does_not_turn_a_stale_default_override_into_other_billing() {
    for rename_file_default in [false, true] {
        let _env = TestEnv::new();
        let _key = EnvGuard::set("ANTHROPIC_API_KEY", "fixture-platform-key");
        let _token = EnvGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let other = save("other", "other");
        let selected = save("selected", "selected");
        auth::claude::set_active_account(if rename_file_default {
            &selected
        } else {
            &other
        })
        .unwrap();
        auth::claude::set_active_account_override(Some(selected.clone()));
        let session = offline_provider();
        assert_eq!(
            session.get_access_token().await.unwrap(),
            ("selected".into(), true)
        );
        auth::claude::set_active_account_override(None);
        auth::account_pins::rename_saved_account("claude", &selected, "Renamed Account").unwrap();
        // A different process cannot update this window's old process-local override.
        auth::claude::set_active_account_override(Some(selected));
        if let Ok((token, oauth)) = session.get_access_token().await {
            assert!(
                oauth && token == "selected",
                "rename must keep the selected login or fail closed, never use another subscription/API key"
            );
        }
        session
            .set_credential_mode(AnthropicCredentialMode::ApiKey)
            .unwrap();
        assert_eq!(
            session.get_access_token().await.unwrap(),
            ("fixture-platform-key".into(), false)
        );
    }
}
