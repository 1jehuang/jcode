use super::tests::{TestHome, openai_account};
use super::*;

fn saved(provider: &str, name: &str) -> String {
    if provider == "openai" {
        openai_account(name, name)
    } else {
        claude::upsert_account(claude::AnthropicAccount {
            record_id: None,
            label: name.into(),
            access: format!("{name}-access"),
            refresh: format!("{name}-refresh"),
            expires: i64::MAX,
            email: Some(format!("{name}@example.test")),
            subscription_type: None,
            scopes: vec![],
        })
        .unwrap()
    }
}
fn rename(provider: &str, old: &str, new: &str) -> Result<()> {
    if provider == "openai" {
        codex::rename_account(old, new)
    } else {
        claude::rename_account(old, new)
    }
}
fn pin(provider: &str, label: &str) -> AccountPin {
    if provider == "openai" {
        openai_pin(label)
    } else {
        claude_pin(label)
    }
    .unwrap()
}
fn resolve(provider: &str, pin: &AccountPin) -> String {
    if provider == "openai" {
        resolve_openai(pin)
    } else {
        resolve_claude(pin)
    }
    .unwrap()
}
fn bytes(provider: &str) -> Vec<u8> {
    let name = if provider == "openai" {
        "openai-auth.json"
    } else {
        "auth.json"
    };
    std::fs::read(crate::storage::jcode_dir().unwrap().join(name)).unwrap()
}

#[test]
fn rename_keeps_identity_credentials_default_and_selected_override() {
    let _home = TestHome::new();
    for provider in ["claude", "openai"] {
        let original = saved(provider, "original");
        let other = saved(provider, "other");
        let expected = pin(provider, &original);
        super::super::account_store::set_runtime_active_override(provider, Some(original.clone()));
        rename(provider, &original, "Work Account").unwrap();
        let renamed = pin(provider, "Work Account");
        assert_eq!(renamed.identity, expected.identity);
        assert_eq!(renamed.record_id, expected.record_id);
        assert_eq!(resolve(provider, &expected), "Work Account");
        assert_eq!(
            super::super::account_store::runtime_active_override(provider).as_deref(),
            Some("Work Account")
        );
        let value: serde_json::Value = serde_json::from_slice(&bytes(provider)).unwrap();
        let (accounts, active, access, refresh) = if provider == "openai" {
            (
                "openai_accounts",
                "active_openai_account",
                "access_token",
                "refresh_token",
            )
        } else {
            (
                "anthropic_accounts",
                "active_anthropic_account",
                "access",
                "refresh",
            )
        };
        assert_eq!(value[active], "Work Account");
        assert_eq!(value[accounts][0][access], "original-access");
        assert_eq!(value[accounts][0][refresh], "original-refresh");
        super::super::account_store::set_runtime_active_override(provider, Some(other.clone()));
        rename(provider, "Work Account", "Renamed Again").unwrap();
        assert_eq!(
            super::super::account_store::runtime_active_override(provider).as_deref(),
            Some(other.as_str()),
            "a later selection must not be overwritten"
        );
        let replacement = saved(provider, "replacement");
        if provider == "openai" {
            let mut auth = codex::load_auth_file().unwrap();
            auth.openai_accounts
                .iter_mut()
                .find(|account| account.label == replacement)
                .unwrap()
                .label = original.clone();
            codex::save_auth_file(&auth).unwrap();
        } else {
            let mut auth = claude::load_auth_file().unwrap();
            auth.anthropic_accounts
                .iter_mut()
                .find(|account| account.label == replacement)
                .unwrap()
                .label = original.clone();
            claude::save_auth_file(&auth).unwrap();
        }
        assert_eq!(
            resolve(provider, &expected),
            "Renamed Again",
            "reuse of the old label must not redirect the old pin"
        );
    }
}

#[test]
fn rename_validation_collision_and_missing_names_preserve_the_exact_store() {
    let _home = TestHome::new();
    for provider in ["claude", "openai"] {
        let first = saved(provider, "first");
        let other = saved(provider, "other");
        let before = bytes(provider);
        for new in [
            String::new(),
            "default".into(),
            "main".into(),
            format!("{provider}-0"),
            format!("{provider}-9999999999999999999999999999999999999"),
            "bad:name".into(),
            "work@example.com".into(),
            "two@names".into(),
            "bad\nname".into(),
            "bad\0name".into(),
            "x".repeat(257),
            other,
        ] {
            assert!(
                rename(provider, &first, &new).is_err(),
                "{provider}: {new:?}"
            );
            assert_eq!(bytes(provider), before);
        }
        assert!(rename(provider, "missing", "new name").is_err());
        assert_eq!(bytes(provider), before);
        rename(provider, &first, &first).unwrap();
        assert_eq!(bytes(provider), before);
    }
}

#[test]
fn invalid_shared_rename_does_not_migrate_or_write_legacy_credentials() {
    let _home = TestHome::new();
    let path = crate::storage::jcode_dir().unwrap().join("auth.json");
    crate::storage::write_json_secret(&path, &serde_json::json!({
        "anthropic_accounts":[{"label":"claude-otter","access":"fixture-access","refresh":"fixture-refresh","expires":i64::MAX}],
        "active_anthropic_account":"claude-otter"
    })).unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(rename_saved_account("claude", "claude-otter", "bad:name").is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn rename_preserves_pool_policy_order_and_replaces_stale_destination_policy() {
    use super::super::account_pool::{AccountPool, account_key};
    let _home = TestHome::new();
    for provider in ["claude", "openai"] {
        for excluded in [false, true] {
            let original = saved(provider, "policy-source");
            let old = account_key(provider, Some(&original));
            let name = format!("Policy {provider} {excluded}");
            let new = account_key(provider, Some(&name));
            let mut pool = AccountPool {
                members: vec!["before".into(), old.clone(), "after".into(), new.clone()],
                excluded: if excluded {
                    vec![old.clone()]
                } else {
                    vec![new.clone()]
                },
                ..Default::default()
            };
            pool.set_priority(&old, 7);
            pool.set_priority(&new, 99);
            pool.save().unwrap();
            let expected = pin(provider, &original);
            let renamed = rename_saved_account(provider, &original, &name).unwrap();
            assert_eq!(renamed.record_id, expected.record_id);
            assert_eq!(resolve(provider, &expected), name);
            let pool = AccountPool::load();
            assert_eq!(pool.members, ["before", &new, "after"]);
            assert_eq!(
                pool.excluded,
                if excluded { vec![new.clone()] } else { vec![] }
            );
            assert_eq!(pool.priority(&new), 7);
            assert!(!pool.priorities.contains_key(&old));
            assert_eq!(pool.is_member(&new, true), !excluded);
        }
    }
}

#[test]
fn rename_rejects_unreadable_pool_without_changing_credentials_or_selection() {
    let _home = TestHome::new();
    let path = crate::storage::jcode_dir()
        .unwrap()
        .join("account-pool.json");
    for provider in ["claude", "openai"] {
        let original = saved(provider, "pool-error-source");
        super::super::account_store::set_runtime_active_override(provider, Some(original.clone()));
        let before = bytes(provider);
        for malformed in [false, true] {
            if malformed {
                std::fs::write(&path, b"invalid-json").unwrap();
            } else {
                std::fs::create_dir(&path).unwrap();
            }
            assert!(rename_saved_account(provider, &original, "Rejected Name").is_err());
            assert_eq!(bytes(provider), before);
            assert_eq!(
                super::super::account_store::runtime_active_override(provider),
                Some(original.clone())
            );
            if malformed {
                assert_eq!(std::fs::read(&path).unwrap(), b"invalid-json");
                std::fs::remove_file(&path).unwrap();
            } else {
                assert!(path.is_dir());
                std::fs::remove_dir(&path).unwrap();
            }
        }
    }
}

#[test]
fn rename_restores_exact_pool_bytes_when_credential_commit_fails() {
    let _home = TestHome::new();
    let path = crate::storage::jcode_dir()
        .unwrap()
        .join("account-pool.json");
    let before = b"{\n\"members\":[\"openai:original\"],\"excluded\":[],\"priorities\":{\"openai:original\":7}}\n";
    std::fs::write(&path, before).unwrap();
    let result =
        super::super::account_pool::save_renamed_account("openai", "original", "new", || {
            assert_eq!(
                super::super::account_pool::AccountPool::load().members,
                ["openai:original", "openai:new"]
            );
            anyhow::bail!("credential commit rejected")
        });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("credential commit rejected")
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

fn rename_interruption_cases(provider: &str) {
    use super::super::{
        account_pool::{AccountPool, account_key},
        account_store,
    };
    const BOUNDARY: &str = "JCODE_TEST_ACCOUNT_RENAME_BOUNDARY";
    const RENAMED: &str = "Interrupted Rename";
    if let Ok(boundary) = jcode_env::var(BOUNDARY) {
        let old = if provider == "claude" {
            claude::list_accounts().unwrap()[0].label.clone()
        } else {
            codex::list_accounts().unwrap()[0].label.clone()
        };
        if boundary == "before-policy" {
            std::process::exit(87);
        }
        super::super::account_pool::save_renamed_account(provider, &old, RENAMED, || {
            if boundary == "staged" {
                std::process::exit(87);
            }
            if provider == "claude" {
                let mut auth = claude::load_auth_file()?;
                account_store::rename_account(
                    &mut auth.anthropic_accounts,
                    &mut auth.active_anthropic_account,
                    &old,
                    RENAMED,
                    |account| &account.label,
                    |account, label| account.label = label,
                )?;
                claude::save_auth_file(&auth)?;
            } else {
                let mut auth = codex::load_auth_file()?;
                account_store::rename_account(
                    &mut auth.openai_accounts,
                    &mut auth.active_openai_account,
                    &old,
                    RENAMED,
                    |account| &account.label,
                    |account, label| account.label = label,
                )?;
                codex::save_auth_file(&auth)?;
            }
            assert_eq!(boundary, "committed");
            std::process::exit(87);
        })
        .unwrap();
        panic!("interruption boundary was not reached");
    }
    for boundary in ["before-policy", "staged", "committed"] {
        let _home = TestHome::new();
        let original = saved(provider, "consent-source");
        let expected = pin(provider, &original);
        let old = account_key(provider, Some(&original));
        let new = account_key(provider, Some(RENAMED));
        let mut pool = AccountPool {
            members: vec!["before".into(), old.clone(), "after".into()],
            excluded: vec![old.clone()],
            ..Default::default()
        };
        pool.set_priority(&old, 7);
        pool.save().unwrap();
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("auth::account_pins::rename_tests::rename_interruption_{provider}"),
                "--nocapture",
            ])
            .env(BOUNDARY, boundary)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(87),
            "{boundary}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let existing = if boundary == "committed" {
            RENAMED
        } else {
            &original
        };
        assert_eq!(resolve(provider, &expected), existing);
        assert_eq!(pin(provider, existing).record_id, expected.record_id);
        let key = account_key(provider, Some(existing));
        let pool = AccountPool::load();
        assert!(
            !pool.is_member(&key, true),
            "{provider}/{boundary}: excluded login became eligible"
        );
        assert_eq!(pool.priority(&key), 7);
        let visible = vec![
            ("before".into(), true),
            (key.clone(), true),
            ("after".into(), true),
        ];
        assert_eq!(
            pool.partition(&visible),
            (vec!["before", "after"], vec![key.as_str()])
        );
        if boundary == "staged" {
            assert!(pool.excluded.contains(&old));
            assert!(pool.excluded.contains(&new));
        }
    }
}

#[test]
fn rename_interruption_claude() {
    rename_interruption_cases("claude");
}

#[test]
fn rename_interruption_openai() {
    rename_interruption_cases("openai");
}

#[cfg(unix)]
fn post_commit_cleanup_failure_keeps_selection(provider: &'static str) {
    use super::super::{
        account_pool::{AccountPool, account_key},
        account_store,
    };
    let _home = TestHome::new();
    let original = saved(provider, "cleanup-source");
    let expected = pin(provider, &original);
    account_store::set_runtime_active_override(provider, Some(original.clone()));
    let old = account_key(provider, Some(&original));
    let new = account_key(provider, Some("Cleanup Deferred"));
    let mut pool = AccountPool {
        excluded: vec![old.clone()],
        ..Default::default()
    };
    pool.set_priority(&old, 7);
    pool.save().unwrap();
    let home = crate::storage::jcode_dir().unwrap();
    let permissions = std::fs::metadata(&home).unwrap().permissions();
    let fault = jcode_env::EnvVarGuard::set("JCODE_TEST_ACCOUNT_RENAME_CLEANUP_FAILURE", "1");
    let result = rename(provider, &original, "Cleanup Deferred");
    std::fs::set_permissions(&home, permissions).unwrap();
    drop(fault);
    assert_eq!(resolve(provider, &expected), "Cleanup Deferred");
    assert_eq!(
        pin(provider, "Cleanup Deferred").record_id,
        expected.record_id
    );
    let pool = AccountPool::load();
    assert!(
        pool.excluded.contains(&old),
        "cleanup must actually have failed"
    );
    assert!(pool.excluded.contains(&new));
    assert!(!pool.is_member(&new, true));
    assert_eq!(pool.priority(&new), 7);
    assert!(
        result.is_ok(),
        "credential commit succeeded but rename returned {result:?}; selected={:?}",
        account_store::runtime_active_override(provider)
    );
    assert_eq!(
        account_store::runtime_active_override(provider).as_deref(),
        Some("Cleanup Deferred")
    );
}

#[cfg(unix)]
#[test]
fn post_commit_pool_cleanup_failure_keeps_claude_selection() {
    post_commit_cleanup_failure_keeps_selection("claude");
}

#[cfg(unix)]
#[test]
fn post_commit_pool_cleanup_failure_keeps_openai_selection() {
    post_commit_cleanup_failure_keeps_selection("openai");
}
