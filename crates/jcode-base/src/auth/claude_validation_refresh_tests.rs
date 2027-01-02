use super::*;

#[tokio::test]
async fn claude_cli_file_validation_refreshes_its_grant_without_touching_selected_account() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    use crate::config::Config;
    for change in [
        "success",
        "revoke",
        "source-replaced",
        "label-claimed",
        "request-failed",
    ] {
        let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let config_dir = sandbox.root().join("claude-config");
        let _dir = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(config_dir.as_os_str()));
        let _trust = EnvGuard::set("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES", None);
        let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
        std::fs::create_dir_all(&config_dir).unwrap();
        let external = config_dir.join(".credentials.json");
        std::fs::write(&external, r#"{"claudeAiOauth":{"accessToken":"file-access","refreshToken":"file-refresh","expiresAt":1}}"#).unwrap();
        Config::allow_external_auth_source_for_path(claude::CLAUDE_CODE_AUTH_SOURCE_ID, &external)
            .unwrap();
        seed();
        let original = serde_json::to_value(&claude::list_accounts().unwrap()[0]).unwrap();
        let selection = claude::get_active_account_override();
        let credentials = claude::load_credentials().unwrap();
        assert_eq!(credentials.refresh_token, "file-refresh");
        let acquired =
            claude_cli_completion::capture(&credentials, LoginSource::File(external.clone()), None)
                .unwrap();
        let mut before_commit = Vec::new();
        let result = claude_cli_completion::with_validation_refreshes(credentials, async {
            refresh_claude_tokens_for_account_with("file-refresh", "work", |token| {
                assert_eq!(token, "file-refresh", "must never refresh the selected old account");
                async {
                match change {
                    "revoke" => Config::revoke_external_auth_source_for_path(claude::CLAUDE_CODE_AUTH_SOURCE_ID, &external)?,
                    "source-replaced" => std::fs::write(&external, r#"{"claudeAiOauth":{"accessToken":"other","refreshToken":"other-refresh","expiresAt":1}}"#)?,
                    "label-claimed" => { claude::upsert_account(login(&claude::next_account_label()?, "foreign-refresh"))?; },
                    "success" | "request-failed" => (),
                    _ => unreachable!(),
                }
                before_commit = auth_bytes();
                anyhow::ensure!(change != "request-failed", "synthetic refresh failure");
                Ok(OAuthTokens { expires_at: 4_102_444_800_000, ..rotated() })
                }
            }).await?;
            let reused = tokio::spawn(claude_cli_completion::inherit_validation_refreshes(async {
                refresh_claude_tokens_for_account_with("file-refresh", "work", |_| async {
                    anyhow::bail!("owned stream must reuse its fresh grant")
                }).await
            })).await??;
            assert_eq!(reused.refresh_token, "rotated-refresh");
            Ok(())
        }).await;
        let auth = claude::load_auth_file().unwrap();
        assert_eq!(auth.active_anthropic_account.as_deref(), Some("work"));
        assert_eq!(claude::get_active_account_override(), selection);
        assert_eq!(
            serde_json::to_value(
                auth.anthropic_accounts
                    .iter()
                    .find(|a| a.label == "work")
                    .unwrap()
            )
            .unwrap(),
            original
        );
        if change == "success" {
            let validated = result.unwrap();
            let completed = claude_cli_completion::capture(
                &validated,
                LoginSource::File(external),
                Some(&acquired),
            )
            .unwrap();
            assert_eq!(auth.anthropic_accounts.len(), 2);
            assert_ne!(completed.saved_account.as_deref(), Some("work"));
            assert_eq!(
                claude::load_credentials_for_account(completed.saved_account.as_deref().unwrap())
                    .unwrap()
                    .refresh_token,
                "rotated-refresh"
            );
            let flow = claude_cli_completion::LoginFlow::new().unwrap();
            let attempt = claude_cli_completion::claim(&flow.path).unwrap();
            claude_cli_completion::finish(&flow.path, &attempt, Some(completed.clone())).unwrap();
            claude_cli_completion::with_verified_receipt(
                &flow.path,
                &attempt,
                &completed.fingerprint,
                || Ok(()),
            )
            .unwrap();
        } else {
            assert!(result.is_err(), "{change}");
            assert_eq!(auth_bytes(), before_commit, "{change}");
        }
    }
}

#[tokio::test]
async fn claude_cli_validation_rejects_a_fresh_foreign_account_claiming_its_label() {
    use crate::auth::claude_cli_completion;
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let config_dir = sandbox.root().join("claude-config");
    let _dir = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(config_dir.as_os_str()));
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
    std::fs::create_dir_all(&config_dir).unwrap();
    let external = config_dir.join(".credentials.json");
    std::fs::write(&external, r#"{"claudeAiOauth":{"accessToken":"file-access","refreshToken":"file-refresh","expiresAt":1}}"#).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &external,
    )
    .unwrap();
    seed();
    let label = claude::next_account_label().unwrap();
    let key = format!("claude:{label}");
    let (held_tx, held_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let holder = tokio::spawn(async {
        crate::auth::refresh_coordinator::single_flight(
            key,
            || None::<OAuthTokens>,
            |_| false,
            |_| async {
                held_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(rotated())
            },
        )
        .await
    });
    held_rx.await.unwrap();
    let credentials = claude::load_credentials().unwrap();
    let validated = claude_cli_completion::with_validation_refreshes(credentials, async {
        let refresh = refresh_claude_tokens_for_account_with("file-refresh", "work", |_| async {
            anyhow::bail!("foreign account must not reach refresh request")
        });
        tokio::pin!(refresh);
        assert!(futures::poll!(refresh.as_mut()).is_pending());
        let mut foreign = login(&label, "foreign-refresh");
        foreign.expires = 4_102_444_800_000;
        claude::upsert_account(foreign)?;
        let before = auth_bytes();
        release_tx.send(()).unwrap();
        let error = refresh.await.unwrap_err();
        assert!(
            error.to_string().contains("validation login changed"),
            "{error}"
        );
        assert_eq!(auth_bytes(), before);
        Ok(())
    })
    .await
    .unwrap();
    holder.await.unwrap().unwrap();
    assert_eq!(validated.refresh_token, "file-refresh");
}

#[tokio::test]
async fn claude_refresh_coordinator_outside_validation_keeps_the_newest_stored_token() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    seed();
    let result =
        refresh_claude_tokens_for_account_with("stale-observation", "work", |token| async move {
            assert_eq!(token, "original-refresh");
            Ok(rotated())
        })
        .await
        .unwrap();
    assert_eq!(result.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account("work")
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
}
