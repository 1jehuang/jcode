use super::*;
use std::ffi::OsString;

#[test]
fn subscription_type_comes_from_account_scoped_jwt_claims() {
    for plan in ["pro", "promax", "team", "future-plan"] {
        let payload =
            serde_json::json!({"https://api.openai.com/auth": {"chatgpt_plan_type": plan}});
        let token = format!(
            "header.{}.signature",
            URL_SAFE_NO_PAD.encode(payload.to_string())
        );
        assert_eq!(extract_subscription_type(&token).as_deref(), Some(plan));
    }
    for token in [
        "opaque-token",
        "header.e30.signature",
        "header.invalid.signature",
    ] {
        assert_eq!(extract_subscription_type(token), None);
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = jcode_env::var_os(key);
        crate::env::set_var(key, value);
        Self { key, previous }
    }

    fn set_path(key: &'static str, value: &std::path::Path) -> Self {
        let previous = jcode_env::var_os(key);
        crate::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            crate::env::set_var(self.key, previous);
        } else {
            crate::env::remove_var(self.key);
        }
    }
}

#[test]
fn auth_file_with_oauth_tokens() {
    let json = r#"{
        "tokens": {
            "access_token": "at_openai_123",
            "refresh_token": "rt_openai_456",
            "id_token": "header.payload.signature",
            "account_id": "acct_789",
            "expires_at": 9999999999999
        }
    }"#;
    let file: LegacyAuthFile = serde_json::from_str(json).unwrap();
    let tokens = file.tokens.unwrap();
    assert_eq!(tokens.access_token, "at_openai_123");
    assert_eq!(tokens.refresh_token, "rt_openai_456");
    assert_eq!(
        tokens.id_token,
        Some("header.payload.signature".to_string())
    );
    assert_eq!(tokens.account_id, Some("acct_789".to_string()));
    assert_eq!(tokens.expires_at, Some(9999999999999));
}

#[test]
fn auth_file_with_api_key_only() {
    let json = r#"{
        "OPENAI_API_KEY": "sk-test-key-123"
    }"#;
    let file: LegacyAuthFile = serde_json::from_str(json).unwrap();
    assert!(file.tokens.is_none());
    assert_eq!(file.api_key, Some("sk-test-key-123".to_string()));
}

#[test]
fn auth_file_minimal_tokens() {
    let json = r#"{
        "tokens": {
            "access_token": "at",
            "refresh_token": "rt"
        }
    }"#;
    let file: LegacyAuthFile = serde_json::from_str(json).unwrap();
    let tokens = file.tokens.unwrap();
    assert_eq!(tokens.access_token, "at");
    assert!(tokens.id_token.is_none());
    assert!(tokens.account_id.is_none());
    assert!(tokens.expires_at.is_none());
}

#[test]
fn decode_jwt_payload_valid() {
    let payload = serde_json::json!({
        "sub": "user123",
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_abc"
        }
    });
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let token = format!("header.{}.signature", payload_b64);

    let decoded = decode_jwt_payload(&token).unwrap();
    assert_eq!(decoded["sub"], "user123");
}

fn jwt_with_exp(exp_secs: i64) -> String {
    let payload = serde_json::json!({ "exp": exp_secs });
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    format!("header.{}.signature", payload_b64)
}

#[tokio::test]
async fn import_checks_only_the_approved_source_without_rotating_or_billing() -> Result<()> {
    use crate::external_auth::{
        pending_external_auth_review_candidates, run_external_auth_auto_import_candidates,
    };
    for shared in [false, true] {
        for (refresh, expiry, usable) in [
            ("already-used", 1, false),
            ("replacement", 1, true),
            ("already-used", 4_102_444_800, true),
        ] {
            let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
            let _api = EnvVarGuard::set("OPENAI_API_KEY", "unrelated-key");
            let _legacy = jcode_env::EnvVarGuard::remove(ALLOW_LEGACY_AUTH_ENV);
            let _trust = jcode_env::EnvVarGuard::remove("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
            crate::auth::refresh_state::record_permanent_rejection(
                "openai",
                "already-used",
                "refresh_token_reused",
            )?;
            let (path, data) = if shared {
                // An unrelated working login must not validate the shared file.
                upsert_account_from_tokens(
                    "openai-1",
                    "unrelated-access",
                    "saved",
                    None,
                    Some(4_102_444_800_000),
                )?;
                (
                    crate::auth::external::ExternalAuthSource::Pi.path()?,
                    serde_json::json!({
                        "openai-codex": {"type":"oauth", "access":"shared-access", "refresh":refresh, "expires":expiry * 1000}
                    }),
                )
            } else {
                (
                    legacy_auth_file_path()?,
                    serde_json::json!({
                        "OPENAI_API_KEY":"metered-key",
                        "tokens": {"access_token":jwt_with_exp(expiry), "refresh_token":refresh}
                    }),
                )
            };
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, data.to_string())?;
            let candidates = pending_external_auth_review_candidates()?;
            let index = candidates.iter().position(|c| c.path() == path).unwrap();
            let outcome = run_external_auth_auto_import_candidates(&candidates, &[index]).await?;
            assert_eq!(outcome.imported, usize::from(usable), "{outcome:?}");
            assert_eq!(
                outcome.imported_auth_labels.contains(&("openai", "import")),
                usable
            );
            assert_eq!(
                pending_external_auth_review_candidates()?
                    .iter()
                    .any(|c| c.path() == path),
                !usable
            );
            assert_eq!(std::fs::read_to_string(&path)?, data.to_string());
            if !usable {
                assert!(outcome.messages[0].contains("/login openai"));
                assert!(!outcome.messages[0].contains(refresh));
            } else if !shared {
                assert_eq!(load_credentials()?.refresh_token, refresh);
                assert_eq!(load_api_key_credentials()?.access_token, "unrelated-key");
            }
        }
    }
    Ok(())
}

#[test]
fn import_requires_consent_and_can_still_select_an_api_key_only_file() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _allow = jcode_env::EnvVarGuard::remove(ALLOW_LEGACY_AUTH_ENV);
    let _trust = jcode_env::EnvVarGuard::remove("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
    let path = legacy_auth_file_path()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, r#"{"OPENAI_API_KEY":"explicit-key"}"#)?;
    assert!(credentials_for_import(None).is_err());
    trust_legacy_auth_for_future_use()?;
    let imported = credentials_for_import(None)?;
    assert!(imported.refresh_token.is_empty());
    assert_eq!(imported.access_token, "explicit-key");
    Ok(())
}

#[test]
fn unreadable_subscription_store_cannot_silently_enable_metered_access() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _api = EnvVarGuard::set("OPENAI_API_KEY", "explicit-only");
    std::fs::write(jcode_auth_path()?, "not json")?;
    assert!(load_credentials().is_err());
    assert_eq!(load_api_key_credentials()?.access_token, "explicit-only");
    Ok(())
}

#[test]
fn a_rejected_saved_login_does_not_select_a_metered_key_or_bind_an_external_refresh() -> Result<()>
{
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _api = EnvVarGuard::set("OPENAI_API_KEY", "explicit-only");
    let label = upsert_account_from_tokens("openai-1", "expired", "used", None, Some(1))?;
    crate::auth::refresh_state::record_permanent_rejection(
        "openai",
        "used",
        "refresh_token_reused",
    )?;
    assert_eq!(load_credentials()?.refresh_token, "used");
    assert_eq!(load_api_key_credentials()?.access_token, "explicit-only");
    assert_eq!(label_for_refresh_token("used")?, Some(label));
    assert_eq!(label_for_refresh_token("different")?, None);
    Ok(())
}

#[test]
fn expires_at_from_access_token_reads_exp_claim_as_millis() {
    // The Codex `auth.json` stores no `expires_at`; we recover it from the
    // access-token JWT `exp` (seconds) and report it in millis.
    let token = jwt_with_exp(1_780_000_000);
    assert_eq!(
        expires_at_from_access_token(&token),
        Some(1_780_000_000_000)
    );
}

#[test]
fn expires_at_from_access_token_handles_missing_exp_and_garbage() {
    let no_exp = {
        let payload = serde_json::json!({ "sub": "u" });
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        format!("header.{}.signature", payload_b64)
    };
    assert_eq!(expires_at_from_access_token(&no_exp), None);
    assert_eq!(expires_at_from_access_token("not-a-jwt"), None);
    assert_eq!(expires_at_from_access_token(""), None);
}

#[test]
fn legacy_tokens_without_expiry_recover_expires_at_from_jwt() {
    // Reproduces the onboarding bug: the imported Codex token carries no
    // explicit `expires_at`, so we must derive it from the JWT so jcode can
    // refresh proactively instead of sending a dead token and forcing /login.
    let tokens = LegacyTokens {
        access_token: jwt_with_exp(1_780_000_000),
        refresh_token: "rt_example".to_string(),
        id_token: None,
        account_id: Some("acct".to_string()),
        expires_at: None,
    };
    let creds = credentials_from_legacy_tokens(&tokens);
    assert_eq!(creds.expires_at, Some(1_780_000_000_000));
}

#[test]
fn explicit_expires_at_takes_precedence_over_jwt() {
    let tokens = LegacyTokens {
        access_token: jwt_with_exp(1_780_000_000),
        refresh_token: "rt_example".to_string(),
        id_token: None,
        account_id: None,
        expires_at: Some(9_999_999_999_000),
    };
    let creds = credentials_from_legacy_tokens(&tokens);
    assert_eq!(creds.expires_at, Some(9_999_999_999_000));
}

#[test]
fn extract_account_id_from_jwt() {
    let payload = serde_json::json!({
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_test_123"
        }
    });
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let token = format!("header.{}.signature", payload_b64);

    assert_eq!(
        extract_account_id(&token),
        Some("acct_test_123".to_string())
    );
}

#[test]
fn extract_email_from_jwt() {
    let payload = serde_json::json!({
        "email": "user@example.com"
    });
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let token = format!("header.{}.signature", payload_b64);

    assert_eq!(extract_email(&token), Some("user@example.com".to_string()));
}

#[test]
fn load_credentials_falls_back_to_env_api_key() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("OPENAI_API_KEY", "sk-env-test");
    set_active_account_override(None);

    let creds = load_credentials().unwrap();
    assert_eq!(creds.access_token, "sk-env-test");
    assert!(creds.refresh_token.is_empty());
    assert!(creds.id_token.is_none());
    assert!(creds.expires_at.is_none());
}

#[test]
fn multi_account_active_switch_works() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    set_active_account_override(None);

    let personal = upsert_account(OpenAiAccount {
        record_id: None,
        label: "personal".to_string(),
        access_token: "at_personal".to_string(),
        refresh_token: "rt_personal".to_string(),
        id_token: None,
        account_id: Some("acct_personal".to_string()),
        expires_at: Some(10),
        email: Some("personal@example.com".to_string()),
    })
    .unwrap();
    let work = upsert_account(OpenAiAccount {
        record_id: None,
        label: "work".to_string(),
        access_token: "at_work".to_string(),
        refresh_token: "rt_work".to_string(),
        id_token: None,
        account_id: Some("acct_work".to_string()),
        expires_at: Some(20),
        email: Some("work@example.com".to_string()),
    })
    .unwrap();

    assert_eq!(active_account_label().as_deref(), Some(personal.as_str()));
    set_active_account(&work).unwrap();
    assert_eq!(active_account_label().as_deref(), Some(work.as_str()));

    let creds = load_credentials().unwrap();
    assert_eq!(creds.access_token, "at_work");
    assert_eq!(creds.account_id.as_deref(), Some("acct_work"));
}

#[test]
fn load_auth_file_migrates_legacy_codex_tokens() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    set_active_account_override(None);

    let legacy_path = temp
        .path()
        .join("external")
        .join(".codex")
        .join("auth.json");
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_path,
        r#"{
            "tokens": {
                "access_token": "at_legacy",
                "refresh_token": "rt_legacy",
                "account_id": "acct_legacy",
                "expires_at": 1234
            }
        }"#,
    )
    .unwrap();

    let auth = load_auth_file().unwrap();
    assert!(auth.openai_accounts.is_empty());
    assert!(auth.active_openai_account.is_none());
    assert!(
        legacy_path.exists(),
        "expected legacy Codex auth file to remain untouched"
    );
}

#[test]
fn load_credentials_ignores_legacy_oauth_without_consent() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    set_active_account_override(None);

    let legacy_path = temp
        .path()
        .join("external")
        .join(".codex")
        .join("auth.json");
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_path,
        r#"{
            "tokens": {
                "access_token": "at_legacy",
                "refresh_token": "rt_legacy",
                "account_id": "acct_legacy",
                "expires_at": 1234
            },
            "OPENAI_API_KEY": "sk-legacy"
        }"#,
    )
    .unwrap();

    let err = load_credentials().unwrap_err();
    assert!(
        err.to_string()
            .contains("No OpenAI tokens or API key found"),
        "unexpected error: {err:#}"
    );

    let legacy: LegacyAuthFile =
        serde_json::from_str(&std::fs::read_to_string(&legacy_path).unwrap()).unwrap();
    assert!(legacy.tokens.is_some());
    assert_eq!(legacy.api_key.as_deref(), Some("sk-legacy"));
}

#[test]
fn load_credentials_reads_legacy_oauth_when_allowed() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let _allow = EnvVarGuard::set(ALLOW_LEGACY_AUTH_ENV, "1");
    set_active_account_override(None);

    let legacy_path = temp
        .path()
        .join("external")
        .join(".codex")
        .join("auth.json");
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_path,
        r#"{
            "tokens": {
                "access_token": "at_legacy",
                "refresh_token": "rt_legacy",
                "account_id": "acct_legacy",
                "expires_at": 9999999999999
            }
        }"#,
    )
    .unwrap();

    let creds = load_credentials().unwrap();
    assert_eq!(creds.access_token, "at_legacy");
    assert_eq!(creds.refresh_token, "rt_legacy");
    assert!(
        legacy_path.exists(),
        "legacy auth file should remain in place"
    );
}

#[cfg(unix)]
#[test]
fn load_credentials_reads_legacy_oauth_without_changing_external_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let _allow = EnvVarGuard::set(ALLOW_LEGACY_AUTH_ENV, "1");
    set_active_account_override(None);

    let legacy_path = temp
        .path()
        .join("external")
        .join(".codex")
        .join("auth.json");
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_path,
        r#"{
            "tokens": {
                "access_token": "at_legacy",
                "refresh_token": "rt_legacy",
                "account_id": "acct_legacy",
                "expires_at": 4102444800000
            }
        }"#,
    )
    .unwrap();
    std::fs::set_permissions(
        legacy_path.parent().unwrap(),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::set_permissions(&legacy_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let creds = load_credentials().expect("load legacy oauth");
    assert_eq!(creds.access_token, "at_legacy");

    let dir_mode = std::fs::metadata(legacy_path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let file_mode = std::fs::metadata(&legacy_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o755);
    assert_eq!(file_mode, 0o644);
}

#[test]
fn load_auth_file_preserves_existing_named_labels() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    set_active_account_override(None);

    let auth_path = temp.path().join("openai-auth.json");
    std::fs::write(
        &auth_path,
        r#"{
            "openai_accounts": [
                {
                    "label": "personal",
                    "access_token": "at_personal",
                    "refresh_token": "rt_personal"
                },
                {
                    "label": "work",
                    "access_token": "at_work",
                    "refresh_token": "rt_work"
                }
            ],
            "active_openai_account": "work"
        }"#,
    )
    .unwrap();

    let auth = load_auth_file().unwrap();
    assert_eq!(
        auth.openai_accounts
            .iter()
            .map(|account| account.label.as_str())
            .collect::<Vec<_>>(),
        vec!["personal", "work"]
    );
    assert_eq!(auth.active_openai_account.as_deref(), Some("work"));
}

#[test]
fn serving_account_label_follows_credentials_not_active_login() {
    let account = |label: &str, access: &str, refresh: &str, id: &str| OpenAiAccount {
        record_id: None,
        label: label.into(),
        access_token: access.into(),
        refresh_token: refresh.into(),
        id_token: None,
        account_id: Some(id.into()),
        expires_at: None,
        email: None,
    };
    let accounts = vec![
        account("otter", "a-otter", "r-otter", "acct-team"),
        account("fox", "a-fox", "r-fox", "acct-personal"),
    ];
    let creds = |access: &str, refresh: &str, id: Option<&str>| CodexCredentials {
        access_token: access.into(),
        refresh_token: refresh.into(),
        id_token: None,
        account_id: id.map(str::to_string),
        expires_at: None,
    };

    assert_eq!(
        account_label_for_credentials(&accounts, &creds("a-otter", "x", None)).as_deref(),
        Some("otter")
    );
    assert_eq!(
        account_label_for_credentials(&accounts, &creds("stale", "r-fox", None)).as_deref(),
        Some("fox")
    );
    // Both tokens rotated since load: the stable account id still identifies it.
    assert_eq!(
        account_label_for_credentials(&accounts, &creds("old", "old", Some("acct-team")))
            .as_deref(),
        Some("otter")
    );
    assert_eq!(
        account_label_for_credentials(&accounts, &creds("", "", None)),
        None
    );

    // An account id shared by two logins is ambiguous, never a guess.
    let mut shared = accounts.clone();
    shared.push(account("otter-2", "a2", "r2", "acct-team"));
    assert_eq!(
        account_label_for_credentials(&shared, &creds("old", "old", Some("acct-team"))),
        None
    );
}
