use super::*;

#[test]
fn saved_api_keys_are_imported_and_environment_keeps_precedence() {
    let _lock = crate::storage::lock_test_env();
    struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            for (name, value) in &self.0 {
                match value {
                    Some(value) => crate::env::set_var(name, value),
                    None => crate::env::remove_var(name),
                }
            }
        }
    }
    let _restore = Restore(
        ["JCODE_HOME", "ANTHROPIC_API_KEY"]
            .into_iter()
            .map(|name| (name, jcode_env::var_os(name)))
            .collect(),
    );
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::remove_var("ANTHROPIC_API_KEY");
    let config = crate::storage::app_config_dir().unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("anthropic.env"),
        "ANTHROPIC_API_KEY=saved-key\n",
    )
    .unwrap();
    let anthropic = || {
        local_byok_api_keys()
            .into_iter()
            .find(|(provider, _)| provider == "anthropic")
            .map(|(_, key)| key)
    };
    assert_eq!(anthropic().as_deref(), Some("saved-key"));
    crate::env::set_var("ANTHROPIC_API_KEY", "environment-key");
    assert_eq!(anthropic().as_deref(), Some("environment-key"));
}

#[test]
fn exhausted_active_account_is_not_primary() {
    let mut creds = HashMap::new();
    let mut keys = HashMap::new();
    insert_account_slots(
        &mut creds,
        &mut keys,
        "anthropic",
        "claude",
        Some("main".into()),
        vec![
            ("main".into(), "A".into()),
            ("spare".into(), "B".into()),
            ("other".into(), "C".into()),
        ],
        |label| label == "main",
    );
    assert_eq!(creds["anthropic"], "B");
    assert_eq!(creds["anthropic#2"], "C");
    assert_eq!(creds["anthropic#3"], "A");
    assert_eq!(keys["anthropic"], "claude:spare");
    assert_eq!(keys["anthropic#3"], "claude:main");
}

#[test]
fn healthy_active_account_stays_primary_and_hidden_filtered() {
    let mut creds = HashMap::new();
    let mut keys = HashMap::new();
    insert_account_slots(
        &mut creds,
        &mut keys,
        "anthropic",
        "claude",
        Some("main".into()),
        vec![("spare".into(), "B".into()), ("main".into(), "A".into())],
        |_| false,
    );
    assert_eq!(creds["anthropic"], "A");
    assert_eq!(creds["anthropic#2"], "B");
    assert!(provider_hidden("anthropic#2", &[" Claude ".into()]));
    assert!(!provider_hidden("openai", &["cursor".into()]));
    append_slot(
        &mut creds,
        &mut keys,
        "anthropic",
        "KEY".into(),
        "anthropic-api".into(),
    );
    assert_eq!(creds["anthropic#3"], "KEY");
    assert_eq!(keys["anthropic#3"], "anthropic-api");
    append_slot(
        &mut creds,
        &mut keys,
        "openai",
        "OKEY".into(),
        "openai-api".into(),
    );
    assert_eq!(creds["openai"], "OKEY");
    assert!(slot_order("anthropic#10") > slot_order("anthropic#3"));
}
