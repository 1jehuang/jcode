use super::*;

#[path = "claude_external_selection_tests.rs"]
mod external_selection;

#[path = "claude_shared_grant_tests.rs"]
mod shared_grant;

#[path = "claude_standalone_grant_tests.rs"]
mod standalone_grant;

#[path = "claude_admission_tests.rs"]
mod admission;

#[path = "claude_intermediate_grant_tests.rs"]
mod intermediate_grant;

#[tokio::test]
async fn cancelled_external_waiter_keeps_the_owned_flight_through_publication() {
    let fixture = ExternalFixture::new();
    let (selected, source) = fixture.source();
    let before = auth_bytes();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let captured = source.clone();
    let task = tokio::spawn(run_refresh_transaction(async move {
        let result = refresh_external_with(&selected.refresh_token, &captured, |_| async {
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(fresh_rotation())
        })
        .await;
        done_tx.send(result.is_ok()).unwrap();
        result
    }));
    started_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    assert!(done_rx.await.unwrap());
    assert_eq!(source.reload().unwrap().access_token, "rotated-access");
    let reused = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("a cancelled waiter must not leave the original grant spendable")
    })
    .await
    .unwrap();
    assert_eq!(reused.access_token, "rotated-access");
    assert_eq!(auth_bytes(), before);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn external_refresh_rejects_an_empty_grant_before_exchange() {
    let fixture = ExternalFixture::new();
    let text = std::fs::read_to_string(&fixture.external).unwrap();
    std::fs::write(
        &fixture.external,
        text.replace("external-source-refresh", ""),
    )
    .unwrap();
    let (selected, source) = fixture.source();
    assert!(selected.refresh_token.is_empty());
    let before = auth_bytes();
    let error = refresh_external_with("", &source, |_| async {
        panic!("an empty grant must never reach the provider")
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("No refresh token"));
    assert_eq!(auth_bytes(), before);
    assert!(!fixture.cache().exists());
}

#[tokio::test]
async fn access_only_source_does_not_block_its_saved_account_refresh() {
    let fixture = ExternalFixture::new();
    // Approved access-only copy of the saved "work" login (seeded access is "original-access").
    std::fs::write(
        &fixture.external,
        serde_json::json!({"claudeAiOauth": {
            "accessToken": "original-access", "refreshToken": "",
            "expiresAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "scopes": ["user:inference"]
        }})
        .to_string(),
    )
    .unwrap();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let calls = std::cell::Cell::new(0);
    let refreshed = refresh_claude_tokens_for_account_with("original-refresh", "work", |grant| {
        assert_eq!(grant, "original-refresh");
        calls.set(calls.get() + 1);
        async { Ok(fresh_rotation()) }
    })
    .await
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(refreshed.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account("work")
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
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
