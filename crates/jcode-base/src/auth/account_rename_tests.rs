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
        rename(provider, &first, "First").unwrap();
        rename(provider, &other, "Other").unwrap();
        let first = "First".to_string();
        let other = "Other".to_string();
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
