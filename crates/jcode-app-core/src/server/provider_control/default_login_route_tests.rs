use super::*;

#[tokio::test(start_paused = true)]
async fn deferred_default_login_compares_window_choice_after_saved_or_file_source_changes() {
    for external in [false, true] {
        for condition in ["success", "cancel", "revoke", "model", "account", "grant"] {
            let _home = Home::new();
            let previous = save_account("default-previous");
            let selected = save_account("default-selected");
            crate::auth::claude::trust_native_source().unwrap();
            crate::auth::claude::set_active_account(&previous).unwrap();
            // Construct off-runtime so this offline test cannot spawn usage prefetches.
            let provider = Arc::new(
                std::thread::spawn(
                    jcode_provider_anthropic_runtime::AnthropicProvider::new_for_session,
                )
                .join()
                .unwrap(),
            );
            provider.set_oauth_account(None).unwrap();
            provider
                .set_credential_mode(jcode_provider_core::CredentialMode::OAuth)
                .unwrap();
            provider.set_model("claude-sonnet-4-6").unwrap();
            assert_eq!(
                provider.resolve_access_token_for_doctor().await.unwrap().0,
                "default-previous"
            );
            let old_serving = provider.serving_oauth_account_label();
            assert_eq!(old_serving.as_deref(), Some(previous.as_str()));
            let agent = Arc::new(Mutex::new(Agent::new(
                provider.clone(),
                crate::tool::Registry::empty(),
            )));
            let source = if external {
                let source = crate::auth::claude::ExternalClaudeAuthSource::ClaudeCode;
                let path = source.path().unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                crate::storage::write_json_secret(&path, &serde_json::json!({"claudeAiOauth": {
                    "accessToken": "default-file-access", "refreshToken": "default-file-refresh",
                    "expiresAt": i64::MAX,
                }})).unwrap();
                crate::auth::claude::trust_external_auth_source(source).unwrap();
                LoginSource::File(path)
            } else {
                crate::auth::claude::set_default_account(&selected).unwrap();
                LoginSource::Native
            };
            assert_eq!(provider.serving_oauth_account_label(), None);
            let credentials = crate::auth::claude::load_default_credentials().unwrap();
            crate::auth::claude::set_active_account_override(None);
            let completed = completion::capture(&credentials, source.clone(), None).unwrap();
            crate::auth::claude::set_active_account_override(Some(previous.clone()));
            let flow = LoginFlow::new().unwrap();
            completion::claim(&flow.path).unwrap();
            completion::finish(&flow.path, &flow.attempt, Some(completed.clone())).unwrap();
            let verification = jcode_provider_core::AuthRouteVerification {
                fingerprint: completed.fingerprint,
                completion_path: flow.path.clone(),
                attempt: flow.attempt.clone(),
                previous_model: provider.model(),
                previous_provider: provider.name().into(),
                previous_serving_account_label: old_serving,
                previous_account_scope: Some(jcode_provider_core::AccountScope::Default),
                previous_credential: provider.active_resolved_credential(),
            };
            let route = RouteSelection {
                model: provider.model(),
                runtime_key: jcode_provider_core::RuntimeKey::ClaudeOAuth,
                api_method: "claude-oauth".into(),
                provider_label: "Claude".into(),
                detail: String::new(),
            };
            let (tx, mut rx) = mpsc::unbounded_channel();
            let busy = agent.lock().await;
            handle_set_route_verified(101, route, false, Some(verification), &agent, &tx).await;
            tokio::time::advance(std::time::Duration::from_secs(16)).await;
            assert!(rx.try_recv().is_err());
            assert!(
                flow.path.exists(),
                "busy Agent must retain the login receipt"
            );
            match condition {
                "cancel" => flow.cancel().unwrap(),
                "revoke" => match &source {
                    LoginSource::Native => crate::config::Config::revoke_external_auth_source(
                        crate::auth::claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
                    )
                    .unwrap(),
                    LoginSource::File(path) => {
                        crate::config::Config::revoke_external_auth_source_for_path(
                            crate::auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                            path,
                        )
                        .unwrap()
                    }
                },
                "model" => provider.set_model("claude-opus-4-6").unwrap(),
                "account" => provider.set_oauth_account(Some(&selected)).unwrap(),
                "grant" => match &source {
                    LoginSource::Native => crate::auth::claude::update_account_tokens(
                        &selected,
                        "replaced-access",
                        "replaced-refresh",
                        i64::MAX,
                    )
                    .unwrap(),
                    LoginSource::File(path) => crate::storage::write_json_secret(
                        path,
                        &serde_json::json!({"claudeAiOauth": {"accessToken": "replaced-file",
                        "refreshToken": "replaced-file-refresh", "expiresAt": i64::MAX}}),
                    )
                    .unwrap(),
                },
                _ => {}
            }
            drop(busy);
            let success = condition == "success";
            let proof = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(proof, ServerEvent::AuthRouteVerified { id: 101, verified } if verified == success),
                "external={external}, {condition}: {proof:?}"
            );
            let ack = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(ack, ServerEvent::ModelChanged { id: 101, error, .. } if error.is_none() == success)
            );
            if success {
                assert_eq!(
                    provider.oauth_account_scope(),
                    jcode_provider_core::AccountScope::Default
                );
                assert_eq!(
                    provider.resolve_access_token_for_doctor().await.unwrap().0,
                    credentials.access_token
                );
                assert_eq!(provider.model(), "claude-sonnet-4-6");
            }
        }
    }
}
