use super::*;
use crate::auth::codex::{self, OpenAiAccount};
use crate::auth::oauth::run_refresh_transaction;

struct TestHome {
    previous: Option<std::ffi::OsString>,
    previous_override: Option<String>,
    _temp: tempfile::TempDir,
}

impl TestHome {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let previous = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", temp.path());
        let previous_override = codex::get_active_account_override();
        codex::set_active_account_override(None);
        Self {
            previous,
            previous_override,
            _temp: temp,
        }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        codex::set_active_account_override(self.previous_override.take());
        if let Some(previous) = &self.previous {
            crate::env::set_var("JCODE_HOME", previous);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }
}

fn login(label: &str, identity: &str, refresh: &str) -> OpenAiAccount {
    OpenAiAccount {
        record_id: None,
        label: label.into(),
        access_token: format!("access-{identity}"),
        refresh_token: refresh.into(),
        id_token: None,
        account_id: Some(identity.into()),
        expires_at: Some(1),
        email: Some(format!("{identity}@example.invalid")),
    }
}

fn rotated() -> OAuthTokens {
    OAuthTokens {
        access_token: "rotated-access".into(),
        refresh_token: "rotated-refresh".into(),
        expires_at: 9000,
        id_token: None,
        scopes: Vec::new(),
    }
}

// The request future is polled only AFTER the production snapshot capture.
// Channels order mutation before response completion, with no HTTP or sleeps.
async fn delayed_refresh(
    label: String,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<OAuthTokens>>,
) {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        refresh_openai_tokens_with("original-refresh", Some(&label), async move {
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(rotated())
        })
        .await
    });
    started_rx.await.unwrap();
    (release_tx, task)
}

#[tokio::test]
async fn delayed_refresh_rejects_same_label_replacement_without_writing() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let label = codex::upsert_account(login("work", "original", "original-refresh")).unwrap();
    let (release, task) = delayed_refresh(label.clone()).await;
    codex::update_account_tokens(
        &label,
        "replacement-access",
        "replacement-refresh",
        None,
        Some("replacement".into()),
        Some(9000),
    )
    .unwrap();
    let path = crate::storage::jcode_dir()
        .unwrap()
        .join("openai-auth.json");
    let before = std::fs::read(&path).unwrap();
    release.send(()).unwrap();
    let error = task.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("login changed"));
    assert!(!error.contains("original-refresh"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let saved = codex::load_credentials_for_account(&label).unwrap();
    assert_eq!(saved.refresh_token, "replacement-refresh");
    assert_eq!(saved.account_id.as_deref(), Some("replacement"));
}

#[tokio::test]
async fn delayed_refresh_rejects_replaced_record_with_identical_grant() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let label = codex::upsert_account(login("work", "original", "original-refresh")).unwrap();
    let (release, task) = delayed_refresh(label.clone()).await;
    codex::remove_account(&label).unwrap();
    codex::upsert_account(login(&label, "original", "original-refresh")).unwrap();
    let path = crate::storage::jcode_dir()
        .unwrap()
        .join("openai-auth.json");
    let before = std::fs::read(&path).unwrap();
    release.send(()).unwrap();
    assert!(
        task.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("record was replaced")
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn delayed_refresh_follows_external_rename_not_reused_label() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let label = codex::upsert_account(login("work", "original", "original-refresh")).unwrap();
    let (release, task) = delayed_refresh(label.clone()).await;
    // Persisted external rename: do not migrate the in-process override.
    let mut auth = codex::load_auth_file().unwrap();
    auth.openai_accounts[0].label = "renamed-work".into();
    auth.active_openai_account = Some("renamed-work".into());
    auth.openai_accounts
        .push(login(&label, "replacement", "replacement-refresh"));
    codex::save_auth_file(&auth).unwrap();
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    let auth = codex::load_auth_file().unwrap();
    assert_eq!(auth.active_openai_account.as_deref(), Some("renamed-work"));
    assert_eq!(auth.openai_accounts.len(), 2);
    assert_eq!(auth.openai_accounts[0].label, "renamed-work");
    assert_eq!(auth.openai_accounts[0].refresh_token, "rotated-refresh");
    assert_eq!(
        auth.openai_accounts[0].account_id.as_deref(),
        Some("original")
    );
    assert_eq!(
        auth.openai_accounts[0].email.as_deref(),
        Some("original@example.invalid")
    );
    assert_eq!(auth.openai_accounts[1].refresh_token, "replacement-refresh");
}

#[tokio::test]
async fn delayed_refresh_normal_success_preserves_identity_and_default() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let label = codex::upsert_account(login("work", "original", "original-refresh")).unwrap();
    let (release, task) = delayed_refresh(label.clone()).await;
    release.send(()).unwrap();
    assert_eq!(task.await.unwrap().unwrap().access_token, "rotated-access");
    let auth = codex::load_auth_file().unwrap();
    assert_eq!(auth.active_openai_account.as_deref(), Some(label.as_str()));
    assert_eq!(auth.openai_accounts.len(), 1);
    let account = &auth.openai_accounts[0];
    assert_eq!(account.refresh_token, "rotated-refresh");
    assert_eq!(account.expires_at, Some(9000));
    assert_eq!(account.account_id.as_deref(), Some("original"));
    assert_eq!(account.email.as_deref(), Some("original@example.invalid"));
}

#[tokio::test]
async fn cancelled_caller_refresh_does_not_overwrite_replacement() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let label = codex::upsert_account(login("work", "original", "original-refresh")).unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let caller_label = label.clone();
    let caller = tokio::spawn(async move {
        run_refresh_transaction(async move {
            let result =
                refresh_openai_tokens_with("original-refresh", Some(&caller_label), async {
                    started_tx.send(()).unwrap();
                    release_rx.await.unwrap();
                    Ok(rotated())
                })
                .await;
            finished_tx.send(result.is_err()).unwrap();
            result
        })
        .await
    });
    started_rx.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    codex::update_account_tokens(
        &label,
        "replacement-access",
        "replacement-refresh",
        None,
        Some("replacement".into()),
        Some(9000),
    )
    .unwrap();
    release_tx.send(()).unwrap();
    assert!(finished_rx.await.unwrap());
    assert_eq!(
        codex::load_credentials_for_account(&label)
            .unwrap()
            .refresh_token,
        "replacement-refresh"
    );
}

#[tokio::test]
async fn changed_login_is_rejected_before_request_future_is_polled() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let label = codex::upsert_account(login("work", "replacement", "replacement-refresh")).unwrap();
    let polled = std::sync::atomic::AtomicBool::new(false);
    let result = refresh_openai_tokens_with("original-refresh", Some(&label), async {
        polled.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(rotated())
    })
    .await;
    assert!(!polled.load(std::sync::atomic::Ordering::SeqCst));
    assert!(result.unwrap_err().to_string().contains("login changed"));
    assert_eq!(
        codex::load_credentials_for_account(&label)
            .unwrap()
            .refresh_token,
        "replacement-refresh"
    );
}

#[tokio::test]
async fn external_refresh_does_not_create_a_saved_login() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let result = refresh_openai_tokens_with("external-refresh", None, async { Ok(rotated()) })
        .await
        .unwrap();
    assert_eq!(result.access_token, "rotated-access");
    assert!(
        !crate::storage::jcode_dir()
            .unwrap()
            .join("openai-auth.json")
            .exists()
    );
}

#[tokio::test]
async fn background_profile_hydration_during_refresh_keeps_rotated_tokens() {
    let _lock = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let mut account = login("work", "original", "original-refresh");
    account.account_id = None;
    account.email = None;
    let label = codex::upsert_account(account).unwrap();
    let (release, task) = delayed_refresh(label.clone()).await;
    codex::update_account_profile(&label, Some("hydrated@example.invalid".into())).unwrap();
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    let saved = codex::list_accounts().unwrap();
    assert_eq!(saved[0].refresh_token, "rotated-refresh");
    assert_eq!(saved[0].email.as_deref(), Some("hydrated@example.invalid"));
}

#[tokio::test]
async fn openai_refresh_cas_follows_the_transactional_account_rename_api() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let label =
        codex::upsert_account(login("work", "original-workspace", "original-refresh")).unwrap();
    let original = crate::auth::account_pins::openai_pin(&label).unwrap();
    refresh_openai_tokens_with("original-refresh", Some(&label), async {
        let renamed =
            crate::auth::account_pins::rename_saved_account("openai", &label, "Renamed Work")
                .unwrap();
        assert_eq!(renamed.record_id, original.record_id);
        Ok(rotated())
    })
    .await
    .unwrap();
    let (credentials, label) = crate::auth::account_pins::load_openai(&original).unwrap();
    assert_eq!(label, "Renamed Work");
    assert_eq!(credentials.access_token, "rotated-access");
    assert_eq!(credentials.refresh_token, "rotated-refresh");
    assert_eq!(
        credentials.account_id.as_deref(),
        Some("original-workspace")
    );
}

#[tokio::test]
async fn shared_grant_refresh_keeps_distinct_openai_records_and_grants() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for initiator in 0..2 {
        let mut original = login("first", "original", "original-refresh");
        original.record_id = Some(uuid::Uuid::new_v4().to_string());
        let mut alias = original.clone();
        alias.label = "second".into();
        alias.record_id = Some(uuid::Uuid::new_v4().to_string());
        let mut separate = original.clone();
        separate.label = "separate-grant".into();
        separate.record_id = Some(uuid::Uuid::new_v4().to_string());
        separate.refresh_token = "separate-refresh".into();
        let mut other_workspace = original.clone();
        other_workspace.label = "other-workspace".into();
        other_workspace.record_id = Some(uuid::Uuid::new_v4().to_string());
        other_workspace.account_id = Some("other-workspace".into());
        let before = codex::JcodeOpenAiAuthFile {
            openai_accounts: vec![original, alias, separate, other_workspace],
            active_openai_account: Some("first".into()),
        };
        codex::save_auth_file(&before).unwrap();
        let label = &before.openai_accounts[initiator].label;
        let pin = crate::auth::account_pins::openai_pin(label).unwrap();
        let polled = std::cell::Cell::new(false);
        let result = refresh_openai_pin_with("original-refresh", &pin, async {
            polled.set(true);
            Ok(rotated())
        })
        .await;
        assert!(
            polled.get(),
            "the actual request transaction must receive the rotated tokens"
        );
        assert!(result.is_ok(), "shared grant refresh failed: {result:?}");
        let saved = codex::load_auth_file().unwrap();
        assert_eq!(saved.active_openai_account, before.active_openai_account);
        assert_eq!(saved.openai_accounts.len(), before.openai_accounts.len());
        for (index, (saved, original)) in saved
            .openai_accounts
            .iter()
            .zip(&before.openai_accounts)
            .enumerate()
        {
            assert_eq!(saved.record_id, original.record_id);
            assert_eq!(saved.label, original.label);
            assert_eq!(saved.account_id, original.account_id);
            assert_eq!(saved.email, original.email);
            if index < 2 {
                assert_eq!(saved.access_token, "rotated-access");
                assert_eq!(saved.refresh_token, "rotated-refresh");
                assert_eq!(saved.expires_at, Some(9000));
            } else {
                assert_eq!(
                    serde_json::to_value(saved).unwrap(),
                    serde_json::to_value(original).unwrap()
                );
            }
        }
    }
}

#[tokio::test]
async fn shared_grant_sibling_cannot_replace_the_openai_refresh_initiator() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for remove in [false, true] {
        let label = codex::upsert_account(login("work", "original", "original-refresh")).unwrap();
        let mut auth = codex::load_auth_file().unwrap();
        let mut sibling = auth.openai_accounts[0].clone();
        sibling.label = "sibling".into();
        sibling.record_id = Some(uuid::Uuid::new_v4().to_string());
        auth.openai_accounts.push(sibling);
        codex::save_auth_file(&auth).unwrap();
        let path = crate::storage::jcode_dir()
            .unwrap()
            .join("openai-auth.json");
        let mut before = Vec::new();
        let result = refresh_openai_tokens_with("original-refresh", Some(&label), async {
            if remove {
                auth.openai_accounts.remove(0);
                auth.active_openai_account = Some("sibling".into());
            } else {
                auth.openai_accounts[0].record_id = Some(uuid::Uuid::new_v4().to_string());
            }
            codex::save_auth_file(&auth).unwrap();
            before = std::fs::read(&path).unwrap();
            Ok(rotated())
        })
        .await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("record was replaced")
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        codex::save_auth_file(&codex::JcodeOpenAiAuthFile::default()).unwrap();
    }
}
