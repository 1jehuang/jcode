use super::*;
use crate::auth::claude::{self, AnthropicAccount, JcodeAuthFile};

#[path = "claude_external_selection_tests.rs"]
mod external_selection;

#[path = "claude_grant_flight_tests.rs"]
mod grant_flights;

struct EnvGuard(&'static str, Option<std::ffi::OsString>);
impl EnvGuard {
    fn set(key: &'static str, value: Option<&std::ffi::OsStr>) -> Self {
        let saved = jcode_env::var_os(key);
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
        Self(key, saved)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.1 {
            Some(value) => crate::env::set_var(self.0, value),
            None => crate::env::remove_var(self.0),
        }
    }
}

fn login(label: &str, refresh: &str) -> AnthropicAccount {
    AnthropicAccount {
        label: label.into(),
        access: "original-access".into(),
        refresh: refresh.into(),
        expires: 1,
        email: Some("original@example.invalid".into()),
        subscription_type: Some("max".into()),
        scopes: vec!["user:inference".into()],
    }
}
fn rotated() -> OAuthTokens {
    OAuthTokens {
        access_token: "rotated-access".into(),
        refresh_token: "rotated-refresh".into(),
        expires_at: 9000,
        id_token: None,
        scopes: vec![],
    }
}
fn seed() {
    let mut auth = JcodeAuthFile::default();
    auth.anthropic_accounts = vec![login("work", "original-refresh")];
    auth.active_anthropic_account = Some("work".into());
    claude::save_auth_file(&auth).unwrap();
}
fn auth_bytes() -> Vec<u8> {
    std::fs::read(crate::storage::jcode_dir().unwrap().join("auth.json")).unwrap()
}

struct ExternalFixture {
    _env: [EnvGuard; 3],
    external: std::path::PathBuf,
    sandbox: crate::auth::test_sandbox::AuthTestSandbox,
}
impl ExternalFixture {
    fn new() -> Self {
        let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let config_dir = sandbox.root().join("claude-config");
        let config = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(config_dir.as_os_str()));
        let trust = EnvGuard::set("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES", None);
        let native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
        seed();
        let mut saved = claude::load_auth_file().unwrap();
        saved.anthropic_accounts[0].expires = i64::MAX;
        claude::save_auth_file(&saved).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();
        let external = config_dir.join(".credentials.json");
        std::fs::write(
            &external,
            serde_json::json!({"claudeAiOauth": {
                "accessToken": "external-source-access", "refreshToken": "external-source-refresh",
                "expiresAt": chrono::Utc::now().timestamp_millis() + 60_000,
                "scopes": ["user:inference"]
            }})
            .to_string(),
        )
        .unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &external,
        )
        .unwrap();
        Self {
            _env: [config, trust, native],
            external,
            sandbox,
        }
    }
    fn source(
        &self,
    ) -> (
        claude::ClaudeCredentials,
        claude::ExternalClaudeRefreshSource,
    ) {
        let (credentials, source) = claude::load_credentials_with_source().unwrap();
        let claude::ClaudeRefreshSource::External(source) = source else {
            panic!("external fixture selected saved credentials")
        };
        (credentials, source)
    }
    fn cache(&self) -> std::path::PathBuf {
        self.sandbox.root().join("claude-external-refresh.json")
    }
}
fn fresh_rotation() -> OAuthTokens {
    let mut tokens = rotated();
    tokens.expires_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
    tokens
}

#[tokio::test]
async fn approved_external_refresh_keeps_source_and_saved_login() {
    let fixture = ExternalFixture::new();
    let external = &fixture.external;
    let selected = claude::load_credentials().unwrap();
    assert_eq!(selected.refresh_token, "external-source-refresh");
    let before = auth_bytes();
    let external_before = std::fs::read(&external).unwrap();
    let mut polled = false;
    let refreshed = refresh_selected_with(&selected.refresh_token, |token| {
        let polled = &mut polled;
        async move {
            *polled = true;
            assert_eq!(token, "external-source-refresh");
            let mut tokens = rotated();
            tokens.expires_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
            Ok(tokens)
        }
    })
    .await
    .unwrap();
    assert!(
        polled,
        "the selected external login must reach its own refresh request"
    );
    assert_eq!(refreshed.access_token, "rotated-access");
    assert_eq!(auth_bytes(), before);
    assert_eq!(std::fs::read(&external).unwrap(), external_before);
    assert_eq!(
        claude::load_credentials().unwrap().access_token,
        "rotated-access"
    );
}

#[tokio::test]
async fn claude_refresh_cas_delayed_replacement_removal_and_ambiguity_preserve_disk() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for change in ["replacement", "removed", "ambiguous", "reidentified"] {
        seed();
        let mut before = Vec::new();
        let result = refresh_claude_tokens_with("original-refresh", "work", async {
            let mut auth = claude::load_auth_file().unwrap();
            match change {
                "replacement" => auth.anthropic_accounts[0].refresh = "new-login-refresh".into(),
                "removed" => {
                    auth.anthropic_accounts.clear();
                    auth.active_anthropic_account = None;
                }
                "ambiguous" => auth
                    .anthropic_accounts
                    .push(login("other", "original-refresh")),
                "reidentified" => {
                    auth.anthropic_accounts[0].email = Some("other@example.invalid".into())
                }
                _ => unreachable!(),
            }
            claude::save_auth_file(&auth).unwrap();
            before = auth_bytes();
            Ok(rotated())
        })
        .await;
        let error = result.unwrap_err().to_string();
        assert!(!error.contains("original-refresh"));
        assert_eq!(auth_bytes(), before, "{change}");
    }
}

#[tokio::test]
async fn claude_refresh_cas_follows_rename_preserving_default_metadata_and_scopes() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    seed();
    refresh_claude_tokens_with("original-refresh", "work", async {
        let mut auth = claude::load_auth_file().unwrap();
        auth.anthropic_accounts[0].label = "renamed-work".into();
        auth.anthropic_accounts
            .push(login("work", "replacement-refresh"));
        auth.active_anthropic_account = Some("work".into());
        claude::save_auth_file(&auth).unwrap();
        Ok(rotated())
    })
    .await
    .unwrap();
    let saved = claude::load_auth_file().unwrap();
    let account = &saved.anthropic_accounts[0];
    assert_eq!(account.label, "renamed-work");
    assert_eq!(account.refresh, "rotated-refresh");
    assert_eq!(account.email.as_deref(), Some("original@example.invalid"));
    assert_eq!(account.subscription_type.as_deref(), Some("max"));
    assert_eq!(account.scopes, vec!["user:inference"]);
    assert_eq!(saved.active_anthropic_account.as_deref(), Some("work"));
    assert_eq!(saved.anthropic_accounts[1].refresh, "replacement-refresh");
}

#[tokio::test]
async fn claude_refresh_cas_rejects_superseded_or_empty_token_before_polling_request() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    seed();
    let before = auth_bytes();
    for token in ["stale-refresh", ""] {
        let mut polled = false;
        let result = refresh_claude_tokens_with(token, "work", async {
            polled = true;
            Ok(rotated())
        })
        .await;
        assert!(result.is_err());
        assert!(!polled);
        assert_eq!(auth_bytes(), before);
    }
}

#[tokio::test]
async fn claude_refresh_cas_failure_and_cancel_do_not_write() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    seed();
    let before = auth_bytes();
    assert!(
        refresh_claude_tokens_with("original-refresh", "work", async {
            anyhow::bail!("synthetic network failure")
        })
        .await
        .is_err()
    );
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async {
        refresh_claude_tokens_with("original-refresh", "work", async {
            started_tx.send(()).unwrap();
            std::future::pending::<Result<OAuthTokens>>().await
        })
        .await
    });
    started_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(auth_bytes(), before);
}

#[tokio::test]
async fn claude_refresh_cas_external_source_requires_current_approval_and_unclaimed_label() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let config_dir = sandbox.root().join("claude-config");
    let _config_dir = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(config_dir.as_os_str()));
    let _trust = EnvGuard::set("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES", None);
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
    std::fs::create_dir_all(&config_dir).unwrap();
    let external = config_dir.join(".credentials.json");
    std::fs::write(&external,
        r#"{"claudeAiOauth":{"accessToken":"external-access","refreshToken":"external-refresh","expiresAt":1}}"#,
    ).unwrap();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let before = auth_bytes();
    let mut polled = false;
    assert!(
        refresh_claude_tokens_with("external-refresh", "work", async {
            polled = true;
            Ok(rotated())
        })
        .await
        .is_err()
    );
    assert!(!polled);
    assert_eq!(auth_bytes(), before);
    use crate::config::Config;
    for change in ["revoke", "source-replaced", "label-claimed", "success"] {
        claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
        Config::allow_external_auth_source_for_path(claude::CLAUDE_CODE_AUTH_SOURCE_ID, &external)
            .unwrap();
        let original = std::fs::read(&external).unwrap();
        let mut before = Vec::new();
        let result = refresh_claude_tokens_with("external-refresh", "work", async {
            match change {
                "revoke" => Config::revoke_external_auth_source_for_path(claude::CLAUDE_CODE_AUTH_SOURCE_ID, &external).unwrap(),
                "source-replaced" => std::fs::write(&external, r#"{"claudeAiOauth":{"accessToken":"new-login","refreshToken":"replacement-refresh","expiresAt":1}}"#).unwrap(),
                "label-claimed" => seed(),
                "success" => (),
                _ => unreachable!(),
            }
            before = auth_bytes();
            Ok(rotated())
        }).await;
        std::fs::write(&external, original).unwrap();
        if change == "success" {
            result.unwrap();
            let saved = claude::load_auth_file().unwrap();
            assert_eq!(saved.anthropic_accounts.len(), 1);
            assert_eq!(saved.anthropic_accounts[0].refresh, "rotated-refresh");
        } else {
            assert!(result.is_err(), "{change}");
            assert_eq!(auth_bytes(), before, "{change}");
        }
    }
}

#[test]
fn claude_refresh_cas_config_directory_must_be_absolute() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _config = EnvGuard::set(
        "CLAUDE_CONFIG_DIR",
        Some(std::ffi::OsStr::new("relative-config")),
    );
    assert!(claude::ExternalClaudeAuthSource::ClaudeCode.path().is_err());
    drop(_config);
    let absolute = sandbox.root().join("native");
    let _config = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(absolute.as_os_str()));
    assert_eq!(
        claude::ExternalClaudeAuthSource::ClaudeCode.path().unwrap(),
        absolute.join(".credentials.json")
    );
}

#[tokio::test]
async fn claude_refresh_cas_background_profile_hydration_keeps_the_rotation() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    seed();
    let mut auth = claude::load_auth_file().unwrap();
    auth.anthropic_accounts[0].email = None;
    claude::save_auth_file(&auth).unwrap();
    refresh_claude_tokens_with("original-refresh", "work", async {
        claude::update_account_profile_metadata(
            "work",
            Some("hydrated@example.invalid".into()),
            Some("new-plan".into()),
        )
        .unwrap();
        Ok(rotated())
    })
    .await
    .unwrap();
    let saved = claude::load_auth_file().unwrap();
    let account = &saved.anthropic_accounts[0];
    assert_eq!(account.email.as_deref(), Some("hydrated@example.invalid"));
    assert_eq!(account.subscription_type.as_deref(), Some("new-plan"));
    assert_eq!(account.refresh, "rotated-refresh");
    assert_eq!(account.scopes, ["user:inference"]);
    assert_eq!(saved.active_anthropic_account.as_deref(), Some("work"));
}

#[tokio::test]
async fn claude_refresh_cas_all_generic_external_sources_observe_approval_and_token_changes() {
    use crate::auth::external::ExternalAuthSource;
    use crate::config::Config;
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _trust = EnvGuard::set("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES", None);
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
    let config_dir = sandbox.root().join("unused-native-config");
    let _config = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(config_dir.as_os_str()));
    let competing_path = ExternalAuthSource::OpenCode.path().unwrap();
    let add_competing_source = || {
        std::fs::create_dir_all(competing_path.parent().unwrap()).unwrap();
        std::fs::write(
            &competing_path,
            serde_json::json!({"anthropic":{"type":"oauth", "access":"competing-access",
                "refresh":"competing-refresh", "expires":i64::MAX}})
            .to_string(),
        )
        .unwrap();
        Config::allow_external_auth_source_for_path(
            ExternalAuthSource::OpenCode.source_id(),
            &competing_path,
        )
        .unwrap();
        assert_eq!(
            crate::auth::external::load_anthropic_oauth_tokens()
                .unwrap()
                .refresh_token,
            "competing-refresh"
        );
    };
    for source in [
        ExternalAuthSource::Pi,
        ExternalAuthSource::OpenClaw,
        ExternalAuthSource::Hermes,
    ] {
        let entry = serde_json::json!({"type":"oauth", "provider":"anthropic",
            "access":"external-access", "refresh":"external-refresh", "expires":1});
        let body = match source {
            ExternalAuthSource::Pi => serde_json::json!({"anthropic":entry}),
            ExternalAuthSource::OpenClaw => serde_json::json!({"version":1,
                "profiles":{"anthropic:default":entry}}),
            ExternalAuthSource::Hermes => serde_json::json!({"version":1,
                "credential_pool":{"anthropic":[{"auth_type":"oauth_external",
                    "access_token":"external-access", "refresh_token":"external-refresh",
                    "expires_at_ms":1}]}}),
            _ => unreachable!(),
        };
        let path = if source == ExternalAuthSource::OpenClaw {
            sandbox
                .root()
                .join("external/.openclaw/agents/main/agent/auth-profiles.json")
        } else {
            source.path().unwrap()
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for change in [
            "revoke",
            "source-replaced",
            "label-claimed",
            "success",
            "shadowed-before",
            "shadowed-during",
            "shadowed-revoke",
            "shadowed-replace",
        ] {
            if competing_path.exists() {
                Config::revoke_external_auth_source_for_path(
                    ExternalAuthSource::OpenCode.source_id(),
                    &competing_path,
                )
                .unwrap();
                std::fs::remove_file(&competing_path).unwrap();
            }
            claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
            std::fs::write(&path, body.to_string()).unwrap();
            Config::allow_external_auth_source_for_path(source.source_id(), &path).unwrap();
            assert_eq!(
                claude::load_credentials().unwrap().refresh_token,
                "external-refresh"
            );
            if matches!(
                change,
                "shadowed-before" | "shadowed-revoke" | "shadowed-replace"
            ) {
                add_competing_source();
            }
            let mut before = Vec::new();
            let mut polled = false;
            let result = refresh_claude_tokens_with("external-refresh", "work", async {
                polled = true;
                if change == "shadowed-during" {
                    add_competing_source();
                }
                match change {
                    "revoke" | "shadowed-revoke" => {
                        Config::revoke_external_auth_source_for_path(source.source_id(), &path)
                            .unwrap()
                    }
                    "source-replaced" | "shadowed-replace" => std::fs::write(
                        &path,
                        body.to_string()
                            .replace("external-refresh", "replacement-refresh"),
                    )
                    .unwrap(),
                    "label-claimed" => seed(),
                    "success" | "shadowed-before" | "shadowed-during" => (),
                    _ => unreachable!(),
                }
                before = auth_bytes();
                Ok(rotated())
            })
            .await;
            assert!(
                polled,
                "{source:?} {change}: refresh was rejected before the request"
            );
            if matches!(change, "success" | "shadowed-before" | "shadowed-during") {
                result.unwrap();
                assert_eq!(
                    claude::load_auth_file().unwrap().anthropic_accounts[0].refresh,
                    "rotated-refresh"
                );
            } else {
                let error = result.unwrap_err().to_string();
                assert!(!error.contains("external-refresh"));
                assert_eq!(auth_bytes(), before, "{source:?} {change}");
            }
        }
        Config::revoke_external_auth_source_for_path(source.source_id(), &path).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn verified_refresh_retains_quota_and_longest_polling_deadline_without_overwriting_newer_data() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _global = EnvGuard::set(
        "JCODE_GLOBAL_HOME",
        Some(sandbox.root().join("global").as_os_str()),
    );
    let mut original = login("claude-otter", "quota-cas-original-refresh");
    original.access = "quota-cas-original-access".into();
    original.expires = i64::MAX;
    let label = claude::upsert_account(original.clone()).unwrap();
    let mut tokens = rotated();
    tokens.access_token = "quota-cas-rotated-access".into();
    tokens.refresh_token = "quota-cas-rotated-refresh".into();
    tokens.expires_at = i64::MAX;
    let headers = |ratio: &str| {
        let reset = (chrono::Utc::now() + chrono::Duration::days(1))
            .timestamp()
            .to_string();
        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in [
            ("anthropic-ratelimit-unified-5h-utilization", ratio),
            ("anthropic-ratelimit-unified-7d-utilization", ratio),
            ("anthropic-ratelimit-unified-5h-reset", reset.as_str()),
            ("anthropic-ratelimit-unified-7d-reset", reset.as_str()),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        headers
    };
    crate::usage::record_anthropic_response_limits(&original.access, Some(&label), &headers("0.8"));
    let path = sandbox.root().join("anthropic_usage_cache.json");
    let mut stored: serde_json::Value = crate::storage::read_json(&path).unwrap();
    let old_key = stored.as_object().unwrap().keys().next().unwrap().clone();
    let deadline = chrono::Utc::now().timestamp_millis() + 3_600_000;
    stored[&old_key]["retry_not_before_ms"] = serde_json::json!(deadline);
    crate::storage::write_json_secret(&path, &stored).unwrap();
    crate::usage::record_anthropic_response_limits(&original.access, Some(&label), &headers("0.8"));
    // Another process already observed newer quota with the rotated credential.
    crate::usage::record_anthropic_response_limits(
        &tokens.access_token,
        Some(&label),
        &headers("0.2"),
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(refresh_claude_tokens_with(
            &original.refresh,
            &label,
            async { Ok(tokens.clone()) },
        ))
        .unwrap();
    let snapshot = crate::usage::cached_account_usage_snapshot(
        crate::usage::MultiAccountProviderKind::Anthropic,
        &label,
    )
    .unwrap();
    assert_eq!(snapshot.five_hour_ratio, Some(0.2));
    let data = runtime
        .block_on(crate::usage::fetch_usage_for_access_token(
            &tokens.access_token,
        ))
        .unwrap();
    assert!(
        data.refresh_after.unwrap()
            > std::time::Instant::now() + std::time::Duration::from_secs(3500)
    );
    let stored: serde_json::Value = crate::storage::read_json(&path).unwrap();
    assert!(!stored.as_object().unwrap().contains_key(&old_key));
    let entry = stored.as_object().unwrap().values().next().unwrap();
    assert_eq!(entry["retry_not_before_ms"].as_i64(), Some(deadline));
    assert!((entry["last_good"]["five_hour"].as_f64().unwrap() - 0.2).abs() < 0.000001);
}

#[path = "claude_usage_rotation_tests.rs"]
mod usage_rotation;

#[path = "claude_shared_grant_tests.rs"]
mod shared_grant;

#[tokio::test]
async fn external_refresh_refuses_changed_source_consent_and_competing_generation() {
    for change in ["revoke", "replace", "remove", "path", "generation"] {
        let fixture = ExternalFixture::new();
        let (selected, source) = fixture.source();
        let auth_before = auth_bytes();
        let mut stored_after_change = None;
        let result = refresh_external_with(&selected.refresh_token, &source, |_| async {
            match change {
                "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                    claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                    &fixture.external,
                )
                .unwrap(),
                "replace" => {
                    let text = std::fs::read_to_string(&fixture.external).unwrap();
                    std::fs::write(
                        &fixture.external,
                        text.replace("external-source-refresh", "different-refresh"),
                    )
                    .unwrap();
                }
                "remove" => std::fs::remove_file(&fixture.external).unwrap(),
                "path" => {
                    let other = fixture.sandbox.root().join("another-source");
                    std::fs::create_dir_all(&other).unwrap();
                    std::fs::copy(&fixture.external, other.join(".credentials.json")).unwrap();
                    crate::config::Config::allow_external_auth_source_for_path(
                        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                        &other.join(".credentials.json"),
                    )
                    .unwrap();
                    crate::env::set_var("CLAUDE_CONFIG_DIR", &other);
                }
                "generation" => source.commit(&selected, &fresh_rotation()).unwrap(),
                _ => unreachable!(),
            }
            stored_after_change = std::fs::read(fixture.cache()).ok();
            let mut stale = fresh_rotation();
            stale.access_token = "stale-response-access".into();
            stale.refresh_token = "stale-response-refresh".into();
            Ok(stale)
        })
        .await;
        let error = result.unwrap_err().to_string();
        assert!(!error.contains(&selected.refresh_token), "{change}");
        assert_eq!(
            std::fs::read(fixture.cache()).ok(),
            stored_after_change,
            "{change}"
        );
        assert_eq!(auth_bytes(), auth_before, "{change}");
    }
}

#[tokio::test]
async fn external_refresh_checks_approval_rejection_and_cancellation_before_publication() {
    for change in ["revoke-before", "rejected", "error", "cancel"] {
        let fixture = ExternalFixture::new();
        let (selected, source) = fixture.source();
        let auth_before = auth_bytes();
        let foreign_before = std::fs::read(&fixture.external).unwrap();
        if change == "revoke-before" {
            crate::config::Config::revoke_external_auth_source_for_path(
                claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &fixture.external,
            )
            .unwrap();
        }
        if change == "rejected" {
            let rejected: Result<OAuthTokens> = Err(anyhow::anyhow!("invalid_grant"));
            crate::auth::refresh_state::record_refresh_outcome(
                "claude",
                &selected.refresh_token,
                &rejected,
            );
        }
        let polled = std::cell::Cell::new(false);
        let result = if change == "cancel" {
            let mut pending = Box::pin(refresh_external_with(
                &selected.refresh_token,
                &source,
                |_| async {
                    polled.set(true);
                    std::future::pending::<Result<OAuthTokens>>().await
                },
            ));
            assert!(futures::poll!(&mut pending).is_pending());
            drop(pending);
            None
        } else {
            Some(
                refresh_external_with(&selected.refresh_token, &source, |_| async {
                    polled.set(true);
                    Err(anyhow::anyhow!(
                        "invalid_grant {} {}",
                        selected.access_token,
                        selected.refresh_token
                    ))
                })
                .await,
            )
        };
        if let Some(result) = result {
            let error = result.unwrap_err().to_string();
            assert!(!error.contains(&selected.access_token));
            assert!(!error.contains(&selected.refresh_token));
        }
        assert_eq!(
            polled.get(),
            matches!(change, "cancel" | "error"),
            "{change}"
        );
        assert!(!fixture.cache().exists());
        assert_eq!(auth_bytes(), auth_before);
        assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign_before);
    }
}

#[tokio::test]
async fn external_rotation_is_reused_and_excluded_from_actual_router_export() {
    let fixture = ExternalFixture::new();
    let (selected, source) = fixture.source();
    let auth_before = auth_bytes();
    let foreign_before = std::fs::read(&fixture.external).unwrap();
    let mut sentinel = fresh_rotation();
    sentinel.access_token = "private-external-rotation-sentinel-access".into();
    sentinel.refresh_token = "private-external-rotation-sentinel-refresh".into();
    refresh_external_with(&selected.refresh_token, &source, |_| async {
        Ok(sentinel.clone())
    })
    .await
    .unwrap();
    let reused = refresh_external_with(&selected.refresh_token, &source, |_| async {
        panic!("a verified successor must not refresh the spent original token")
    })
    .await
    .unwrap();
    assert_eq!(reused.access_token, sentinel.access_token);
    assert_eq!(
        claude::load_credentials().unwrap().refresh_token,
        sentinel.refresh_token
    );
    let cache_before = std::fs::read(fixture.cache()).unwrap();
    assert!(String::from_utf8_lossy(&cache_before).contains(&sentinel.access_token));
    std::fs::write(
        fixture.sandbox.root().join("account-pool.json"),
        r#"{"members":["claude:work"]}"#,
    )
    .unwrap();
    let exported = crate::auth::router_transfer::export_at(
        fixture.sandbox.root(),
        &fixture.sandbox.config_dir(),
        &std::collections::BTreeSet::new(),
    )
    .unwrap();
    assert!(
        exported
            .names()
            .iter()
            .any(|name| name == "account-pool.json")
    );
    assert!(
        !exported
            .names()
            .iter()
            .any(|name| name == "claude-external-refresh.json")
    );
    let body: serde_json::Value = serde_json::from_slice(exported.as_bytes()).unwrap();
    for file in body["files"].as_array().unwrap() {
        let data = hex::decode(file["data"].as_str().unwrap()).unwrap();
        let text = String::from_utf8(data).unwrap();
        assert!(!text.contains(&sentinel.access_token));
        assert!(!text.contains(&sentinel.refresh_token));
    }
    assert_eq!(std::fs::read(fixture.cache()).unwrap(), cache_before);
    assert_eq!(auth_bytes(), auth_before);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign_before);
}

#[tokio::test]
async fn external_refresh_native_env_and_generic_source_recheck_consent() {
    for native in [true, false] {
        let fixture = ExternalFixture::new();
        crate::config::Config::revoke_external_auth_source_for_path(
            claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &fixture.external,
        )
        .unwrap();
        let mut saved = claude::load_auth_file().unwrap();
        saved.anthropic_accounts[0].expires = 1;
        claude::save_auth_file(&saved).unwrap();
        let generic = crate::auth::external::ExternalAuthSource::Pi;
        let generic_path = generic.path().unwrap();
        if native {
            crate::env::set_var(
                "CLAUDE_CODE_OAUTH_TOKEN",
                serde_json::json!({"claudeAiOauth": {
                    "accessToken":"native-source-access", "refreshToken":"native-source-refresh",
                    "expiresAt":chrono::Utc::now().timestamp_millis()+120_000
                }})
                .to_string(),
            );
            claude::trust_native_source().unwrap();
        } else {
            assert!(generic_path.starts_with(fixture.sandbox.root()));
            std::fs::create_dir_all(generic_path.parent().unwrap()).unwrap();
            std::fs::write(&generic_path, serde_json::json!({"anthropic": {
                "type":"oauth", "access":"generic-source-access", "refresh":"generic-source-refresh",
                "expires":chrono::Utc::now().timestamp_millis()+120_000
            }}).to_string()).unwrap();
            crate::auth::external::trust_external_auth_source(generic).unwrap();
        }
        let unrelated = crate::auth::external::ExternalAuthSource::OpenCode;
        let unrelated_path = unrelated.path().unwrap();
        if !native {
            assert!(unrelated_path.starts_with(fixture.sandbox.root()));
            std::fs::create_dir_all(unrelated_path.parent().unwrap()).unwrap();
            std::fs::write(&unrelated_path, "{}").unwrap();
            crate::auth::external::trust_external_auth_source(unrelated).unwrap();
        }
        let (selected, source) = fixture.source();
        if !native {
            crate::config::Config::revoke_external_auth_source_for_path(
                unrelated.source_id(),
                &unrelated_path,
            )
            .unwrap();
            std::fs::remove_file(&unrelated_path).unwrap();
        }
        let before = auth_bytes();
        refresh_external_with(&selected.refresh_token, &source, |token| async move {
            assert_eq!(
                token,
                if native {
                    "native-source-refresh"
                } else {
                    "generic-source-refresh"
                }
            );
            Ok(fresh_rotation())
        })
        .await
        .unwrap();
        assert_eq!(
            claude::load_credentials().unwrap().access_token,
            "rotated-access"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(fixture.cache())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
        let cache_before = std::fs::read(fixture.cache()).unwrap();
        if native {
            crate::config::Config::revoke_external_auth_source(
                claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
            )
            .unwrap();
        } else {
            crate::config::Config::revoke_external_auth_source_for_path(
                generic.source_id(),
                &generic_path,
            )
            .unwrap();
        }
        assert!(
            refresh_external_with(&selected.refresh_token, &source, |_| async {
                panic!("revoked external sources cannot reach the refresh endpoint")
            })
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(fixture.cache()).unwrap(), cache_before);
        assert_eq!(auth_bytes(), before);
    }
}

#[tokio::test]
async fn claude_refresh_cas_external_priority_changes_keep_the_original_login() {
    use crate::auth::external::ExternalAuthSource;
    use crate::config::Config;
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _trust = EnvGuard::set("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES", None);
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
    let config_dir = sandbox.root().join("unused-native-config");
    let _config = EnvGuard::set("CLAUDE_CONFIG_DIR", Some(config_dir.as_os_str()));
    for source in [ExternalAuthSource::OpenClaw, ExternalAuthSource::Hermes] {
        let entry = if source == ExternalAuthSource::OpenClaw {
            serde_json::json!({"type":"oauth", "access":"external-access",
                "refresh":"external-refresh", "expires":1})
        } else {
            serde_json::json!({"auth_type":"oauth_external", "access_token":"external-access",
                "refresh_token":"external-refresh", "expires_at_ms":1})
        };
        let other: serde_json::Value =
            serde_json::from_str(&entry.to_string().replace("external-", "other-")).unwrap();
        let original = if source == ExternalAuthSource::OpenClaw {
            serde_json::json!({"profiles":{"anthropic:default":entry}})
        } else {
            serde_json::json!({"credential_pool":{"anthropic":[entry]}})
        };
        let reordered = if source == ExternalAuthSource::OpenClaw {
            serde_json::json!({"profiles":{"anthropic:default":other,
                "anthropic:secondary":entry}})
        } else {
            serde_json::json!({"credential_pool":{"anthropic":[other,entry]}})
        };
        let path = if source == ExternalAuthSource::OpenClaw {
            sandbox
                .root()
                .join("external/.openclaw/agents/main/agent/auth-profiles.json")
        } else {
            source.path().unwrap()
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for change in [
            "secondary-before",
            "reordered-during",
            "revoked",
            "replaced",
            "other-provider",
            "non-oauth",
        ] {
            claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
            let mut initial = if change == "secondary-before" {
                reordered.clone()
            } else {
                original.clone()
            };
            if change == "other-provider" {
                if source == ExternalAuthSource::OpenClaw {
                    initial["profiles"]["anthropic:default"]["provider"] =
                        serde_json::json!("openai");
                } else {
                    initial["credential_pool"]["openai"] =
                        initial["credential_pool"]["anthropic"].take();
                }
            }
            if change == "non-oauth" {
                if source == ExternalAuthSource::OpenClaw {
                    initial["profiles"]["anthropic:default"]["type"] = serde_json::json!("api_key");
                } else {
                    initial["credential_pool"]["anthropic"][0]["auth_type"] =
                        serde_json::json!("api_key");
                }
            }
            std::fs::write(&path, initial.to_string()).unwrap();
            Config::allow_external_auth_source_for_path(source.source_id(), &path).unwrap();
            let mut polled = false;
            let mut before = auth_bytes();
            let result = refresh_claude_tokens_with("external-refresh", "work", async {
                polled = true;
                let updated = if change == "replaced" {
                    reordered
                        .to_string()
                        .replace("external-refresh", "replacement-refresh")
                } else {
                    reordered.to_string()
                };
                std::fs::write(&path, updated).unwrap();
                if change == "revoked" {
                    Config::revoke_external_auth_source_for_path(source.source_id(), &path)
                        .unwrap();
                }
                before = auth_bytes();
                Ok(rotated())
            })
            .await;
            assert_eq!(
                polled,
                !matches!(change, "other-provider" | "non-oauth"),
                "{source:?} {change}"
            );
            if matches!(change, "secondary-before" | "reordered-during") {
                result.unwrap();
                assert_eq!(
                    claude::load_auth_file().unwrap().anthropic_accounts[0].refresh,
                    "rotated-refresh"
                );
            } else {
                assert!(result.is_err(), "{source:?} {change}");
                assert_eq!(auth_bytes(), before, "{source:?} {change}");
            }
        }
        Config::revoke_external_auth_source_for_path(source.source_id(), &path).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn external_source_witness_survives_member_reordering_without_crossing_credentials() {
    use crate::auth::external::ExternalAuthSource;
    use crate::config::Config;
    for kind in [ExternalAuthSource::OpenClaw, ExternalAuthSource::Hermes] {
        for change in [
            "before",
            "during",
            "access",
            "removed",
            "revoked",
            "successors",
        ] {
            let fixture = ExternalFixture::new();
            Config::revoke_external_auth_source_for_path(
                claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &fixture.external,
            )
            .unwrap();
            let mut auth = claude::load_auth_file().unwrap();
            auth.anthropic_accounts[0].expires = 1;
            claude::save_auth_file(&auth).unwrap();
            let entry = if kind == ExternalAuthSource::OpenClaw {
                serde_json::json!({"type":"oauth", "access":"member-access",
                    "refresh":"member-refresh", "expires":i64::MAX})
            } else {
                serde_json::json!({"auth_type":"oauth_external", "access_token":"member-access",
                    "refresh_token":"member-refresh", "expires_at_ms":i64::MAX})
            };
            let other: serde_json::Value =
                serde_json::from_str(&entry.to_string().replace("member-", "other-")).unwrap();
            let original = if kind == ExternalAuthSource::OpenClaw {
                serde_json::json!({"profiles":{"anthropic:default":entry}})
            } else {
                serde_json::json!({"credential_pool":{"anthropic":[entry]}})
            };
            let reordered = if kind == ExternalAuthSource::OpenClaw {
                serde_json::json!({"profiles":{"anthropic:default":other,
                    "anthropic:secondary":entry}})
            } else {
                serde_json::json!({"credential_pool":{"anthropic":[other,entry]}})
            };
            let path = if kind == ExternalAuthSource::OpenClaw {
                fixture
                    .sandbox
                    .root()
                    .join("external/.openclaw/agents/main/agent/auth-profiles.json")
            } else {
                kind.path().unwrap()
            };
            assert!(path.starts_with(fixture.sandbox.root()));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, original.to_string()).unwrap();
            Config::allow_external_auth_source_for_path(kind.source_id(), &path).unwrap();
            let (selected, source) = fixture.source();
            assert_eq!(selected.refresh_token, "member-refresh");
            if change == "before" {
                std::fs::write(&path, reordered.to_string()).unwrap();
            }
            let before = auth_bytes();
            let mut foreign_after = Vec::new();
            let result = refresh_external_with(&selected.refresh_token, &source, |token| {
                assert_eq!(token, "member-refresh");
                async {
                    let updated = match change {
                        "access" => reordered
                            .to_string()
                            .replace("member-access", "replacement-access"),
                        "removed" => reordered.to_string().replace("member-", "removed-"),
                        _ => reordered.to_string(),
                    };
                    std::fs::write(&path, updated).unwrap();
                    if change == "revoked" {
                        Config::revoke_external_auth_source_for_path(kind.source_id(), &path)
                            .unwrap();
                    }
                    foreign_after = std::fs::read(&path).unwrap();
                    Ok(fresh_rotation())
                }
            })
            .await;
            assert_eq!(auth_bytes(), before, "{kind:?} {change}");
            assert_eq!(
                std::fs::read(&path).unwrap(),
                foreign_after,
                "{kind:?} {change}"
            );
            if matches!(change, "before" | "during" | "successors") {
                assert_eq!(result.unwrap().access_token, "rotated-access");
                assert_eq!(source.reload().unwrap().access_token, "rotated-access");
                // Startup still selects the new preferred member, with its own rotation.
                let (preferred, preferred_source) = fixture.source();
                assert_eq!(preferred.refresh_token, "other-refresh");
                if change == "successors" {
                    let mut successor = fresh_rotation();
                    successor.access_token = "other-successor-access".into();
                    successor.refresh_token = "other-successor-refresh".into();
                    refresh_external_with(
                        &preferred.refresh_token,
                        &preferred_source,
                        |token| async move {
                            assert_eq!(token, "other-refresh");
                            Ok(successor)
                        },
                    )
                    .await
                    .unwrap();
                    assert_eq!(source.reload().unwrap().access_token, "rotated-access");
                    assert_eq!(
                        preferred_source.reload().unwrap().access_token,
                        "other-successor-access"
                    );
                }
            } else {
                assert!(result.is_err(), "{kind:?} {change}");
                assert!(!fixture.cache().exists(), "{kind:?} {change}");
            }
        }
    }
}
