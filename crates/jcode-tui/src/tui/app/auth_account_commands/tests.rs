use super::*;

#[test]
fn masked_targets_require_a_unique_match() {
    let login = |label: &str, email: &str| crate::auth::account_pool::OAuthLogin {
        provider: "openai",
        label: label.into(),
        email: Some(email.into()),
        active: false,
    };
    let accounts = [
        login("openai-fox", "alice@example.org"),
        login("openai-otter", "anne@example.org"),
    ];
    let tag = "a***e@example.org";
    assert!(unique_target(&accounts, None, tag).is_none());
    assert!(unique_target(&accounts[..1], Some("claude"), tag).is_none());
    assert_eq!(
        unique_target(&accounts[..1], Some("openai"), tag)
            .unwrap()
            .label,
        "openai-fox"
    );
}

#[test]
fn parse_account_doctor_subcommands() {
    assert!(matches!(
        parse_account_command("/account doctor"),
        Some(Ok(AccountCommand::Doctor { provider_id: None }))
    ));
    assert!(matches!(
        parse_account_command("/account openai doctor"),
        Some(Ok(AccountCommand::Doctor { provider_id: Some(provider_id) })) if provider_id == "openai"
    ));
}

#[test]
fn parse_native_jcode_account_actions() {
    assert!(matches!(
        parse_account_command("/account jcode login"),
        Some(Ok(AccountCommand::Login { provider_id })) if provider_id == "jcode"
    ));
    assert!(matches!(
        parse_account_command("/account jcode status"),
        Some(Ok(AccountCommand::JcodeStatus))
    ));
    assert!(matches!(
        parse_account_command("/account jcode manage"),
        Some(Ok(AccountCommand::JcodeManage))
    ));
    assert!(matches!(
        parse_account_command("/account jcode logout"),
        Some(Ok(AccountCommand::JcodeLogout))
    ));
}

#[test]
fn parse_account_command_requires_a_token_boundary() {
    assert!(
        parse_account_command("/accounting").is_none(),
        "/accounting must not be parsed as /account with label `ing`"
    );
    assert!(matches!(
        parse_account_command("/accounts"),
        Some(Ok(AccountCommand::OpenOverlay {
            provider_filter: None
        }))
    ));
}

#[test]
fn named_provider_login_does_not_discard_label() {
    assert!(
        matches!(parse_account_command("/account openai login work team"), Some(Ok(AccountCommand::Add { provider_id, label: Some(label) })) if provider_id == "openai" && label == "work team")
    );
}

#[test]
fn ssh_account_runtime_arguments_preserve_labels_and_clear_values() {
    assert_eq!(
        ssh_account_runtime_args(&AccountCommand::Remove {
            provider_id: "openai".into(),
            label: "work confirm".into()
        })
        .unwrap(),
        vec!["remove", "openai", "work confirm"]
    );
    assert_eq!(
        ssh_account_runtime_args(&AccountCommand::SetDefaultModel(None)).unwrap(),
        vec!["default-model", "clear"]
    );
    assert_eq!(
        ssh_account_runtime_args(&AccountCommand::SetOpenAiFast(true)).unwrap(),
        vec!["openai", "fast", "on"]
    );
    assert_eq!(
        ssh_account_runtime_args(&AccountCommand::Doctor { provider_id: None }).unwrap(),
        vec!["doctor"]
    );
    assert!(
        ssh_account_runtime_args(&AccountCommand::Add {
            provider_id: "openai".into(),
            label: Some("work".into())
        })
        .is_none()
    );
}

#[test]
fn render_auth_doctor_markdown_includes_recovery_steps() {
    let _guard = crate::storage::lock_test_env();
    let markdown = render_auth_doctor_markdown(Some("openai"));
    assert!(markdown.contains("OpenAI (openai)"));
    assert!(markdown.contains("Next steps"));
    assert!(markdown.contains("jcode login --provider openai"));
    assert!(markdown.contains("Review current state: jcode auth status --json"));
}

#[test]
fn native_default_and_unpin_commands_have_distinct_scopes_and_preserve_label_spaces() {
    assert!(
        matches!(parse_account_command("/account openai default Team  Account"), Some(Ok(AccountCommand::SetDefaultAccount { provider_id, label })) if provider_id == "openai" && label == "Team  Account")
    );
    assert!(
        matches!(parse_account_command("/account claude unpin"), Some(Ok(AccountCommand::Unpin { provider_id })) if provider_id == "claude")
    );
    for input in [
        "/account openai default",
        "/account claude unpin extra",
        "/account copilot unpin",
    ] {
        assert!(matches!(parse_account_command(input), Some(Err(_))));
    }
    assert_eq!(
        ssh_account_runtime_args(&AccountCommand::Unpin {
            provider_id: "claude".into()
        })
        .unwrap(),
        ["unpin", "claude"]
    );
    assert_eq!(
        ssh_account_runtime_args(&AccountCommand::SetDefaultAccount {
            provider_id: "openai".into(),
            label: "Team  Account".into()
        })
        .unwrap(),
        ["default-account", "openai", "Team  Account"]
    );
}
