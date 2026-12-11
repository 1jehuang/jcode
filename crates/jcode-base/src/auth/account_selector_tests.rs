use super::*;
use crate::auth::account_pins::{default_tests::Home, tests::openai_account};

fn claude_account(name: &str, email: &str) -> String {
    claude::upsert_account(claude::AnthropicAccount {
        record_id: None,
        label: name.into(),
        access: format!("{name}-access"),
        refresh: format!("{name}-refresh"),
        expires: i64::MAX,
        email: Some(email.into()),
        subscription_type: None,
        scopes: vec![],
    })
    .unwrap()
}

#[test]
fn selectors_capture_two_families_without_changing_defaults_or_local_choices() {
    let _home = Home::new();
    let selected = claude_account("selected", "claude@example.test");
    let default = claude_account("default", "default@example.test");
    let workspace = openai_account("selected", "selected-workspace");
    let other = openai_account("other", "other-workspace");
    claude::set_active_account(&default).unwrap();
    codex::set_active_account(&other).unwrap();
    let native_path = claude::jcode_path().unwrap();
    let openai_path = crate::storage::jcode_dir()
        .unwrap()
        .join("openai-auth.json");
    let before = (
        std::fs::read(&native_path).unwrap(),
        std::fs::read(&openai_path).unwrap(),
    );
    let pins = resolve(&["CLAUDE@example.test".into(), workspace.clone()]).unwrap();
    assert_eq!(pins.len(), 2);
    assert_eq!(pins["claude"], account_pins::claude_pin(&selected).unwrap());
    assert_eq!(
        pins["openai"],
        account_pins::openai_pin(&workspace).unwrap()
    );
    assert_eq!(
        claude::default_account_label().unwrap(),
        Some(default.clone())
    );
    assert_eq!(codex::default_account_label().unwrap(), Some(other.clone()));
    assert_eq!(claude::get_active_account_override(), Some(default));
    assert_eq!(codex::get_active_account_override(), Some(other));
    assert_eq!(
        before,
        (
            std::fs::read(native_path).unwrap(),
            std::fs::read(openai_path).unwrap()
        )
    );
}

#[test]
fn selectors_reject_unknown_empty_duplicate_and_ambiguous_workspace_email() {
    let _home = Home::new();
    let a = openai_account("personal", "personal-workspace");
    let b = openai_account("work", "work-workspace");
    assert!(
        resolve(&["SAME@example.test".into()]).is_err(),
        "multiple workspaces in one provider must remain ambiguous"
    );
    let claude = claude_account("known", "same@example.test");
    for values in [
        vec!["claude-typo".into()],
        vec![" ".into()],
        vec![a.clone(), b.clone()],
        vec!["SAME@example.test".into()],
        vec![claude.clone(), "same@example.test".into()],
    ] {
        assert!(resolve(&values).is_err(), "{values:?}");
    }
    assert_eq!(resolve(&[a.clone()]).unwrap()["openai"].label, a);
    assert_eq!(resolve(&[b.clone()]).unwrap()["openai"].label, b);
    assert_eq!(resolve(&[claude.clone()]).unwrap()["claude"].label, claude);
}

#[test]
fn selector_pin_survives_rename_and_refresh_but_rejects_reused_label() {
    let _home = Home::new();
    let selected = claude_account("selected", "selected@example.test");
    claude::rename_account(&selected, "Selected Account").unwrap();
    let selected = "Selected Account".to_string();
    let pin = resolve(&[selected.clone()])
        .unwrap()
        .remove("claude")
        .unwrap();
    claude::rename_account(&selected, "Renamed Account").unwrap();
    claude::update_account_tokens("Renamed Account", "rotated", "rotated-refresh", i64::MAX)
        .unwrap();
    assert_eq!(
        account_pins::load_claude(&pin).unwrap().0.access_token,
        "rotated"
    );
    assert_eq!(
        account_pins::resolve_claude(&pin).unwrap(),
        "Renamed Account"
    );
    claude::remove_account("Renamed Account").unwrap();
    let replacement = claude_account("replacement", "different@example.test");
    claude::rename_account(&replacement, &selected).unwrap();
    assert!(account_pins::load_claude(&pin).is_err());
}

#[test]
fn selector_store_errors_are_not_treated_as_no_matching_accounts() {
    let _home = Home::new();
    let selected = claude_account("selected", "selected@example.test");
    std::fs::write(
        crate::storage::jcode_dir()
            .unwrap()
            .join("openai-auth.json"),
        "not json",
    )
    .unwrap();
    let error = resolve(&[selected]).unwrap_err();
    assert!(format!("{error:#}").contains("Cannot read saved OpenAI accounts"));
}

#[test]
fn qualified_model_capture_rejects_conflicting_flags_and_retains_identity_across_rename() {
    let _home = Home::new();
    for kind in Kind::ALL {
        let (selected, other) = match kind {
            Kind::Claude => (
                claude_account("model-selected", "selected@example.test"),
                claude_account("model-other", "other@example.test"),
            ),
            Kind::OpenAi => (
                openai_account("model-selected", "selected"),
                openai_account("model-other", "other"),
            ),
        };
        let pins = resolve(&[selected.clone()]).unwrap();
        let captured = capture_model(
            &format!("{}-oauth@{selected}:future-model", kind.key()),
            &pins,
        )
        .unwrap();
        assert_eq!(captured, format!("{}-oauth:future-model", kind.key()));
        assert!(
            capture_model(&format!("{}-oauth@{other}:future-model", kind.key()), &pins).is_err()
        );
        match kind {
            Kind::Claude => {
                claude::rename_account(&selected, "model-renamed").unwrap();
                claude_account(&selected, "replacement@example.test");
            }
            Kind::OpenAi => {
                codex::rename_account(&selected, "model-renamed").unwrap();
                openai_account(&selected, "replacement");
            }
        }
        assert_eq!(normalize(&pins).unwrap()[kind.key()].label, "model-renamed");
        assert!(!captured.contains('@'));
        assert!(
            capture_model(
                &format!("{}-oauth@{selected}:future-model", kind.key()),
                &pins
            )
            .is_err()
        );
    }
}
