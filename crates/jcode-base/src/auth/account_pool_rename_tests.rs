use super::*;
use crate::auth::{account_pins, claude, codex};

fn saved(provider: &str, name: &str) -> String {
    if provider == "openai" {
        account_pins::tests::openai_account(name, name)
    } else {
        claude::upsert_account(claude::AnthropicAccount {
            record_id: None,
            label: name.into(),
            access: format!("{name}-access"),
            refresh: format!("{name}-refresh"),
            expires: i64::MAX,
            email: None,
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

fn auth_path(provider: &str) -> PathBuf {
    crate::storage::jcode_dir()
        .unwrap()
        .join(if provider == "openai" {
            "openai-auth.json"
        } else {
            "auth.json"
        })
}

#[test]
fn actual_renames_preserve_pool_exclusions_membership_order_priority_and_record() {
    let _home = account_pins::tests::TestHome::new();
    for provider in ["claude", "openai"] {
        let label = saved(provider, "original");
        let old = account_key(provider, Some(&label));
        let new = account_key(provider, Some("Work Account"));
        for excluded in [false, true] {
            let original = AccountPool {
                members: if excluded {
                    vec!["before".into(), "after".into(), new.clone()]
                } else {
                    vec!["before".into(), old.clone(), "after".into(), new.clone()]
                },
                excluded: if excluded {
                    vec![old.clone()]
                } else {
                    vec![new.clone()]
                },
                priorities: BTreeMap::from([
                    (old.clone(), 7),
                    (new.clone(), 99),
                    ("other".into(), 5),
                ]),
            };
            original.save().unwrap();
            let before: serde_json::Value =
                crate::storage::read_json(&auth_path(provider)).unwrap();
            super::super::account_store::set_runtime_active_override(provider, Some(label.clone()));
            rename(provider, &label, " Work Account ").unwrap();
            let pool = AccountPool::load();
            assert_eq!(
                pool.members,
                if excluded {
                    vec!["before", "after"]
                } else {
                    vec!["before", &new, "after"]
                }
            );
            assert_eq!(pool.is_member(&new, true), !excluded);
            assert_eq!(
                pool.excluded,
                if excluded { vec![new.clone()] } else { vec![] }
            );
            assert_eq!(
                pool.priorities,
                BTreeMap::from([(new.clone(), 7), ("other".into(), 5)])
            );
            let after: serde_json::Value = crate::storage::read_json(&auth_path(provider)).unwrap();
            let (rows, active) = if provider == "openai" {
                ("openai_accounts", "active_openai_account")
            } else {
                ("anthropic_accounts", "active_anthropic_account")
            };
            let mut expected = before[rows][0].clone();
            expected["label"] = "Work Account".into();
            assert_eq!(after[rows][0], expected);
            assert_eq!(after[active], "Work Account");
            assert_eq!(
                super::super::account_store::runtime_active_override(provider).as_deref(),
                Some("Work Account")
            );
            rename(provider, "Work Account", &label).unwrap();
        }
    }
}

#[test]
fn unplaced_renames_keep_defaults_without_inheriting_stale_destination_settings() {
    let _home = account_pins::tests::TestHome::new();
    for provider in ["claude", "openai"] {
        let label = saved(provider, "original");
        rename(provider, &label, "First Rename").unwrap();
        assert!(!path().unwrap().exists());
        let new = account_key(provider, Some("Second Rename"));
        AccountPool {
            excluded: vec![new.clone()],
            priorities: BTreeMap::from([(new.clone(), 99)]),
            ..Default::default()
        }
        .save()
        .unwrap();
        rename(provider, "First Rename", "Second Rename").unwrap();
        assert_eq!(AccountPool::load(), AccountPool::default());
        assert!(AccountPool::load().is_member(&new, true));
        std::fs::remove_file(path().unwrap()).unwrap();
    }
}

#[test]
fn rejected_renames_and_corrupt_pool_preserve_both_files() {
    let _home = account_pins::tests::TestHome::new();
    for provider in ["claude", "openai"] {
        let label = saved(provider, "original");
        let other = saved(provider, "other");
        let pool = AccountPool {
            excluded: vec![account_key(provider, Some(&label))],
            ..Default::default()
        };
        pool.save().unwrap();
        let before = std::fs::read(auth_path(provider)).unwrap();
        let pool_before = std::fs::read(path().unwrap()).unwrap();
        for invalid in [
            "",
            "default",
            "main",
            "bad:name",
            "email@example.test",
            "bad\nname",
            &other,
        ] {
            assert!(rename(provider, &label, invalid).is_err());
            assert_eq!(std::fs::read(auth_path(provider)).unwrap(), before);
            assert_eq!(std::fs::read(path().unwrap()).unwrap(), pool_before);
        }
        assert!(rename(provider, "missing", "New Name").is_err());
        rename(provider, &label, &label).unwrap();
        assert_eq!(std::fs::read(auth_path(provider)).unwrap(), before);
        assert_eq!(std::fs::read(path().unwrap()).unwrap(), pool_before);
        std::fs::write(path().unwrap(), b"invalid json").unwrap();
        assert!(rename(provider, &label, "New Name").is_err());
        assert_eq!(std::fs::read(auth_path(provider)).unwrap(), before);
        assert_eq!(std::fs::read(path().unwrap()).unwrap(), b"invalid json");
    }
}

#[test]
fn failed_credential_write_keeps_original_settings_and_exclusions_for_both_names() {
    let _home = account_pins::tests::TestHome::new();
    let pool = AccountPool {
        members: vec!["openai:old".into(), "other".into()],
        excluded: vec!["openai:old".into()],
        priorities: BTreeMap::from([("openai:old".into(), 3)]),
    };
    pool.save().unwrap();
    let result = rename_account("openai", "old", "new", || {
        let staged = AccountPool::load();
        for key in ["openai:old", "openai:new"] {
            assert!(!staged.is_member(key, true));
            assert_eq!(staged.priority(key), 3);
        }
        anyhow::bail!("fixture credential write failure")
    });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("fixture credential write failure")
    );
    let mut retained = AccountPool::load();
    retained.members.retain(|key| key != "openai:new");
    retained.excluded.retain(|key| key != "openai:new");
    retained.priorities.remove("openai:new");
    assert_eq!(retained, pool);
}
