use super::*;

fn shared_fixture() -> (ExternalFixture, jcode_provider_core::AccountPin, String) {
    let fixture = ExternalFixture::new();
    claude::update_account_tokens(
        "work",
        "external-source-access",
        "external-source-refresh",
        1,
    )
    .unwrap();
    let pin = crate::auth::account_pins::claude_pin("work").unwrap();
    let default = claude::upsert_account(login("default", "unrelated-refresh")).unwrap();
    claude::set_active_account(&default).unwrap();
    (fixture, pin, default)
}

#[tokio::test]
async fn shared_grant_external_first_keeps_the_saved_record_refreshable() {
    let (fixture, pin, default) = shared_fixture();
    let (selected, source) = fixture.source();
    let foreign = std::fs::read(&fixture.external).unwrap();
    refresh_external_with(&selected.refresh_token, &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    let (saved, _) = crate::auth::account_pins::load_claude(&pin).unwrap();
    assert_eq!(saved.refresh_token, "rotated-refresh");
    let joined =
        refresh_claude_tokens_for_account_with("external-source-refresh", "work", |_| async {
            panic!("the saved reference must join the external rotation")
        })
        .await
        .unwrap();
    assert_eq!(joined.refresh_token, saved.refresh_token);
    assert_eq!(
        claude::load_auth_file().unwrap().active_anthropic_account,
        Some(default)
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn shared_grant_saved_first_keeps_external_rotation_across_generations() {
    let (fixture, pin, default) = shared_fixture();
    let (_, source) = fixture.source();
    let foreign = std::fs::read(&fixture.external).unwrap();
    for (observed, next) in [
        ("external-source-refresh", "first-successor"),
        ("first-successor", "second-successor"),
    ] {
        let tokens = refresh_claude_tokens_for_account_with(observed, "work", |_| async {
            let mut tokens = fresh_rotation();
            tokens.refresh_token = next.into();
            Ok(tokens)
        })
        .await
        .unwrap();
        assert_eq!(source.reload().unwrap().refresh_token, next);
        let (_, reloaded) = fixture.source();
        let joined = refresh_external_with(observed, &reloaded, |_| async {
            panic!("the external reference must join the saved rotation")
        })
        .await
        .unwrap();
        assert_eq!(joined.refresh_token, tokens.refresh_token);
    }
    assert_eq!(crate::auth::account_pins::claude_pin("work").unwrap(), pin);
    assert_eq!(
        claude::load_auth_file().unwrap().active_anthropic_account,
        Some(default)
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn shared_grant_rename_and_both_flight_orders_exchange_once() {
    use std::cell::Cell;
    for external_first in [true, false] {
        let (fixture, pin, default) = shared_fixture();
        let (_, source) = fixture.source();
        let calls = Cell::new(0);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let request = |_| async {
            calls.set(calls.get() + 1);
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(fresh_rotation())
        };
        let leader = async {
            if external_first {
                refresh_external_with("external-source-refresh", &source, request).await
            } else {
                refresh_claude_tokens_for_account_with("external-source-refresh", "work", request)
                    .await
            }
        };
        tokio::pin!(leader);
        assert!(futures::poll!(leader.as_mut()).is_pending());
        started_rx.await.unwrap();
        refresh_claude_tokens_for_account_with("unrelated-refresh", &default, |_| async {
            let mut tokens = fresh_rotation();
            tokens.access_token = "unrelated-successor-access".into();
            tokens.refresh_token = "unrelated-successor-refresh".into();
            Ok(tokens)
        })
        .await
        .unwrap();
        claude::rename_account("work", "renamed").unwrap();
        let request = |_| async {
            calls.set(calls.get() + 1);
            Ok(fresh_rotation())
        };
        let follower = async {
            if external_first {
                refresh_claude_tokens_for_account_with(
                    "external-source-refresh",
                    "renamed",
                    request,
                )
                .await
            } else {
                refresh_external_with("external-source-refresh", &source, request).await
            }
        };
        tokio::pin!(follower);
        assert!(
            futures::poll!(follower.as_mut()).is_pending(),
            "aliases must share the saved UUID flight"
        );
        release_tx.send(()).unwrap();
        let (first, second) = tokio::join!(leader, follower);
        assert_eq!(first.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(second.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(calls.get(), 1);
        assert_eq!(
            crate::auth::account_pins::resolve_claude(&pin).unwrap(),
            "renamed"
        );
        assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
        assert_eq!(
            claude::load_auth_file().unwrap().active_anthropic_account,
            Some(default)
        );
    }
}

#[tokio::test]
async fn shared_grant_rechecks_source_consent_and_captured_record_before_publication() {
    for change in ["revoke", "source-replaced", "record-replaced", "removed"] {
        let (fixture, _, _) = shared_fixture();
        let (_, source) = fixture.source();
        let mut after_change = Vec::new();
        let result = refresh_external_with("external-source-refresh", &source, |_| async {
            match change {
                "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                    claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                    &fixture.external,
                )
                .unwrap(),
                "source-replaced" => {
                    let text = std::fs::read_to_string(&fixture.external).unwrap();
                    std::fs::write(
                        &fixture.external,
                        text.replace("external-source-refresh", "replaced-refresh"),
                    )
                    .unwrap();
                }
                "record-replaced" => {
                    claude::remove_account("work").unwrap();
                    let mut replacement = login("work", "external-source-refresh");
                    replacement.access = "external-source-access".into();
                    claude::upsert_account(replacement).unwrap();
                }
                "removed" => claude::remove_account("work").unwrap(),
                _ => unreachable!(),
            }
            after_change = auth_bytes();
            Ok(fresh_rotation())
        })
        .await;
        assert!(result.is_err(), "{change}");
        assert_eq!(auth_bytes(), after_change, "{change}");
        assert!(source.reload().is_err(), "{change}");
        assert!(
            !fixture.cache().exists(),
            "saved publication must not duplicate tokens in the optional overlay"
        );
    }
}

#[tokio::test]
async fn shared_grant_overlay_failure_is_preflighted_and_successor_stays_in_saved_record() {
    let (fixture, pin, _) = shared_fixture();
    let (_, source) = fixture.source();
    std::fs::create_dir(fixture.cache()).unwrap();
    let before = auth_bytes();
    let error = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("overlay I/O must fail before spending the grant")
    })
    .await
    .unwrap_err();
    assert!(!error.to_string().contains("external-source-refresh"));
    assert_eq!(auth_bytes(), before);
    std::fs::remove_dir(fixture.cache()).unwrap();
    let result = refresh_external_with("external-source-refresh", &source, |_| async {
        let stored: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
        assert!(
            stored["_claude_source_bindings"]
                .as_object()
                .unwrap()
                .values()
                .any(|entry| entry["record_id"] == pin.record_id.as_deref().unwrap()),
            "matching source UUID must be durable before exchange"
        );
        std::fs::create_dir(fixture.cache()).unwrap();
        assert!(crate::storage::write_json_secret(&fixture.cache(), &stored).is_err());
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(result.refresh_token, "rotated-refresh");
    assert_eq!(
        crate::auth::account_pins::load_claude(&pin)
            .unwrap()
            .0
            .refresh_token,
        "rotated-refresh"
    );
    // The primary binding survives optional overlay I/O failure after exchange.
    let joined = refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("the spent grant must not be retried while optional storage is unavailable")
    })
    .await
    .unwrap();
    assert_eq!(joined.refresh_token, "rotated-refresh");
    let (selected, reloaded) = fixture.source();
    assert_eq!(selected.refresh_token, "rotated-refresh");
    let joined = refresh_external_with("external-source-refresh", &reloaded, |_| async {
        panic!("a recovered UUID binding must follow the saved successor")
    })
    .await
    .unwrap();
    assert_eq!(joined.refresh_token, "rotated-refresh");
}

#[tokio::test]
async fn shared_grant_ambiguity_fails_closed_and_same_profile_is_not_a_match() {
    let (fixture, _, _) = shared_fixture();
    let mut duplicate = login("duplicate", "external-source-refresh");
    duplicate.access = "external-source-access".into();
    let duplicate = claude::upsert_account(duplicate).unwrap();
    assert!(claude::load_credentials_with_source().is_err());
    claude::remove_account(&duplicate).unwrap();
    claude::update_account_tokens("work", "different-access", "different-refresh", i64::MAX)
        .unwrap();
    let (_, source) = fixture.source();
    let before = auth_bytes();
    refresh_external_with("external-source-refresh", &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(auth_bytes(), before);
}

#[tokio::test]
async fn shared_grant_cancelled_waiter_preserves_the_authoritative_successor() {
    let (fixture, pin, _) = shared_fixture();
    let (_, source) = fixture.source();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let captured = source.clone();
    let task = tokio::spawn(run_refresh_transaction(async move {
        let result = refresh_external_with("external-source-refresh", &captured, |_| async {
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(fresh_rotation())
        })
        .await;
        done_tx.send(result.is_ok()).unwrap();
        result
    }));
    started_rx.await.unwrap();
    let binding: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    let binding = binding["_claude_source_bindings"].clone();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    assert!(done_rx.await.unwrap());
    let after: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    assert_eq!(after["_claude_source_bindings"], binding);
    assert!(!fixture.cache().exists());
    assert_eq!(
        crate::auth::account_pins::load_claude(&pin)
            .unwrap()
            .0
            .refresh_token,
        "rotated-refresh"
    );
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
    let (_, reloaded) = fixture.source();
    assert_eq!(reloaded.reload().unwrap().refresh_token, "rotated-refresh");
}

#[tokio::test]
async fn shared_grant_native_environment_keeps_saved_and_source_on_one_rotation() {
    let (fixture, pin, default) = shared_fixture();
    crate::config::Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.external,
    )
    .unwrap();
    let original = std::fs::read_to_string(&fixture.external).unwrap();
    let _native = EnvGuard::set(
        "CLAUDE_CODE_OAUTH_TOKEN",
        Some(std::ffi::OsStr::new(&original)),
    );
    claude::trust_native_source().unwrap();
    let (_, source) = fixture.source();
    refresh_external_with("external-source-refresh", &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(
        crate::auth::account_pins::load_claude(&pin)
            .unwrap()
            .0
            .refresh_token,
        "rotated-refresh"
    );
    assert_eq!(fixture.source().0.refresh_token, "rotated-refresh");
    assert_eq!(jcode_env::var("CLAUDE_CODE_OAUTH_TOKEN").unwrap(), original);
    assert_eq!(
        claude::load_auth_file().unwrap().active_anthropic_account,
        Some(default)
    );
}

#[tokio::test]
async fn shared_grant_legacy_private_successor_is_recovered_without_redeeming_old_grant() {
    let fixture = ExternalFixture::new();
    let (_, source) = fixture.source();
    refresh_external_with("external-source-refresh", &source, |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    claude::update_account_tokens(
        "work",
        "external-source-access",
        "external-source-refresh",
        1,
    )
    .unwrap();
    let (_, joined) = fixture.source();
    let tokens = refresh_external_with("external-source-refresh", &joined, |_| async {
        panic!("a verified private successor must be recovered before exchange")
    })
    .await
    .unwrap();
    assert_eq!(tokens.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account("work")
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
}

#[tokio::test]
async fn shared_grant_persisted_binding_cannot_fall_back_to_a_label_pin() {
    let (fixture, pin, _) = shared_fixture();
    let (_, source) = fixture.source();
    source.bind_saved(&pin).unwrap();
    let original: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    for record in [
        serde_json::Value::Null,
        serde_json::json!(uuid::Uuid::new_v4().to_string()),
    ] {
        let mut stored = original.clone();
        for entry in stored["_claude_source_bindings"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            entry["record_id"] = record.clone();
        }
        crate::storage::write_json_secret(&claude::jcode_path().unwrap(), &stored).unwrap();
        assert!(claude::load_credentials_with_source().is_err());
    }
}

#[tokio::test]
async fn shared_grant_all_approved_members_keep_the_saved_successor_after_reordering() {
    use crate::auth::external::ExternalAuthSource;
    let (fixture, _, _) = shared_fixture();
    crate::config::Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.external,
    )
    .unwrap();
    let source = ExternalAuthSource::OpenClaw;
    let path = source.path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let member = serde_json::json!({"type":"oauth", "access":"member-first-access",
        "refresh":"external-source-refresh", "expires":i64::MAX});
    let mut second = member.clone();
    second["access"] = serde_json::json!("member-second-access");
    let mut original =
        serde_json::json!({"profiles": {"anthropic:first":member, "anthropic:second":second}});
    std::fs::write(&path, original.to_string()).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(source.source_id(), &path).unwrap();
    refresh_claude_tokens_for_account_with("external-source-refresh", "work", |_| async {
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    // The second member shared the grant, but not the first member's bearer.
    original["profiles"]
        .as_object_mut()
        .unwrap()
        .remove("anthropic:first");
    std::fs::write(&path, original.to_string()).unwrap();
    let (selected, proof) = fixture.source();
    assert_eq!(selected.refresh_token, "rotated-refresh");
    let joined = refresh_external_with("external-source-refresh", &proof, |_| async {
        panic!("a reordered alias must not redeem the spent grant")
    })
    .await
    .unwrap();
    assert_eq!(joined.refresh_token, "rotated-refresh");
}

#[tokio::test]
async fn shared_access_with_distinct_grants_keeps_import_and_refresh_authority_separate() {
    use crate::auth::external::ExternalAuthSource;
    for prepare_saved in [false, true] {
        let fixture = ExternalFixture::new();
        let mut original = claude::load_claude_code_credentials().unwrap();
        original.expires_at = 0;
        let external = ExternalAuthSource::OpenClaw;
        let path = external.path().unwrap();
        assert!(path.starts_with(fixture.sandbox.root()));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = serde_json::to_vec(&serde_json::json!({"profiles": {
            "anthropic:b": {"type":"oauth", "access":original.access_token,
                "refresh":"independent-b-refresh", "expires":0}
        }}))
        .unwrap();
        std::fs::write(&path, &bytes).unwrap();
        crate::config::Config::allow_external_auth_source_for_path(external.source_id(), &path)
            .unwrap();
        let foreign = std::fs::read(&fixture.external).unwrap();
        let a = claude::import_native_credentials_into_account_from(original.clone()).unwrap();
        let pin_a = crate::auth::account_pins::claude_pin(&a).unwrap();
        let a_grant = if prepare_saved {
            refresh_claude_tokens_for_account_with(&original.refresh_token, &a, |grant| {
                assert_eq!(grant, original.refresh_token);
                async {
                    let mut tokens = fresh_rotation();
                    tokens.refresh_token = "independent-a-initial".into();
                    Ok(tokens)
                }
            })
            .await
            .unwrap();
            "independent-a-initial"
        } else {
            original.refresh_token.as_str()
        };
        let b = claude::ExternalClaudeRefreshSource::capture_tokens(
            &original.access_token,
            "independent-b-refresh",
        )
        .unwrap();
        let seen = std::cell::RefCell::new(None);
        let refreshed = refresh_external_with("independent-b-refresh", &b, |grant| {
            *seen.borrow_mut() = Some(grant);
            async { Ok(fresh_rotation()) }
        })
        .await
        .unwrap();
        assert_eq!(seen.borrow().as_deref(), Some("independent-b-refresh"));
        assert_eq!(refreshed.refresh_token, "rotated-refresh");
        assert!(b.saved_pin().is_none());
        assert_eq!(b.reload().unwrap().refresh_token, "rotated-refresh");
        assert_eq!(
            crate::auth::account_pins::load_claude(&pin_a)
                .unwrap()
                .0
                .refresh_token,
            a_grant
        );
        let b = claude::import_native_credentials_into_account_from(claude::ClaudeCredentials {
            access_token: original.access_token.clone(),
            refresh_token: "independent-b-refresh".into(),
            ..original.clone()
        })
        .unwrap();
        let pin_b = crate::auth::account_pins::claude_pin(&b).unwrap();
        assert_ne!(pin_a.record_id, pin_b.record_id);
        refresh_claude_tokens_for_account_with(a_grant, &a, |grant| {
            assert_eq!(grant, a_grant);
            async {
                let mut tokens = fresh_rotation();
                tokens.refresh_token = "independent-a-successor".into();
                Ok(tokens)
            }
        })
        .await
        .unwrap();
        assert_eq!(
            crate::auth::account_pins::load_claude(&pin_a)
                .unwrap()
                .0
                .refresh_token,
            "independent-a-successor"
        );
        assert_eq!(
            crate::auth::account_pins::load_claude(&pin_b)
                .unwrap()
                .0
                .refresh_token,
            "rotated-refresh"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    }
}
