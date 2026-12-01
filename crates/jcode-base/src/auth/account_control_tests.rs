//! Purpose: Verify account removal, login cancel, save failure and revocation outcomes against isolated credential stores.
//! Invariants: Every store path points at a sandbox temporary JCODE_HOME with fixture credentials only.
//! Outbound module/file tree:
//! crates/jcode-base/src/auth/account_control_tests.rs
//! ├── crates/jcode-base/src/auth/account_control.rs
//! ├── crates/jcode-base/src/auth/claude.rs
//! ├── crates/jcode-base/src/auth/codex.rs
//! ├── crates/jcode-base/src/auth/test_sandbox.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [test]
//! └── external: std [test]
use super::*;
use crate::auth::claude::AnthropicAccount;
use crate::auth::codex::OpenAiAccount;
use crate::auth::test_sandbox::AuthTestSandbox;

fn claude_account(label: &str, token: &str) -> AnthropicAccount {
    AnthropicAccount {
        label: label.into(),
        access: format!("fixture-access-{token}"),
        refresh: format!("fixture-refresh-{token}"),
        expires: 4_102_444_800_000,
        email: Some(format!("{token}@example.invalid")),
        subscription_type: None,
        scopes: Vec::new(),
    }
}

fn openai_account(label: &str) -> OpenAiAccount {
    OpenAiAccount {
        label: label.into(),
        access_token: "fixture-openai-access".into(),
        refresh_token: "fixture-openai-refresh".into(),
        id_token: None,
        account_id: Some("fixture-openai-id".into()),
        expires_at: None,
        email: None,
    }
}

fn store_bytes(name: &str) -> Vec<u8> {
    std::fs::read(crate::storage::jcode_dir().unwrap().join(name)).unwrap()
}

#[test]
fn removal_keeps_other_accounts_and_other_providers_byte_for_byte() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let first = crate::auth::claude::upsert_account(claude_account("", "one")).unwrap();
    let second = crate::auth::claude::upsert_account(claude_account("", "two")).unwrap();
    crate::auth::codex::upsert_account(openai_account("")).unwrap();
    let openai_before = store_bytes("openai-auth.json");

    let target = AccountTarget::new(AccountProvider::Claude, first.clone()).unwrap();
    let receipt = remove_local_credential(&target).unwrap();

    assert_eq!(receipt.local, LocalRemoval::Removed);
    assert_eq!(receipt.revocation, Revocation::Unsupported);
    assert!(receipt.summary().contains("not revoked"));
    let remaining = crate::auth::claude::list_accounts().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].label, second);
    assert_eq!(remaining[0].access, "fixture-access-two");
    assert_eq!(store_bytes("openai-auth.json"), openai_before);
}

#[test]
fn removal_of_missing_account_reports_not_found_and_changes_nothing() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    crate::auth::claude::upsert_account(claude_account("", "one")).unwrap();
    let before = store_bytes("auth.json");
    let target = AccountTarget::new(AccountProvider::Claude, "no-such-account").unwrap();
    let receipt = remove_local_credential(&target).unwrap();
    assert_eq!(receipt.local, LocalRemoval::NotFound);
    assert_eq!(receipt.revocation, Revocation::Unsupported);
    assert_eq!(store_bytes("auth.json"), before);
}

#[test]
fn explicit_account_is_required() {
    assert!(AccountTarget::new(AccountProvider::OpenAi, "  ").is_err());
}

#[test]
fn cancel_mid_login_leaves_old_credential() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let label = crate::auth::claude::upsert_account(claude_account("", "old")).unwrap();
    let before = store_bytes("auth.json");
    let target = AccountTarget::new(AccountProvider::Claude, label).unwrap();
    let pending = PendingLogin::begin(target, Duration::from_secs(60), Instant::now());
    assert_eq!(pending.cancel(), LoginOutcome::Cancelled);
    assert_eq!(store_bytes("auth.json"), before);
}

#[test]
fn failed_save_is_not_success_and_keeps_old_credential() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let label = crate::auth::claude::upsert_account(claude_account("", "old")).unwrap();
    let before = store_bytes("auth.json");
    let target = AccountTarget::new(AccountProvider::Claude, label).unwrap();
    let now = Instant::now();
    let pending = PendingLogin::begin(target, Duration::from_secs(60), now);
    let state = pending.state().to_string();
    let outcome = pending.complete(&state, now, |_| anyhow::bail!("disk full"));
    assert!(
        matches!(outcome, LoginOutcome::SaveFailed { ref error } if error.contains("disk full"))
    );
    assert_eq!(store_bytes("auth.json"), before);
}

#[test]
fn saved_only_after_real_write() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let target = AccountTarget::new(AccountProvider::Claude, "fresh").unwrap();
    let now = Instant::now();
    let pending = PendingLogin::begin(target.clone(), Duration::from_secs(60), now);
    let state = pending.state().to_string();
    let outcome = pending.complete(&state, now, |t| {
        crate::auth::claude::upsert_account(claude_account(&t.account, "new"))
    });
    let LoginOutcome::Saved {
        target: saved,
        stored_account,
    } = outcome
    else {
        panic!("expected Saved, got {outcome:?}");
    };
    assert_eq!(saved, target);
    let accounts = crate::auth::claude::list_accounts().unwrap();
    assert!(
        accounts
            .iter()
            .any(|a| a.label == stored_account && a.access == "fixture-access-new")
    );
}

#[test]
fn expired_or_mismatched_callback_never_saves() {
    let now = Instant::now();
    let target = AccountTarget::new(AccountProvider::OpenAi, "acct").unwrap();
    let late = PendingLogin::begin(target.clone(), Duration::from_secs(1), now);
    let state = late.state().to_string();
    let outcome = late.complete(&state, now + Duration::from_secs(2), |_| {
        panic!("must not save")
    });
    assert_eq!(outcome, LoginOutcome::Expired);

    let forged = PendingLogin::begin(target.clone(), Duration::from_secs(60), now);
    let outcome = forged.complete("forged", now, |_| panic!("must not save"));
    assert_eq!(outcome, LoginOutcome::StateMismatch);

    let capped = PendingLogin::begin(target, Duration::from_secs(86_400), now);
    let state = capped.state().to_string();
    let outcome = capped.complete(
        &state,
        now + MAX_CALLBACK_TTL + Duration::from_secs(1),
        |_| panic!("must not save"),
    );
    assert_eq!(outcome, LoginOutcome::Expired);
}
