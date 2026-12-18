use super::*;

fn assert_openai_upload(expected: &[(&str, &str, &str)]) {
    let (creds, keys, api_slots) = collect_local_byok_upload();
    let manifest = routing_manifest::collect(&creds, &keys, &api_slots);
    let routes: Vec<_> = manifest
        .routes
        .iter()
        .filter(|route| route.provider == "openai")
        .collect();
    assert_eq!(routes.len(), expected.len());
    for &(slot, account_key, token) in expected {
        let route = routes.iter().find(|route| route.slot == slot).unwrap();
        assert_eq!(route.account_key, account_key);
        assert_eq!(creds[slot], token);
        let is_api = account_key == "openai-api";
        assert_eq!(api_slots.contains(slot), is_api);
        assert_eq!(route.auto_switch, !is_api);
        assert_eq!(
            jcode_serverless::gateway::account_oauth_mode(&route.provider, &route.account_key)
                .unwrap(),
            !is_api
        );
    }
}

#[test]
fn openai_api_keys_use_one_manual_slot_in_source_precedence_order() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _legacy = jcode_env::EnvVarGuard::remove("JCODE_ALLOW_CODEX_LEGACY_AUTH");
    let _trust = jcode_env::EnvVarGuard::remove("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
    let path = home.external_dir().join(".codex/auth.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, r#"{"OPENAI_API_KEY":"sk-imported"}"#).unwrap();
    assert_openai_upload(&[]);
    crate::auth::codex::trust_legacy_auth_for_future_use().unwrap();
    assert_openai_upload(&[("openai", "openai-api", "sk-imported")]);

    home.write_env_file("openai.env", "OPENAI_API_KEY", "sk-saved")
        .unwrap();
    assert_openai_upload(&[("openai", "openai-api", "sk-saved")]);
    crate::env::set_var("OPENAI_API_KEY", "  \"sk-environment\"  ");
    assert_openai_upload(&[("openai", "openai-api", "sk-environment")]);
}

#[test]
fn imported_codex_oauth_precedes_api_key_only_while_live() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    crate::env::set_var("OPENAI_API_KEY", "sk-environment");
    assert_openai_upload(&[("openai", "openai-api", "sk-environment")]);

    let path = home.external_dir().join(".codex/auth.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut auth = serde_json::json!({"tokens": {
        "access_token": "oauth-access", "refresh_token": "oauth-refresh"
    }});
    std::fs::write(&path, auth.to_string()).unwrap();
    crate::auth::codex::trust_legacy_auth_for_future_use().unwrap();
    assert_openai_upload(&[
        ("openai", "openai", "oauth-access"),
        ("openai#2", "openai-api", "sk-environment"),
    ]);

    auth["tokens"]["expires_at"] = 1.into();
    std::fs::write(&path, auth.to_string()).unwrap();
    assert_openai_upload(&[("openai", "openai-api", "sk-environment")]);
}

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
fn exhausted_active_account_stays_primary_until_routing_checks_consent() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let expires = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let auth = serde_json::json!({
        "active_anthropic_account": "slot-spent",
        "anthropic_accounts": [
            {"label": "slot-ready", "access": "B", "refresh": "", "expires": expires},
            {"label": "slot-spent", "access": "A", "refresh": "", "expires": expires},
        ],
    });
    std::fs::write(home.root().join("auth.json"), auth.to_string()).unwrap();
    let reset = (expires / 1000).to_string();
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in [
        ("anthropic-ratelimit-unified-5h-utilization", "1"),
        ("anthropic-ratelimit-unified-7d-utilization", "0.3"),
        ("anthropic-ratelimit-unified-5h-reset", reset.as_str()),
        ("anthropic-ratelimit-unified-7d-reset", reset.as_str()),
    ] {
        headers.insert(name, value.parse().unwrap());
    }
    crate::usage::record_anthropic_response_limits("A", Some("slot-spent"), &headers);

    let (creds, keys, api_slots) = collect_local_byok_upload();
    assert_eq!(creds["anthropic"], "A");
    assert_eq!(creds["anthropic#2"], "B");
    assert_eq!(&keys[..2], &["claude:slot-spent", "claude:slot-ready"]);
    let manifest = routing_manifest::collect(&creds, &keys, &api_slots);
    let primary = manifest
        .routes
        .iter()
        .find(|r| r.slot == "anthropic")
        .unwrap();
    assert_eq!(primary.account_key, "claude:slot-spent");
    assert!(primary.known_exhausted);

    for (excluded, expected) in [
        (vec!["claude:slot-spent".into()], "slot-spent"),
        (vec!["claude:slot-ready".into()], "slot-spent"),
        (vec![], "slot-ready"),
    ] {
        let pool = crate::auth::account_pool::AccountPool {
            excluded,
            ..Default::default()
        };
        pool.save().unwrap();
        let selected = routing_catalog::initial_selection("anthropic", &keys);
        assert_eq!(selected.account_label().as_deref(), Some(expected));
    }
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
        vec![
            ("spare".into(), "B".into()),
            ("other".into(), "C".into()),
            ("main".into(), "A".into()),
        ],
    );
    assert_eq!(creds["anthropic"], "A");
    assert_eq!(creds["anthropic#2"], "B");
    assert_eq!(creds["anthropic#3"], "C");
    assert_eq!(keys["anthropic#2"], "claude:spare");
    assert_eq!(keys["anthropic#3"], "claude:other");
    assert!(provider_hidden("anthropic#2", &[" Claude ".into()]));
    assert!(!provider_hidden("openai", &["cursor".into()]));
    append_slot(
        &mut creds,
        &mut keys,
        "anthropic",
        "KEY".into(),
        "anthropic-api".into(),
    );
    assert_eq!(creds["anthropic#4"], "KEY");
    assert_eq!(keys["anthropic#4"], "anthropic-api");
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
