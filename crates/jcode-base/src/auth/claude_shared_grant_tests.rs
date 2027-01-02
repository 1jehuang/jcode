use super::*;

fn saved_sibling() -> ExternalFixture {
    let fixture = ExternalFixture::new();
    let mut auth = claude::load_auth_file().unwrap();
    let mut sibling = login("sibling", "external-source-refresh");
    sibling.access = "external-source-access".into();
    auth.anthropic_accounts.push(sibling);
    claude::save_auth_file(&auth).unwrap();
    fixture
}

#[tokio::test]
async fn shared_grant_external_first_keeps_the_saved_sibling_usable() {
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    let default = claude::load_credentials_for_account("work").unwrap();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let result = refresh_external_with("external-source-refresh", &source, |token| async move {
        assert_eq!(token, "external-source-refresh");
        let auth: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
        assert!(
            auth["grant_lineage"]["links"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| v.is_object()),
            "shared binding must be durable before exchanging the grant"
        );
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    let saved = claude::load_credentials_for_account("sibling").unwrap();
    assert_eq!(
        saved.refresh_token, result.refresh_token,
        "saved sibling must retain the verified successor, not a spent original grant"
    );
    assert_eq!(
        claude::load_credentials_for_account("work")
            .unwrap()
            .access_token,
        default.access_token
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn shared_grant_saved_first_is_visible_to_a_fresh_external_loader() {
    let fixture = saved_sibling();
    let foreign = std::fs::read(&fixture.external).unwrap();
    refresh_account_with("external-source-refresh", "sibling", |token| async move {
        assert_eq!(token, "external-source-refresh");
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(
        claude::load_credentials().unwrap().refresh_token,
        "rotated-refresh",
        "fresh external loading must follow the verified saved rotation"
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[test]
fn shared_grant_lost_binding_and_same_label_replacement_have_identical_legacy_state() {
    let fixture = saved_sibling();
    let original_auth = auth_bytes();
    let original_foreign = std::fs::read(&fixture.external).unwrap();
    let tokens = fresh_rotation();
    let saved = claude::capture_refresh_account("sibling", "external-source-refresh").unwrap();
    claude::commit_captured_refresh(
        "sibling",
        saved.as_ref(),
        "external-source-refresh",
        &tokens,
    )
    .unwrap();
    let rotated_auth = auth_bytes();
    let rotated_overlay = std::fs::read(fixture.cache()).ok();
    std::fs::write(fixture.sandbox.root().join("auth.json"), &original_auth).unwrap();
    let mut replacement = claude::load_auth_file().unwrap();
    let sibling = replacement
        .anthropic_accounts
        .iter_mut()
        .find(|a| a.label == "sibling")
        .unwrap();
    sibling.access = "rotated-access".into();
    sibling.refresh = "rotated-refresh".into();
    sibling.expires = tokens.expires_at;
    claude::save_auth_file(&replacement).unwrap();
    // Rotation and unrelated replacement cannot be distinguished by label/email/expiry.
    assert_eq!(auth_bytes(), rotated_auth);
    assert_eq!(std::fs::read(fixture.cache()).ok(), rotated_overlay);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), original_foreign);
}

#[test]
fn shared_grant_private_bookkeeping_preserves_export_and_credential_fingerprints() {
    use crate::auth::transfer::{self, TransferProvider};
    let fixture = saved_sibling();
    let mut auth = claude::load_auth_file().unwrap();
    auth.anthropic_accounts[1].expires = i64::MAX;
    claude::save_auth_file(&auth).unwrap();
    let original = auth.anthropic_accounts[1].clone();
    let mut headers = reqwest::header::HeaderMap::new();
    for window in ["5h", "7d"] {
        headers.insert(
            reqwest::header::HeaderName::from_bytes(
                format!("anthropic-ratelimit-unified-{window}-utilization").as_bytes(),
            )
            .unwrap(),
            "0.37".parse().unwrap(),
        );
        headers.insert(
            reqwest::header::HeaderName::from_bytes(
                format!("anthropic-ratelimit-unified-{window}-reset").as_bytes(),
            )
            .unwrap(),
            (chrono::Utc::now().timestamp() + 3600)
                .to_string()
                .parse()
                .unwrap(),
        );
    }
    crate::usage::record_anthropic_response_limits(&original.access, None, &headers);
    let cached = crate::usage::cached_account_usage_snapshot(
        crate::usage::MultiAccountProviderKind::Anthropic,
        &original.label,
    )
    .unwrap();
    assert!(cached.five_hour_ratio.is_some());
    let identity = claude::account_identity(&original);
    let before = transfer::export_cloud_account_at(
        fixture.sandbox.root(),
        TransferProvider::Claude,
        Some("sibling"),
    )
    .unwrap();
    let desktop = transfer::export_account_at(
        fixture.sandbox.root(),
        TransferProvider::Claude,
        Some("sibling"),
    )
    .unwrap();
    let (_, source) = fixture.source();
    source.bind_saved().unwrap();
    let after = transfer::export_cloud_account_at(
        fixture.sandbox.root(),
        TransferProvider::Claude,
        Some("sibling"),
    )
    .unwrap();
    assert_eq!(before.as_bytes(), after.as_bytes());
    assert_eq!(
        desktop.as_bytes(),
        transfer::export_account_at(
            fixture.sandbox.root(),
            TransferProvider::Claude,
            Some("sibling")
        )
        .unwrap()
        .as_bytes()
    );
    let account = claude::load_auth_file().unwrap().anthropic_accounts[1].clone();
    assert_eq!(identity, claude::account_identity(&account));
    assert_eq!(original.access, account.access);
    assert_eq!(original.label, account.label);
    let retained = crate::usage::cached_account_usage_snapshot(
        crate::usage::MultiAccountProviderKind::Anthropic,
        &account.label,
    )
    .unwrap();
    assert_eq!(cached.five_hour_ratio, retained.five_hour_ratio);
    assert_eq!(cached.seven_day_ratio, retained.seven_day_ratio);
    assert_eq!(cached.resets_at, retained.resets_at);
    let mut raw: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    raw["unrelated_unknown_field"] = serde_json::json!("must-not-be-preserved");
    std::fs::write(fixture.sandbox.root().join("auth.json"), raw.to_string()).unwrap();
    claude::save_auth_file(&claude::load_auth_file().unwrap()).unwrap();
    assert!(!String::from_utf8_lossy(&auth_bytes()).contains("must-not-be-preserved"));
    let copy = tempfile::tempdir().unwrap();
    std::fs::write(copy.path().join("auth.json"), auth_bytes()).unwrap();
    {
        let _foreign_home = EnvGuard::set("JCODE_HOME", Some(copy.path().as_os_str()));
        let imported = claude::load_auth_file().unwrap();
        assert!(
            serde_json::to_value(imported)
                .unwrap()
                .get("grant_lineage")
                .is_none(),
            "copied private lineage must never become another home's authority"
        );
        assert!(source.reload().is_err());
    }
    assert_eq!(
        source.reload().unwrap().refresh_token,
        "external-source-refresh"
    );
}

#[tokio::test]
async fn shared_grant_post_exchange_overlay_failure_keeps_the_saved_successor() {
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    let mut exchanged = false;
    let result = refresh_external_with("external-source-refresh", &source, |_| async {
        exchanged = true;
        std::fs::create_dir(fixture.cache()).unwrap();
        Ok(fresh_rotation())
    })
    .await;
    assert!(exchanged);
    assert_eq!(
        claude::load_credentials_for_account("sibling")
            .unwrap()
            .refresh_token,
        "rotated-refresh",
        "an unavailable second file must not lose an exchanged shared grant"
    );
    assert!(result.is_ok());
    let retry = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("a verified auth successor must survive unavailable overlay storage")
    })
    .await
    .unwrap();
    assert_eq!(retry.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials().unwrap().refresh_token,
        "rotated-refresh"
    );
}

#[tokio::test]
async fn shared_grant_auth_io_failure_prevents_exchange_and_retry_preserves_original_source() {
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    let path = fixture.sandbox.root().join("auth.json");
    let backup = fixture.sandbox.root().join("auth-json-backup");
    std::fs::rename(&path, &backup).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(
        refresh_external_with("external-source-refresh", &source, |_| async {
            panic!("auth I/O failure must prevent exchange")
        })
        .await
        .is_err()
    );
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&backup, &path).unwrap();
    refresh_external_with("external-source-refresh", &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
}

#[tokio::test]
async fn shared_grant_ambiguous_saved_matches_refuse_the_endpoint() {
    let fixture = saved_sibling();
    let mut auth = claude::load_auth_file().unwrap();
    let mut duplicate = auth.anthropic_accounts[1].clone();
    duplicate.label = "duplicate".into();
    auth.anthropic_accounts.push(duplicate);
    claude::save_auth_file(&auth).unwrap();
    let before = auth_bytes();
    let mut called = false;
    let result = match claude::load_credentials_with_source() {
        Err(error) => Err(error),
        Ok((_, claude::ClaudeRefreshSource::External(source))) => {
            refresh_external_with("external-source-refresh", &source, |_| async {
                called = true;
                Ok(fresh_rotation())
            })
            .await
        }
        _ => panic!("the approved external source must retain its selection"),
    };
    assert!(!called, "ambiguous shared grants must fail before exchange");
    assert!(result.is_err());
    assert_eq!(auth_bytes(), before);
    assert!(!fixture.cache().exists());
}

#[tokio::test]
async fn shared_grant_repeated_orders_rename_and_replacement_controls() {
    for change in [
        "rename",
        "replace",
        "same-token-replace",
        "remove",
        "clear",
        "same-token-setter",
        "revoke",
    ] {
        let fixture = saved_sibling();
        let (_, source) = fixture.source();
        let mut after = Vec::new();
        let result = refresh_external_with("external-source-refresh", &source, |_| async {
            match change {
                "rename" => {
                    let mut auth = claude::load_auth_file().unwrap();
                    auth.anthropic_accounts[1].label = "renamed-sibling".into();
                    claude::save_auth_file(&auth).unwrap();
                }
                "replace" | "same-token-replace" => {
                    let mut account =
                        claude::load_auth_file().unwrap().anthropic_accounts[1].clone();
                    if change == "replace" {
                        account.access = "replacement-access".into();
                        account.refresh = "replacement-refresh".into();
                    }
                    claude::upsert_account(account).unwrap();
                }
                "remove" => claude::remove_account("sibling").unwrap(),
                "clear" => {
                    claude::clear_accounts().unwrap();
                }
                "same-token-setter" => claude::update_account_tokens(
                    "sibling",
                    "external-source-access",
                    "external-source-refresh",
                    1,
                )
                .unwrap(),
                "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                    claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                    &fixture.external,
                )
                .unwrap(),
                _ => unreachable!(),
            }
            after = auth_bytes();
            Ok(fresh_rotation())
        })
        .await;
        if change == "rename" {
            result.unwrap();
            assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
            let mut next = fresh_rotation();
            next.access_token = "next-access".into();
            next.refresh_token = "next-refresh".into();
            refresh_account_with("rotated-refresh", "renamed-sibling", |token| async move {
                assert_eq!(token, "rotated-refresh");
                Ok(next)
            })
            .await
            .unwrap();
            assert_eq!(source.reload().unwrap().refresh_token, "next-refresh");
            assert_eq!(
                claude::load_credentials().unwrap().refresh_token,
                "next-refresh"
            );
        } else {
            assert!(result.is_err(), "{change}");
            assert_eq!(auth_bytes(), after, "{change}");
            assert!(source.reload().is_err(), "{change}");
        }
        assert!(!fixture.cache().exists());
    }
}

#[tokio::test]
async fn shared_grant_both_flight_orders_join_once_after_a_rename() {
    for external_first in [true, false] {
        let fixture = saved_sibling();
        let (_, source) = fixture.source();
        let (send, recv) = tokio::sync::oneshot::channel();
        let request = |_| async {
            recv.await.unwrap();
            Ok(fresh_rotation())
        };
        let mut first: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<OAuthTokens>> + '_>,
        > = if external_first {
            Box::pin(refresh_external_with(
                "external-source-refresh",
                &source,
                request,
            ))
        } else {
            Box::pin(refresh_account_with(
                "external-source-refresh",
                "sibling",
                request,
            ))
        };
        assert!(futures::poll!(&mut first).is_pending());
        let mut auth = claude::load_auth_file().unwrap();
        auth.anthropic_accounts[1].label = "renamed-sibling".into();
        claude::save_auth_file(&auth).unwrap();
        let mut second: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<OAuthTokens>> + '_>,
        > = if external_first {
            Box::pin(refresh_account_with(
                "external-source-refresh",
                "renamed-sibling",
                |_| async { panic!("duplicate saved exchange") },
            ))
        } else {
            Box::pin(refresh_external_with(
                "external-source-refresh",
                &source,
                |_| async { panic!("duplicate external exchange") },
            ))
        };
        assert!(futures::poll!(&mut second).is_pending());
        send.send(()).unwrap();
        assert_eq!(first.await.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(second.await.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
        assert_eq!(
            claude::load_credentials_for_account("work")
                .unwrap()
                .refresh_token,
            "original-refresh"
        );
        assert!(!fixture.cache().exists());
    }
}

#[tokio::test]
async fn shared_grant_owned_cancellation_finishes_the_exchange_and_saved_publication() {
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let (a, b) = (started.clone(), release.clone());
    let owned_source = source.clone();
    let outer = tokio::spawn(async move {
        crate::auth::oauth::refresh_claude_source_owned_with(
            "external-source-refresh".into(),
            claude::ClaudeRefreshSource::External(owned_source),
            |_| async move {
                a.notify_one();
                b.notified().await;
                Ok(fresh_rotation())
            },
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    outer.abort();
    assert!(outer.await.unwrap_err().is_cancelled());
    release.notify_one();
    let joined = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("cancelled caller must not cause another exchange")
    })
    .await
    .unwrap();
    assert_eq!(joined.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account("sibling")
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
    assert!(!fixture.cache().exists());
}

#[tokio::test]
async fn shared_grant_exports_exclude_private_lineage_and_cloud_mutations_keep_local_rules() {
    use crate::auth::{router_transfer, transfer};
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    refresh_external_with("external-source-refresh", &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    let store: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    let sentinel = store["grant_lineage"]["links"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let desktop = transfer::export_account_at(
        fixture.sandbox.root(),
        transfer::TransferProvider::Claude,
        Some("sibling"),
    )
    .unwrap();
    let cloud = transfer::export_cloud_account_at(
        fixture.sandbox.root(),
        transfer::TransferProvider::Claude,
        Some("sibling"),
    )
    .unwrap();
    let router = router_transfer::export_at(
        fixture.sandbox.root(),
        &fixture.sandbox.config_dir(),
        &std::collections::BTreeSet::new(),
    )
    .unwrap();
    for bytes in [desktop.as_bytes(), cloud.as_bytes(), router.as_bytes()] {
        let text = std::str::from_utf8(bytes).unwrap();
        assert!(!text.contains("grant_lineage"));
        assert!(!text.contains(sentinel));
    }
    let mut returned: serde_json::Value = serde_json::from_slice(cloud.as_bytes()).unwrap();
    returned["credential"]["access"] = serde_json::json!("cloud-successor-access");
    returned["credential"]["refresh"] = serde_json::json!("cloud-successor-refresh");
    returned["credential"]["grant_lineage"] = store["grant_lineage"].clone();
    let bytes = serde_json::to_vec(&returned).unwrap();
    transfer::import_cloud_return_at(
        fixture.sandbox.root(),
        transfer::TransferProvider::Claude,
        "sibling",
        &bytes,
        &cloud,
    )
    .unwrap();
    assert_eq!(
        source.reload().unwrap().refresh_token,
        "cloud-successor-refresh"
    );
    let value: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    assert!(
        value["anthropic_accounts"][1]
            .get("grant_lineage")
            .is_none()
    );
    transfer::import_cloud_handoff_at(
        fixture.sandbox.root(),
        transfer::TransferProvider::Claude,
        "sibling",
        &bytes,
    )
    .unwrap();
    assert!(
        source.reload().is_err(),
        "even equal-token explicit handoff must revoke the previous binding"
    );
    let target = tempfile::tempdir().unwrap();
    transfer::import_at(
        target.path(),
        transfer::TransferProvider::Claude,
        desktop.as_bytes(),
    )
    .unwrap();
    let imported = std::fs::read(target.path().join("auth.json")).unwrap();
    assert!(!String::from_utf8_lossy(&imported).contains("grant_lineage"));
}

#[tokio::test]
async fn shared_grant_preflight_invalid_lineage_refuses_the_endpoint_and_retry_recovers() {
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    let original = auth_bytes();
    let mut broken: serde_json::Value = serde_json::from_slice(&original).unwrap();
    broken["grant_lineage"] = serde_json::json!({"home":"synthetic-private-sentinel","links":[]});
    std::fs::write(fixture.sandbox.root().join("auth.json"), broken.to_string()).unwrap();
    let error = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("invalid lineage must fail before exchange")
    })
    .await
    .unwrap_err();
    assert!(!format!("{error:#}").contains("synthetic-private-sentinel"));
    std::fs::write(fixture.sandbox.root().join("auth.json"), original).unwrap();
    refresh_external_with("external-source-refresh", &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
}

#[tokio::test]
async fn standalone_copies_share_the_refresh_grant_with_separate_member_approval() {
    use crate::auth::external::ExternalAuthSource;
    let fixture = ExternalFixture::new();
    crate::config::Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.external,
    )
    .unwrap();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let kind = ExternalAuthSource::OpenClaw;
    let path = fixture
        .sandbox
        .root()
        .join("external/.openclaw/agents/main/agent/auth-profiles.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let entry = |access: &str, refresh: &str| serde_json::json!({"type":"oauth","access":access,"refresh":refresh,"expires":i64::MAX});
    let a = entry("copy-access-a", "copy-shared-refresh");
    let b = entry("copy-access-b", "copy-shared-refresh");
    std::fs::write(
        &path,
        serde_json::json!({"profiles":{"anthropic:default":a,"anthropic:second":b}}).to_string(),
    )
    .unwrap();
    crate::config::Config::allow_external_auth_source_for_path(kind.source_id(), &path).unwrap();
    let (_, source_a) = fixture.source();
    std::fs::write(
        &path,
        serde_json::json!({"profiles":{"anthropic:default":b,"anthropic:second":a}}).to_string(),
    )
    .unwrap();
    let (_, source_b) = fixture.source();
    let (send, recv) = tokio::sync::oneshot::channel();
    let mut first = Box::pin(refresh_external_with(
        "copy-shared-refresh",
        &source_a,
        |_| async {
            recv.await.unwrap();
            Ok(fresh_rotation())
        },
    ));
    assert!(futures::poll!(&mut first).is_pending());
    let mut second = Box::pin(refresh_external_with(
        "copy-shared-refresh",
        &source_b,
        |_| async { panic!("copies of one refresh grant must share one exchange") },
    ));
    assert!(futures::poll!(&mut second).is_pending());
    send.send(()).unwrap();
    first.await.unwrap();
    std::fs::write(
        &path,
        serde_json::json!({"profiles":{"anthropic:default":b}}).to_string(),
    )
    .unwrap();
    assert_eq!(second.await.unwrap().refresh_token, "rotated-refresh");
    assert!(source_a.reload().is_err());
    let mut next = fresh_rotation();
    next.refresh_token = "second-successor-refresh".into();
    refresh_external_with("rotated-refresh", &source_b, |token| async move {
        assert_eq!(token, "rotated-refresh");
        Ok(next)
    })
    .await
    .unwrap();
    assert_eq!(
        source_b.reload().unwrap().refresh_token,
        "second-successor-refresh"
    );
    let unrelated = entry("copy-access-b", "different-refresh-grant");
    std::fs::write(
        &path,
        serde_json::json!({"profiles":{"anthropic:default":unrelated,"anthropic:second":b}})
            .to_string(),
    )
    .unwrap();
    let (unrelated, _) = fixture.source();
    assert_eq!(unrelated.refresh_token, "different-refresh-grant");
    assert_eq!(
        source_b.reload().unwrap().refresh_token,
        "second-successor-refresh"
    );
    assert!(claude::list_accounts().unwrap().is_empty());
}

#[tokio::test]
async fn shared_grant_recovers_an_old_proven_overlay_without_redeeming_its_spent_grant() {
    let fixture = saved_sibling();
    let (_, source) = fixture.source();
    let stored = std::collections::BTreeMap::from([(
        source.legacy_key_for_test().to_owned(),
        fresh_rotation(),
    )]);
    crate::storage::write_json_secret(&fixture.cache(), &stored).unwrap();
    let tokens = refresh_external_with("external-source-refresh",&source, |_| async {
        panic!("a verified old overlay successor must seed the atomic saved authority before another exchange")
    }).await.unwrap();
    assert_eq!(tokens.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account("sibling")
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
    std::fs::remove_file(fixture.cache()).unwrap();
    std::fs::create_dir(fixture.cache()).unwrap();
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
    assert_eq!(
        refresh_external_with("external-source-refresh", &source, |_| async {
            panic!("spent grant retry")
        })
        .await
        .unwrap()
        .refresh_token,
        "rotated-refresh"
    );
}

#[test]
fn standalone_old_overlay_migration_requires_a_still_approved_original_pair() {
    use crate::auth::external::ExternalAuthSource;
    for original_approved in [true, false] {
        let fixture = ExternalFixture::new();
        claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
        let (_, source_a) = fixture.source();
        let kind = ExternalAuthSource::Pi;
        let path = kind.path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::json!({"anthropic":{"type":"oauth","access":"different-copy-access",
            "refresh":"external-source-refresh","expires":i64::MAX}})
            .to_string(),
        )
        .unwrap();
        crate::config::Config::allow_external_auth_source_for_path(kind.source_id(), &path)
            .unwrap();
        let mut original: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&fixture.external).unwrap()).unwrap();
        original["claudeAiOauth"]["expiresAt"] = serde_json::json!(1);
        std::fs::write(&fixture.external, original.to_string()).unwrap();
        if !original_approved {
            crate::config::Config::revoke_external_auth_source_for_path(
                claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &fixture.external,
            )
            .unwrap();
        }
        let (initial, source_b) = fixture.source();
        assert_eq!(initial.access_token, "different-copy-access");
        assert_ne!(
            source_a.legacy_key_for_test(),
            source_b.legacy_key_for_test()
        );
        let old = std::collections::BTreeMap::from([(
            source_a.legacy_key_for_test().to_owned(),
            fresh_rotation(),
        )]);
        crate::storage::write_json_secret(&fixture.cache(), &old).unwrap();
        let selected = source_b.reload().unwrap();
        assert_eq!(
            selected.refresh_token,
            if original_approved {
                "rotated-refresh"
            } else {
                "external-source-refresh"
            }
        );
        if original_approved {
            std::fs::remove_file(&fixture.external).unwrap();
            assert_eq!(source_b.reload().unwrap().refresh_token, "rotated-refresh");
            assert!(source_a.reload().is_err());
        }
        assert!(claude::list_accounts().unwrap().is_empty());
    }
}

#[tokio::test]
async fn standalone_conflicting_old_successors_and_current_grant_cycles_fail_closed() {
    use crate::auth::external::ExternalAuthSource;
    let fixture = ExternalFixture::new();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let (_, source_a) = fixture.source();
    let kind = ExternalAuthSource::Pi;
    let path = kind.path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::json!({"anthropic":{"type":"oauth","access":"different-copy-access",
        "refresh":"external-source-refresh","expires":i64::MAX}})
        .to_string(),
    )
    .unwrap();
    crate::config::Config::allow_external_auth_source_for_path(kind.source_id(), &path).unwrap();
    let mut original: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture.external).unwrap()).unwrap();
    original["claudeAiOauth"]["expiresAt"] = serde_json::json!(1);
    std::fs::write(&fixture.external, original.to_string()).unwrap();
    let (_, source_b) = fixture.source();
    let mut other = fresh_rotation();
    other.access_token = "conflicting-access".into();
    other.refresh_token = "conflicting-refresh".into();
    let old = std::collections::BTreeMap::from([
        (source_a.legacy_key_for_test().to_owned(), fresh_rotation()),
        (source_b.legacy_key_for_test().to_owned(), other),
    ]);
    crate::storage::write_json_secret(&fixture.cache(), &old).unwrap();
    assert!(
        refresh_external_with("external-source-refresh", &source_b, |_| async {
            panic!("ambiguous successor exchange")
        })
        .await
        .is_err()
    );
    let key = source_b.flight_key("external-source-refresh").unwrap();
    let next = source_b.flight_key("rotated-refresh").unwrap();
    let mut back = fresh_rotation();
    back.refresh_token = "external-source-refresh".into();
    let cycle = std::collections::BTreeMap::from([
        (key.replacen("claude-grant:", "grant:", 1), fresh_rotation()),
        (next.replacen("claude-grant:", "grant:", 1), back),
    ]);
    crate::storage::write_json_secret(&fixture.cache(), &cycle).unwrap();
    assert!(
        refresh_external_with("external-source-refresh", &source_b, |_| async {
            panic!("cyclic successor exchange")
        })
        .await
        .is_err()
    );
}

#[tokio::test]
async fn standalone_waiter_rekeys_to_the_current_grant_before_exchanging_it() {
    let fixture = ExternalFixture::new();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let (_, source) = fixture.source();
    let mut first = fresh_rotation();
    first.expires_at = 1;
    source.commit(&source.reload().unwrap(), &first).unwrap();
    let (release_old, old_gate) = tokio::sync::oneshot::channel();
    let mut held = Box::pin(crate::auth::refresh_coordinator::single_flight(
        source.flight_key("rotated-refresh").unwrap(),
        || None::<()>,
        |_| false,
        |_| async {
            old_gate.await.unwrap();
            Ok(())
        },
    ));
    assert!(futures::poll!(&mut held).is_pending());
    let mut waiter = Box::pin(refresh_external_with(
        "external-source-refresh",
        &source,
        |_| async { panic!("a stale waiter must join the current grant flight") },
    ));
    assert!(futures::poll!(&mut waiter).is_pending());
    let mut next = fresh_rotation();
    next.access_token = "next-stale-access".into();
    next.refresh_token = "next-stale-refresh".into();
    next.expires_at = 1;
    source.commit(&source.reload().unwrap(), &next).unwrap();
    let (release_current, current_gate) = tokio::sync::oneshot::channel();
    let mut current = Box::pin(refresh_external_with(
        "next-stale-refresh",
        &source,
        |token| async move {
            assert_eq!(token, "next-stale-refresh");
            current_gate.await.unwrap();
            let mut final_tokens = fresh_rotation();
            final_tokens.access_token = "final-access".into();
            final_tokens.refresh_token = "final-refresh".into();
            Ok(final_tokens)
        },
    ));
    assert!(futures::poll!(&mut current).is_pending());
    release_old.send(()).unwrap();
    held.await.unwrap();
    assert!(futures::poll!(&mut waiter).is_pending());
    release_current.send(()).unwrap();
    current.await.unwrap();
    assert_eq!(waiter.await.unwrap().refresh_token, "final-refresh");
    assert_eq!(source.reload().unwrap().refresh_token, "final-refresh");
}

#[tokio::test]
async fn shared_grant_import_while_an_old_unbound_proof_waits_promotes_both_callers() {
    let fixture = ExternalFixture::new();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let (_, source) = fixture.source();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut held = Box::pin(crate::auth::refresh_coordinator::single_flight(
        source.flight_key("external-source-refresh").unwrap(),
        || None::<()>,
        |_| false,
        |_| async {
            gate.await.unwrap();
            Ok(())
        },
    ));
    assert!(futures::poll!(&mut held).is_pending());
    let mut old = Box::pin(refresh_external_with(
        "external-source-refresh",
        &source,
        |_| async { panic!("the imported saved flight already owns the exchange") },
    ));
    assert!(futures::poll!(&mut old).is_pending());
    let native_tokens = std::fs::read_to_string(&fixture.external).unwrap();
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", Some(native_tokens.as_ref()));
    let label = claude::import_native_credentials_into_account().unwrap();
    let mut saved = Box::pin(refresh_account_with(
        "external-source-refresh",
        &label,
        |token| async move {
            assert_eq!(token, "external-source-refresh");
            Ok(fresh_rotation())
        },
    ));
    assert!(futures::poll!(&mut saved).is_pending());
    release.send(()).unwrap();
    held.await.unwrap();
    assert!(futures::poll!(&mut old).is_pending());
    assert_eq!(saved.await.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(old.await.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
    assert_eq!(
        refresh_external_with("external-source-refresh", &source, |_| async {
            panic!("old proof must retain its promoted binding")
        })
        .await
        .unwrap()
        .refresh_token,
        "rotated-refresh"
    );
    assert!(!fixture.cache().exists());
    claude::remove_account(&label).unwrap();
    assert!(source.reload().is_err());
}

#[tokio::test]
async fn shared_grant_import_during_exchange_publishes_tokens_and_links_once() {
    let fixture = ExternalFixture::new();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let (_, source) = fixture.source();
    let mut imported_label = None;
    let result = refresh_external_with("external-source-refresh", &source, |_| async {
        let mut imported = login("imported-native", "external-source-refresh");
        imported.access = "external-source-access".into();
        imported_label = Some(claude::upsert_account(imported).unwrap());
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(result.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account(imported_label.as_deref().unwrap())
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
    assert!(!fixture.cache().exists());
}

#[tokio::test]
async fn shared_grant_old_opaque_row_never_downgrades_a_verified_current_chain_on_import() {
    let fixture = ExternalFixture::new();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let (_, source) = fixture.source();
    let old = std::collections::BTreeMap::from([(
        source.legacy_key_for_test().to_owned(),
        fresh_rotation(),
    )]);
    crate::storage::write_json_secret(&fixture.cache(), &old).unwrap();
    let mut current = fresh_rotation();
    current.access_token = "current-chain-access".into();
    current.refresh_token = "current-chain-refresh".into();
    source.commit(&source.reload().unwrap(), &current).unwrap();
    let native_tokens = std::fs::read_to_string(&fixture.external).unwrap();
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", Some(native_tokens.as_ref()));
    let label = claude::import_native_credentials_into_account().unwrap();
    let result = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("verified current chain must recover without exchanging any old grant")
    })
    .await
    .unwrap();
    assert_eq!(result.refresh_token, "current-chain-refresh");
    assert_eq!(
        claude::load_credentials_for_account(&label)
            .unwrap()
            .refresh_token,
        "current-chain-refresh"
    );
    assert_eq!(
        source.reload().unwrap().refresh_token,
        "current-chain-refresh"
    );
    let stored: std::collections::BTreeMap<String, OAuthTokens> =
        crate::storage::read_json(&fixture.cache()).unwrap();
    assert_eq!(
        stored[source.legacy_key_for_test()].refresh_token,
        "rotated-refresh",
        "old row retained but cannot become authority again"
    );
}

#[tokio::test]
async fn shared_grant_omitted_scopes_retain_the_current_set_in_result_and_reload() {
    for legacy in [false, true] {
        let fixture = ExternalFixture::new();
        let (_, source) = fixture.source();
        let mut first = fresh_rotation();
        first.scopes = vec!["scope:B".into()];
        if legacy {
            crate::storage::write_json_secret(
                &fixture.cache(),
                &std::collections::BTreeMap::from([(
                    source.legacy_key_for_test().to_owned(),
                    first.clone(),
                )]),
            )
            .unwrap();
        } else {
            refresh_external_with("external-source-refresh", &source, |_| async {
                Ok(first.clone())
            })
            .await
            .unwrap();
        }
        assert_eq!(source.reload().unwrap().scopes, first.scopes);
        let mut next = fresh_rotation();
        next.access_token = "scopes-current-access".into();
        next.refresh_token = "scopes-current-refresh".into();
        let returned = refresh_external_with("rotated-refresh", &source, |_| async { Ok(next) })
            .await
            .unwrap();
        assert_eq!(
            returned.scopes, first.scopes,
            "immediate result, legacy={legacy}"
        );
        assert_eq!(source.reload().unwrap().scopes, first.scopes);
        assert_eq!(claude::load_credentials().unwrap().scopes, first.scopes);
        assert_eq!(
            std::fs::read_to_string(&fixture.external)
                .unwrap()
                .matches("scope:B")
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn standalone_same_refresh_result_is_terminal_and_can_rotate_later() {
    let fixture = ExternalFixture::new();
    let (_, source) = fixture.source();
    let mut same = fresh_rotation();
    same.access_token = "same-grant-new-access".into();
    same.refresh_token = "external-source-refresh".into();
    let immediate =
        refresh_external_with("external-source-refresh", &source, |_| async { Ok(same) })
            .await
            .unwrap();
    assert_eq!(immediate.access_token, "same-grant-new-access");
    assert_eq!(immediate.scopes, vec!["user:inference"]);
    assert_eq!(
        source.reload().unwrap().access_token,
        immediate.access_token
    );
    assert_eq!(
        claude::load_credentials().unwrap().access_token,
        immediate.access_token
    );
    let next = refresh_external_with("external-source-refresh", &source, |token| async move {
        assert_eq!(token, "external-source-refresh");
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(source.reload().unwrap().refresh_token, next.refresh_token);
    assert_eq!(
        claude::load_credentials().unwrap().refresh_token,
        "rotated-refresh"
    );
    crate::config::Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.external,
    )
    .unwrap();
    assert!(source.reload().is_err());
}
