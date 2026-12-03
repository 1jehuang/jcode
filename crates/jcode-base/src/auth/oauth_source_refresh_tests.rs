use super::*;

#[path = "oauth_saved_refresh_tests.rs"]
mod saved;

async fn hold_flight(
    key: String,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        crate::auth::refresh_coordinator::single_flight(
            key,
            || None,
            |_| false,
            |_| async {
                ready_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(())
            },
        )
        .await
        .unwrap();
    });
    ready_rx.await.unwrap();
    (release_tx, task)
}

fn claude_account(label: &str, token: &str) -> claude_auth::AnthropicAccount {
    claude_auth::AnthropicAccount {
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

#[tokio::test]
async fn source_refresh_revalidates_saved_identity_after_waiting_for_another_flight() {
    use std::{future::Future, task::Poll};
    for provider in ["claude", "openai"] {
        for change in ["removed", "replaced", "renamed"] {
            let _home = crate::auth::account_pins::tests::TestHome::new();
            let label = if provider == "claude" {
                claude_auth::upsert_account(claude_account("work", "original")).unwrap()
            } else {
                crate::auth::codex::upsert_account_from_tokens(
                    "work",
                    "original",
                    "original-refresh",
                    None,
                    Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
                )
                .unwrap()
            };
            let pin = if provider == "claude" {
                crate::auth::account_pins::claude_pin(&label).unwrap()
            } else {
                crate::auth::account_pins::openai_pin(&label).unwrap()
            };
            let (release, holder) = hold_flight(
                crate::auth::refresh_coordinator::saved_account_key(provider, &pin).unwrap(),
            )
            .await;
            let mut refresh: std::pin::Pin<Box<dyn Future<Output = Result<OAuthTokens>>>> =
                if provider == "claude" {
                    Box::pin(refresh_claude_source_with(
                        "original".into(),
                        "original-refresh".into(),
                        |_| async {
                            panic!(
                                "a removed login or a cached rotation must not make an HTTP request"
                            )
                        },
                    ))
                } else {
                    Box::pin(refresh_openai_source_at(
                        "original".into(),
                        "original-refresh".into(),
                        "http://127.0.0.1:9",
                        Duration::from_secs(1),
                    ))
                };
            std::future::poll_fn(|cx| match refresh.as_mut().poll(cx) {
                Poll::Pending => Poll::Ready(()),
                Poll::Ready(_) => panic!("refresh bypassed the held account flight"),
            })
            .await;
            let changed = if provider == "claude" {
                if change == "renamed" {
                    let account = claude_auth::list_accounts().unwrap().remove(0);
                    claude_auth::update_account_tokens(
                        &label,
                        &account.access,
                        "rotated-refresh",
                        account.expires,
                    )
                    .unwrap();
                    claude_auth::rename_account(&label, "claude-renamed").unwrap();
                    "claude-renamed"
                } else {
                    claude_auth::remove_account(&label).unwrap();
                    if change == "replaced" {
                        claude_auth::upsert_account(claude_account(&label, "replacement")).unwrap();
                    }
                    &label
                }
            } else {
                if change == "renamed" {
                    let account = crate::auth::codex::list_accounts().unwrap().remove(0);
                    crate::auth::codex::update_account_tokens(
                        &label,
                        &account.access_token,
                        "rotated-refresh",
                        account.id_token,
                        account.account_id,
                        account.expires_at,
                    )
                    .unwrap();
                    crate::auth::codex::rename_account(&label, "openai-renamed").unwrap();
                    "openai-renamed"
                } else {
                    crate::auth::codex::remove_account(&label).unwrap();
                    if change == "replaced" {
                        crate::auth::codex::upsert_account_from_tokens(
                            &label,
                            "replacement",
                            "replacement-refresh",
                            None,
                            Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
                        )
                        .unwrap();
                    }
                    &label
                }
            };
            release.send(()).unwrap();
            let result = refresh.await;
            holder.await.unwrap();
            if change == "renamed" {
                let tokens = result.unwrap();
                assert_eq!(tokens.access_token, "original");
                assert_eq!(tokens.refresh_token, "rotated-refresh");
                assert_ne!(label, changed);
            } else {
                assert!(
                    result.is_err(),
                    "{provider}/{change} borrowed another saved login"
                );
            }
        }
    }
}

#[tokio::test]
async fn external_source_refresh_does_not_borrow_or_overwrite_the_default() {
    for revoke in [false, true] {
        let _home = crate::auth::account_pins::tests::TestHome::new();
        let label =
            claude_auth::upsert_account(claude_account("default", "unrelated-default")).unwrap();
        let path = crate::auth::external::ExternalAuthSource::Pi
            .path()
            .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::json!({"anthropic": {
                "type": "oauth", "access": "external", "refresh": "external-refresh",
                "expires": chrono::Utc::now().timestamp_millis()+3_600_000
            }})
            .to_string(),
        )
        .unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            crate::auth::external::PI_AUTH_JSON_SOURCE_ID,
            &path,
        )
        .unwrap();
        let result = refresh_claude_source_with(
            "external".into(),
            "external-refresh".into(),
            |refresh| async move {
                assert_eq!(refresh, "external-refresh");
                if revoke {
                    crate::config::Config::revoke_external_auth_source_for_path(
                        crate::auth::external::PI_AUTH_JSON_SOURCE_ID,
                        &path,
                    )
                    .unwrap();
                }
                Ok(OAuthTokens {
                    access_token: "external-rotated".into(),
                    refresh_token: "external-rotated-refresh".into(),
                    expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
                    id_token: None,
                    scopes: vec!["user:inference".into()],
                })
            },
        )
        .await;
        let accounts = claude_auth::list_accounts().unwrap();
        assert_eq!(
            accounts
                .iter()
                .find(|account| account.label == label)
                .unwrap()
                .access,
            "unrelated-default"
        );
        assert_eq!(
            claude_auth::load_auth_file()
                .unwrap()
                .active_anthropic_account,
            Some(label)
        );
        if revoke {
            assert!(result.is_err());
            assert_eq!(accounts.len(), 1);
        } else {
            assert_eq!(result.unwrap().access_token, "external-rotated");
            assert_eq!(
                accounts.len(),
                1,
                "external rotations must not create saved logins"
            );
            let proof = claude_auth::ExternalClaudeRefreshSource::capture_tokens(
                "external",
                "external-refresh",
            )
            .unwrap();
            assert_eq!(proof.reload().unwrap().access_token, "external-rotated");
        }
    }
}

#[tokio::test]
async fn external_openai_refresh_uses_its_grant_without_loading_or_saving_the_default() {
    let _home = crate::auth::account_pins::tests::TestHome::new();
    let label = crate::auth::codex::upsert_account_from_tokens(
        "default",
        "unrelated-default",
        "default-refresh",
        None,
        Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
    )
    .unwrap();
    let (port, server) = super::super::tests::mock_token_server(200,
        r#"{"access_token":"external-rotated","refresh_token":"external-rotated-refresh","expires_in":3600}"#).await;
    let tokens = refresh_openai_source_at(
        "external".into(),
        "external-refresh".into(),
        &format!("http://127.0.0.1:{port}/token"),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(tokens.access_token, "external-rotated");
    let (_, _, _, body) = tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap();
    assert!(body.contains("refresh_token=external-refresh"));
    assert!(!body.contains("default-refresh"));
    let accounts = crate::auth::codex::list_accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].access_token, "unrelated-default");
    assert_eq!(
        crate::auth::codex::load_auth_file()
            .unwrap()
            .active_openai_account,
        Some(label)
    );
}

#[tokio::test]
async fn external_claude_refresh_cannot_borrow_a_login_that_claimed_its_unused_label() {
    use std::{future::Future, task::Poll};
    let _home = crate::auth::account_pins::tests::TestHome::new();
    claude_auth::upsert_account(claude_account("default", "unrelated-default")).unwrap();
    let label = claude_auth::next_account_label().unwrap();
    let source = crate::auth::external::ExternalAuthSource::Pi;
    let path = source.path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::json!({"anthropic":{"type":"oauth", "access":"external", "refresh":"external-refresh", "expires":1}}).to_string()).unwrap();
    crate::auth::external::trust_external_auth_source(source).unwrap();
    let proof =
        claude_auth::ExternalClaudeRefreshSource::capture_tokens("external", "external-refresh")
            .unwrap();
    let (release, holder) = hold_flight(proof.flight_key("external-refresh").unwrap()).await;
    let mut refresh = Box::pin(refresh_claude_source_with(
        "external".into(),
        "external-refresh".into(),
        |token| async move {
            assert_eq!(
                token, "external-refresh",
                "a saved label must not substitute its refresh grant"
            );
            Ok(OAuthTokens {
                access_token: "private-rotated".into(),
                refresh_token: "private-rotated-refresh".into(),
                expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
                id_token: None,
                scopes: vec![],
            })
        },
    ));
    std::future::poll_fn(|cx| match refresh.as_mut().poll(cx) {
        Poll::Pending => Poll::Ready(()),
        Poll::Ready(_) => panic!("refresh bypassed the held source flight"),
    })
    .await;
    claude_auth::upsert_account(claude_account(&label, "replacement")).unwrap();
    release.send(()).unwrap();
    assert_eq!(refresh.await.unwrap().access_token, "private-rotated");
    holder.await.unwrap();
    assert_eq!(
        claude_auth::load_credentials_for_account(&label)
            .unwrap()
            .access_token,
        "replacement"
    );
    assert_eq!(claude_auth::list_accounts().unwrap().len(), 2);
    assert_eq!(proof.reload().unwrap().access_token, "private-rotated");
}
