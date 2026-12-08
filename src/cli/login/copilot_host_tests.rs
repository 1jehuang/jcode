use super::*;

struct Home {
    _directory: tempfile::TempDir,
    previous: [Option<std::ffi::OsString>; 2],
}
impl Home {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = ["JCODE_HOME", "JCODE_GLOBAL_HOME"].map(jcode_env::var_os);
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::set_var("JCODE_GLOBAL_HOME", directory.path().join("global"));
        crate::config::Config::invalidate_cache();
        Self {
            _directory: directory,
            previous,
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        for (key, previous) in ["JCODE_HOME", "JCODE_GLOBAL_HOME"]
            .into_iter()
            .zip(&mut self.previous)
        {
            match previous.take() {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        crate::config::Config::invalidate_cache();
        auth::AuthStatus::invalidate_cache();
    }
}

fn begin(path: &Path) -> (auth::copilot::CopilotLogin, Vec<u8>) {
    let login = login_state(
        &LoginOptions {
            copilot_enterprise_url: Some("tenant.ghe.com".into()),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    persist_pending_login(
        path,
        &PendingScriptableLoginRecord {
            expires_at_ms: current_time_ms() + 60_000,
            login: PendingScriptableLogin::Copilot {
                login: Some(login.clone()),
                device_code: "device-fixture".into(),
                user_code: "CODE".into(),
                verification_uri: "https://tenant.ghe.com/login/device".into(),
                interval: 1,
            },
        },
        true,
    )
    .unwrap();
    (login, std::fs::read(path).unwrap())
}

#[test]
fn copilot_scriptable_state_captures_host_without_changing_settings() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let path = pending_login_path("copilot", Some("host-capture")).unwrap();
    begin(&path);
    assert_eq!(
        auth::copilot::CopilotEndpoints::load().unwrap().host,
        "github.com"
    );
    let (pending, bytes) = pending_snapshot(&path).unwrap();
    assert_eq!(bytes, std::fs::read(&path).unwrap());
    let PendingScriptableLogin::Copilot {
        login: Some(login), ..
    } = pending
    else {
        panic!("Missing host snapshot")
    };
    assert_eq!(login.endpoints().unwrap().host, "tenant.ghe.com");
}

#[test]
fn copilot_scriptable_cancel_replacement_and_expiry_prevent_saved_grants() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    for (index, disposition) in ["cancel", "replace", "expire"].into_iter().enumerate() {
        let path = pending_login_path("copilot", Some(&format!("case-{index}"))).unwrap();
        let (login, bytes) = begin(&path);
        match disposition {
            "cancel" => cancel_scoped_pending_login(&path).unwrap(),
            "replace" => {
                let mut value: serde_json::Value = crate::storage::read_json(&path).unwrap();
                value["login"]["device_code"] = serde_json::json!("new-device-fixture");
                crate::storage::write_json_secret(&path, &value).unwrap();
            }
            _ => {
                let mut value: serde_json::Value = crate::storage::read_json(&path).unwrap();
                value["expires_at_ms"] = serde_json::json!(current_time_ms() - 1);
                crate::storage::write_json_secret(&path, &value).unwrap();
            }
        }
        assert!(commit_pending(&path, &bytes, &login, "gho_late_fixture", "late").is_err());
        assert!(!auth::copilot::saved_hosts_path().exists());
        assert_eq!(
            auth::copilot::CopilotEndpoints::load().unwrap().host,
            "github.com"
        );
    }
}

#[test]
fn copilot_scriptable_matching_grant_commits_and_removes_only_its_flow() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let path = pending_login_path("copilot", Some("commit")).unwrap();
    let (login, bytes) = begin(&path);
    let other_path = pending_login_path("copilot", Some("other")).unwrap();
    let (_, other_bytes) = begin(&other_path);
    commit_pending(&path, &bytes, &login, "gho_approved_fixture", "user").unwrap();
    assert!(!path.exists());
    assert_eq!(std::fs::read(other_path).unwrap(), other_bytes);
    assert_eq!(
        auth::copilot::CopilotEndpoints::load().unwrap().host,
        "tenant.ghe.com"
    );
}

#[test]
fn copilot_legacy_pending_state_never_retargets_to_a_new_enterprise_host() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let path = pending_login_path("copilot", Some("legacy")).unwrap();
    crate::storage::write_json_secret(&path, &serde_json::json!({"provider":"copilot", "device_code":"legacy-fixture", "user_code":"CODE", "verification_uri":"https://github.com/login/device", "interval":1})).unwrap();
    assert!(matches!(
        load_pending_login(&path, "copilot").unwrap(),
        PendingScriptableLogin::Copilot { login: None, .. }
    ));
    let mut config = crate::config::Config::default();
    config.provider.copilot_enterprise_url = Some("tenant.ghe.com".into());
    config.save().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(complete_scriptable_copilot_login(
            "copilot",
            &LoginOptions {
                complete: true,
                flow_id: Some("legacy".into()),
                ..Default::default()
            },
        ))
        .unwrap_err();
    assert!(error.to_string().contains("belongs to github.com"));
    assert!(!auth::copilot::saved_hosts_path().exists());
}
