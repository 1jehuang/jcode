use super::*;
use crate::auth::{claude, oauth};

struct Fixture {
    env: Vec<(&'static str, Option<std::ffi::OsString>)>,
    sandbox: auth::test_sandbox::AuthTestSandbox,
    file: std::path::PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let sandbox = auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let env = [
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES",
        ]
        .into_iter()
        .map(|k| (k, jcode_env::var_os(k)))
        .collect();
        let dir = sandbox.root().join("approved");
        std::fs::create_dir_all(&dir).unwrap();
        crate::env::set_var("CLAUDE_CONFIG_DIR", &dir);
        crate::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
        crate::env::remove_var("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
        let file = dir.join(".credentials.json");
        std::fs::write(
            &file,
            serde_json::json!({"claudeAiOauth":{
                "accessToken":"usage-original-access", "refreshToken":"usage-original-refresh",
                "expiresAt":1,"scopes":["user:inference"]
            }})
            .to_string(),
        )
        .unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &file,
        )
        .unwrap();
        Self { env, sandbox, file }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for (k, v) in self.env.drain(..) {
            match v {
                Some(v) => crate::env::set_var(k, v),
                None => crate::env::remove_var(k),
            }
        }
        claude::set_active_account_override(None);
    }
}
fn successor() -> oauth::OAuthTokens {
    oauth::OAuthTokens {
        access_token: "usage-successor-access".into(),
        refresh_token: "usage-successor-refresh".into(),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        id_token: None,
        scopes: vec!["scope:B".into()],
    }
}

async fn poll(
    kind: bool,
    creds: claude::ClaudeCredentials,
    source: claude::ClaudeRefreshSource,
) -> anyhow::Result<()> {
    let scope = source.account_label().map(str::to_owned);
    let refresh = |token, source| {
        oauth::refresh_claude_source_owned_with(token, source, |_| async {
            panic!("a verified successor must not cause another token exchange")
        })
    };
    let probe = |access: String, _key| async move {
        assert_eq!(access, "usage-successor-access");
        Ok(UsageData {
            five_hour: 0.37,
            fetched_at: Some(Instant::now()),
            ..Default::default()
        })
    };
    if kind {
        let usage = accessors::fetch_usage_with_credentials(creds, source, refresh, probe)
            .await
            .1?;
        assert!(usage.last_error.is_none());
        assert_eq!(usage.five_hour, 0.37);
    } else {
        let report = provider_fetch::fetch_anthropic_usage_with(
            "Claude test".into(),
            creds,
            scope,
            source,
            refresh,
            probe,
        )
        .await;
        if let Some(error) = report.error {
            return Err(anyhow::anyhow!(error));
        }
        assert!(!report.limits.is_empty());
    }
    Ok(())
}
fn saved(fixture: &Fixture, label: &str) -> String {
    crate::config::Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.file,
    )
    .unwrap();
    claude::upsert_account(claude::AnthropicAccount {
        label: label.into(),
        access: "usage-original-access".into(),
        refresh: "usage-original-refresh".into(),
        expires: 1,
        email: Some("usage@example.invalid".into()),
        scopes: vec!["scope:A".into()],
        subscription_type: None,
    })
    .unwrap()
}
#[tokio::test]
async fn selected_expired_usage_source_reuses_a_verified_successor() {
    for kind in [true, false] {
        for stored in [false, true] {
            let fixture = Fixture::new();
            let label = stored.then(|| saved(&fixture, "usage-selected"));
            let before = std::fs::read(fixture.sandbox.root().join("auth.json")).ok();
            let (creds, source) = claude::load_credentials_with_source().unwrap();
            assert_eq!(
                before,
                std::fs::read(fixture.sandbox.root().join("auth.json")).ok(),
                "selection must be read-only"
            );
            assert_eq!(creds.expires_at, 1);
            assert_eq!(
                matches!(source, claude::ClaudeRefreshSource::Saved(_)),
                stored
            );
            let worker = if stored {
                claude::ClaudeRefreshSource::Account(label.clone().unwrap())
            } else {
                source.clone()
            };
            let first = oauth::refresh_claude_source_owned_with(
                creds.refresh_token.clone(),
                worker,
                |token| async move {
                    assert_eq!(token, "usage-original-refresh");
                    Ok(successor())
                },
            )
            .await
            .unwrap();
            assert_eq!(first.refresh_token, "usage-successor-refresh");
            let mut unrelated = claude::AnthropicAccount {
                label: "usage-unrelated".into(),
                access: "unrelated-access".into(),
                refresh: "unrelated-refresh".into(),
                expires: i64::MAX,
                email: None,
                scopes: vec![],
                subscription_type: None,
            };
            unrelated.label = claude::upsert_account(unrelated.clone()).unwrap();
            claude::set_active_account(&unrelated.label).unwrap();
            poll(kind, creds, source).await.unwrap();
            let retained = claude::list_accounts()
                .unwrap()
                .into_iter()
                .find(|a| a.label == unrelated.label)
                .unwrap();
            assert_eq!(
                serde_json::to_value(retained).unwrap(),
                serde_json::to_value(unrelated).unwrap()
            );
        }
    }
}
#[tokio::test]
async fn usage_keeps_each_original_source_approval_and_pair() {
    for kind in [true, false] {
        for change in ["revoke", "replace", "remove"] {
            let fixture = Fixture::new();
            let (creds, source) = claude::load_credentials_with_source().unwrap();
            oauth::refresh_claude_source_owned_with(
                creds.refresh_token.clone(),
                source.clone(),
                |_| async { Ok(successor()) },
            )
            .await
            .unwrap();
            match change {
                "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                    claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                    &fixture.file,
                )
                .unwrap(),
                "replace" => {
                    let text = std::fs::read_to_string(&fixture.file).unwrap();
                    std::fs::write(
                        &fixture.file,
                        text.replace("usage-original-refresh", "replacement-refresh"),
                    )
                    .unwrap();
                }
                _ => std::fs::remove_file(&fixture.file).unwrap(),
            }
            assert!(poll(kind, creds, source).await.is_err(), "{change}");
        }
    }
}
#[tokio::test]
async fn saved_usage_proofs_do_not_revive_after_explicit_mutations() {
    for kind in [true, false] {
        for anchored in [false, true] {
            for change in ["replace", "equal-upsert", "setter", "remove", "clear"] {
                let fixture = Fixture::new();
                let label = saved(&fixture, "usage-mutation");
                let (creds, source) = claude::load_credentials_with_source().unwrap();
                if anchored {
                    oauth::refresh_claude_source_owned_with(
                        creds.refresh_token.clone(),
                        claude::ClaudeRefreshSource::Account(label),
                        |_| async { Ok(successor()) },
                    )
                    .await
                    .unwrap();
                }
                let mut current = claude::list_accounts().unwrap().remove(0);
                match change {
                    "replace" => {
                        current.access = "other-access".into();
                        current.refresh = "other-refresh".into();
                        claude::upsert_account(current.clone()).unwrap();
                    }
                    "equal-upsert" => {
                        claude::upsert_account(current.clone()).unwrap();
                    }
                    "setter" => claude::update_account_tokens(
                        &current.label,
                        &current.access,
                        &current.refresh,
                        current.expires,
                    )
                    .unwrap(),
                    "remove" => claude::remove_account(&current.label).unwrap(),
                    _ => {
                        claude::clear_accounts().unwrap();
                    }
                }
                if matches!(change, "equal-upsert" | "setter") {
                    let (fresh, fresh_source) = claude::load_credentials_with_source().unwrap();
                    oauth::refresh_claude_source_owned_with(
                        fresh.refresh_token,
                        fresh_source,
                        |_| async { Ok(successor()) },
                    )
                    .await
                    .unwrap();
                }
                assert!(
                    poll(kind, creds, source).await.is_err(),
                    "{change}, anchored={anchored}"
                );
            }
        }
    }
}
#[tokio::test]
async fn saved_usage_snapshot_follows_rename_without_following_reused_label() {
    for kind in [true, false] {
        let fixture = Fixture::new();
        let label = saved(&fixture, "usage-before-rename");
        let (creds, source) = claude::load_credentials_with_source().unwrap();
        let mut auth = claude::load_auth_file().unwrap();
        auth.anthropic_accounts[0].label = "usage-after-rename".into();
        claude::save_auth_file(&auth).unwrap();
        let mut unrelated = auth.anthropic_accounts[0].clone();
        unrelated.label = label.clone();
        unrelated.access = "unrelated-access".into();
        unrelated.refresh = "unrelated-refresh".into();
        assert_eq!(claude::upsert_account(unrelated).unwrap(), label);
        oauth::refresh_claude_source_owned_with(
            creds.refresh_token.clone(),
            claude::ClaudeRefreshSource::Account("usage-after-rename".into()),
            |_| async { Ok(successor()) },
        )
        .await
        .unwrap();
        poll(kind, creds, source).await.unwrap();
        assert_eq!(
            claude::load_credentials_for_account(&label)
                .unwrap()
                .access_token,
            "unrelated-access"
        );
    }
}

#[tokio::test]
async fn captured_saved_usage_proof_is_private_to_its_home() {
    let fixture = Fixture::new();
    let label = saved(&fixture, "usage-home");
    let (creds, source) = claude::load_credentials_with_source().unwrap();
    oauth::refresh_claude_source_owned_with(
        creds.refresh_token.clone(),
        claude::ClaudeRefreshSource::Account(label),
        |_| async { Ok(successor()) },
    )
    .await
    .unwrap();
    let foreign = tempfile::tempdir().unwrap();
    std::fs::copy(
        fixture.sandbox.root().join("auth.json"),
        foreign.path().join("auth.json"),
    )
    .unwrap();
    crate::env::set_var("JCODE_HOME", foreign.path());
    let imported = claude::load_auth_file().unwrap();
    assert!(
        serde_json::to_value(imported)
            .unwrap()
            .get("grant_lineage")
            .is_none()
    );
    let result = poll(true, creds, source).await;
    crate::env::set_var("JCODE_HOME", fixture.sandbox.root());
    assert!(result.is_err());
}
#[tokio::test]
async fn accepted_cloud_return_advances_a_captured_pre_anchor_usage_grant() {
    use auth::transfer::{self, TransferProvider};
    let fixture = Fixture::new();
    let label = saved(&fixture, "usage-cloud");
    let mut auth = claude::load_auth_file().unwrap();
    auth.anthropic_accounts[0].expires = i64::MAX;
    claude::save_auth_file(&auth).unwrap();
    let (mut creds, source) = claude::load_credentials_with_source().unwrap();
    let baseline = transfer::export_cloud_account_at(
        fixture.sandbox.root(),
        TransferProvider::Claude,
        Some(&label),
    )
    .unwrap();
    let mut returned: serde_json::Value = serde_json::from_slice(baseline.as_bytes()).unwrap();
    returned["credential"]["access"] = serde_json::json!("usage-successor-access");
    returned["credential"]["refresh"] = serde_json::json!("usage-successor-refresh");
    transfer::import_cloud_return_at(
        fixture.sandbox.root(),
        TransferProvider::Claude,
        &label,
        &serde_json::to_vec(&returned).unwrap(),
        &baseline,
    )
    .unwrap();
    creds.expires_at = 1;
    poll(true, creds, source).await.unwrap();
    let (mut current, current_source) = claude::load_credentials_with_source().unwrap();
    let mut changed = claude::load_auth_file().unwrap();
    changed.anthropic_accounts[0].email = Some("different@example.invalid".into());
    claude::save_auth_file(&changed).unwrap();
    current.expires_at = 1;
    assert!(
        poll(true, current, current_source).await.is_err(),
        "omitted cloud email must not erase the inherited negative guard"
    );
}

#[tokio::test]
async fn saved_refresh_omitted_scopes_retain_the_current_set() {
    let fixture = Fixture::new();
    let label = saved(&fixture, "usage-scopes");
    let (creds, source) = claude::load_credentials_with_source().unwrap();
    let first =
        oauth::refresh_claude_source_owned_with(creds.refresh_token, source.clone(), |_| async {
            Ok(successor())
        })
        .await
        .unwrap();
    assert_eq!(first.scopes, vec!["scope:B"]);
    let mut next = successor();
    next.refresh_token = "usage-scopes-second-refresh".into();
    next.scopes.clear();
    let second = oauth::refresh_claude_source_owned_with(first.refresh_token, source, |_| async {
        Ok(next)
    })
    .await
    .unwrap();
    assert_eq!(second.scopes, vec!["scope:B"]);
    assert_eq!(
        claude::load_credentials_for_account(&label).unwrap().scopes,
        second.scopes
    );
    assert_eq!(claude::load_credentials().unwrap().scopes, second.scopes);
}

#[tokio::test]
async fn captured_saved_worker_keeps_fresh_external_loading_on_its_successor() {
    let fixture = Fixture::new();
    let label = saved(&fixture, "usage-shared");
    crate::config::Config::allow_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.file,
    )
    .unwrap();
    let (account, source) = claude::list_accounts_with_refresh_sources()
        .unwrap()
        .remove(0);
    assert!(matches!(source, claude::ClaudeRefreshSource::Saved(_)));
    let creds = claude::load_credentials_for_account(&label).unwrap();
    oauth::refresh_claude_source_owned_with(account.refresh, source.clone(), |_| async {
        Ok(successor())
    })
    .await
    .unwrap();
    let (fresh, fresh_source) = claude::load_credentials_with_source().unwrap();
    assert!(matches!(
        fresh_source,
        claude::ClaudeRefreshSource::External(_)
    ));
    assert_eq!(fresh.refresh_token, "usage-successor-refresh");
    poll(false, creds, source).await.unwrap();
}
#[tokio::test]
async fn two_saved_usage_waiters_share_the_first_anchored_rotation() {
    let fixture = Fixture::new();
    saved(&fixture, "usage-waiters");
    let (a, source_a) = claude::load_credentials_with_source().unwrap();
    let (b, source_b) = claude::load_credentials_with_source().unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (started, gate) = (entered.clone(), release.clone());
    let first = tokio::spawn(accessors::fetch_usage_with_credentials(
        a,
        source_a,
        move |token, source| {
            oauth::refresh_claude_source_owned_with(token, source, move |token| async move {
                assert_eq!(token, "usage-original-refresh");
                started.notify_one();
                gate.notified().await;
                Ok(successor())
            })
        },
        |access, _| async move {
            assert_eq!(access, "usage-successor-access");
            Ok(UsageData {
                five_hour: 0.37,
                ..Default::default()
            })
        },
    ));
    entered.notified().await;
    let mut second = Box::pin(poll(false, b, source_b));
    assert!(futures::poll!(&mut second).is_pending());
    tokio::task::yield_now().await;
    release.notify_one();
    assert!(first.await.unwrap().1.unwrap().last_error.is_none());
    second.await.unwrap();
}
