use super::*;

#[tokio::test]
async fn deferred_login_after_host_rename_matches_the_saved_record_and_keeps_guards() {
    for condition in [
        "success", "reuse", "rotate", "cancel", "revoke", "model", "account", "grant", "removed",
        "uuid", "family",
    ] {
        let _home = Home::new();
        // A custom name, so the removed record's name can be reused below.
        let saved = save_account("rename-previous");
        let previous = "previous-login".to_string();
        crate::auth::claude::rename_account(&saved, &previous).unwrap();
        let other = save_account("rename-other");
        crate::auth::claude::trust_native_source().unwrap();
        crate::auth::claude::set_active_account(&previous).unwrap();
        let provider = Arc::new(
            std::thread::spawn(
                jcode_provider_anthropic_runtime::AnthropicProvider::new_for_session,
            )
            .join()
            .unwrap(),
        );
        provider.set_oauth_account(Some(&previous)).unwrap();
        provider
            .set_credential_mode(jcode_provider_core::CredentialMode::OAuth)
            .unwrap();
        provider.set_model("claude-sonnet-4-6").unwrap();
        let old_pin = provider.oauth_account_pin().unwrap();
        let mut agent = Agent::new(provider.clone(), crate::tool::Registry::empty());
        let (renamed, _) = crate::server::runtime_ssh_accounts::execute(
            &mut agent,
            "ssh_account",
            &[
                "rename".into(),
                "claude".into(),
                previous.clone(),
                "renamed-login".into(),
            ],
        )
        .await
        .unwrap();
        let client_pin: jcode_provider_core::AccountPin =
            serde_json::from_value(renamed["account_renamed"]["pin"].clone()).unwrap();
        assert_eq!(agent.session_for_split().account_pins["claude"], client_pin);
        assert_eq!(old_pin.record_id, client_pin.record_id);
        assert_ne!(old_pin.label, client_pin.label);
        assert_eq!(provider.oauth_account_pin(), Some(old_pin));
        if condition == "reuse" {
            let replacement = save_account("distinct-replacement-grant");
            if replacement != previous {
                crate::auth::claude::rename_account(&replacement, &previous).unwrap();
            }
            assert_ne!(
                crate::auth::account_pins::claude_pin(&previous)
                    .unwrap()
                    .record_id,
                client_pin.record_id
            );
        }
        if condition == "rotate" {
            crate::auth::claude::update_account_tokens(
                &client_pin.label,
                "rotated-login",
                "rotated-login-refresh",
                i64::MAX,
            )
            .unwrap();
        }
        crate::auth::claude::set_active_account(&client_pin.label).unwrap();
        let credentials =
            crate::auth::claude::load_credentials_for_account(&client_pin.label).unwrap();
        let completed = completion::capture(&credentials, LoginSource::Native, None).unwrap();
        let flow = LoginFlow::new().unwrap();
        completion::claim(&flow.path).unwrap();
        completion::finish(&flow.path, &flow.attempt, Some(completed.clone())).unwrap();
        let mut verification = jcode_provider_core::AuthRouteVerification {
            fingerprint: completed.fingerprint,
            completion_path: flow.path.clone(),
            attempt: flow.attempt.clone(),
            previous_model: provider.model(),
            previous_provider: provider.name().into(),
            previous_serving_account_label: Some(client_pin.label.clone()),
            previous_account_scope: Some(jcode_provider_core::AccountScope::Pinned(
                client_pin.clone(),
            )),
            previous_credential: provider.active_resolved_credential(),
        };
        if condition == "uuid" {
            let mut impostor = client_pin.clone();
            impostor.record_id = crate::auth::account_pins::claude_pin(&other)
                .unwrap()
                .record_id;
            verification.previous_account_scope =
                Some(jcode_provider_core::AccountScope::Pinned(impostor));
        }
        if condition == "family" {
            verification.previous_provider = "OpenAI".into();
        }
        let route = RouteSelection {
            model: provider.model(),
            runtime_key: jcode_provider_core::RuntimeKey::ClaudeOAuth,
            api_method: format!("claude-oauth@{}", client_pin.label),
            provider_label: "Claude".into(),
            detail: String::new(),
        };
        let agent = Arc::new(Mutex::new(agent));
        let busy = agent.lock().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        handle_set_route_verified(111, route, false, Some(verification), &agent, &tx).await;
        assert!(rx.try_recv().is_err());
        match condition {
            "cancel" => flow.cancel().unwrap(),
            "revoke" => crate::config::Config::revoke_external_auth_source(
                crate::auth::claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
            )
            .unwrap(),
            "model" => provider.set_model("claude-opus-4-6").unwrap(),
            "account" => provider.set_oauth_account(Some(&other)).unwrap(),
            "grant" => crate::auth::claude::update_account_tokens(
                &client_pin.label,
                "later-login",
                "later-refresh",
                i64::MAX,
            )
            .unwrap(),
            "removed" => {
                crate::auth::claude::remove_account(&client_pin.label).unwrap();
                let replacement = save_account("removed-record-replacement");
                if replacement != client_pin.label {
                    crate::auth::claude::rename_account(&replacement, &client_pin.label).unwrap();
                }
                assert_ne!(
                    crate::auth::account_pins::claude_pin(&client_pin.label)
                        .unwrap()
                        .record_id,
                    client_pin.record_id
                );
            }
            _ => {}
        }
        drop(busy);
        let success = matches!(condition, "success" | "reuse" | "rotate");
        let proof = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(proof, ServerEvent::AuthRouteVerified { id: 111, verified } if verified == success),
            "{condition}: {proof:?}"
        );
        let ack = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(ack, ServerEvent::ModelChanged { id: 111, error, .. } if error.is_none() == success),
            "{condition}"
        );
        if success {
            assert_eq!(
                provider.resolve_access_token_for_doctor().await.unwrap().0,
                credentials.access_token
            );
            assert_eq!(
                provider.oauth_account_pin().unwrap().record_id,
                client_pin.record_id
            );
        }
    }
}
