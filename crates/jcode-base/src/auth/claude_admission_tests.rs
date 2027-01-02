use super::*;

fn copied_saved_file_fixture() -> (
    ExternalFixture,
    claude::ClaudeCredentials,
    jcode_provider_core::AccountPin,
) {
    let fixture = ExternalFixture::new();
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture.external).unwrap()).unwrap();
    value["claudeAiOauth"]["expiresAt"] =
        serde_json::json!(chrono::Utc::now().timestamp_millis() + 3_600_000);
    std::fs::write(&fixture.external, value.to_string()).unwrap();
    let original = claude::load_claude_code_credentials().unwrap();
    let mut copied = login("file-copy", &original.refresh_token);
    copied.access = original.access_token.clone();
    copied.expires = original.expires_at;
    let label = claude::upsert_account(copied).unwrap();
    let pin = crate::auth::account_pins::claude_pin(&label).unwrap();
    assert!(!fixture.cache().exists());
    (fixture, original, pin)
}

#[tokio::test]
async fn copied_saved_file_validation_completes_receipt_and_follows_second_rotation() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    use std::cell::Cell;
    let (fixture, original, pin) = copied_saved_file_fixture();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let before = claude::load_auth_file().unwrap();
    let selection = claude::get_active_account_override();
    let (_, retained) = fixture.source();
    let acquired = claude_cli_completion::capture(
        &original,
        LoginSource::File(fixture.external.clone()),
        None,
    )
    .unwrap();
    assert_eq!(acquired.saved_account.as_deref(), Some(pin.label.as_str()));
    let bound_before_poll = Cell::new(false);
    let calls = Cell::new(0);
    let validated = claude_cli_completion::with_validation_refreshes_from_source(
        original.clone(),
        LoginSource::File(fixture.external.clone()),
        async {
            refresh_selected_with(&original.refresh_token, |grant| {
                assert_eq!(grant, original.refresh_token);
                async {
                    calls.set(calls.get() + 1);
                    let value: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
                    bound_before_poll.set(
                        value["_claude_source_bindings"]
                            .as_object()
                            .is_some_and(|map| {
                                !map.is_empty()
                                    && map.values().all(|entry| {
                                        entry["record_id"].as_str() == pin.record_id.as_deref()
                                    })
                            }),
                    );
                    Ok(fresh_rotation())
                }
            })
            .await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    let completed = claude_cli_completion::capture(
        &validated,
        LoginSource::File(fixture.external.clone()),
        Some(&acquired),
    )
    .unwrap();
    assert!(
        bound_before_poll.get(),
        "binding must be durable before the provider future polls"
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(completed.saved_account.as_deref(), Some(pin.label.as_str()));
    assert_eq!(fixture.source().0.refresh_token, "rotated-refresh");
    let flow = claude_cli_completion::LoginFlow::new().unwrap();
    let attempt = claude_cli_completion::claim(&flow.path).unwrap();
    claude_cli_completion::finish(&flow.path, &attempt, Some(completed.clone())).unwrap();
    claude_cli_completion::with_verified_receipt(
        &flow.path,
        &attempt,
        &completed.fingerprint,
        || {
            assert_eq!(
                claude_cli_completion::fingerprint(&claude::load_credentials()?),
                completed.fingerprint
            );
            Ok(())
        },
    )
    .unwrap();
    refresh_claude_tokens_for_account_with("rotated-refresh", &pin.label, |_| async {
        calls.set(calls.get() + 1);
        let mut tokens = fresh_rotation();
        tokens.access_token = "copied-second-access".into();
        tokens.refresh_token = "copied-second-refresh".into();
        Ok(tokens)
    })
    .await
    .unwrap();
    let (current, source) = fixture.source();
    assert_eq!(current.refresh_token, "copied-second-refresh");
    assert_eq!(source.saved_pin().unwrap().record_id, pin.record_id);
    assert_eq!(
        retained.reload().unwrap().refresh_token,
        current.refresh_token
    );
    refresh_external_with(&original.refresh_token, &retained, |_| async {
        panic!("the captured original proof must reuse its saved successor")
    })
    .await
    .unwrap();
    assert_eq!(calls.get(), 2);
    let continued = claude_cli_completion::capture(
        &current,
        LoginSource::File(fixture.external.clone()),
        Some(&completed),
    )
    .unwrap();
    assert_eq!(continued.saved_account, completed.saved_account);
    assert_eq!(
        continued.fingerprint,
        claude_cli_completion::fingerprint(&current)
    );
    let after = claude::load_auth_file().unwrap();
    assert_eq!(
        after.anthropic_accounts.len(),
        before.anthropic_accounts.len()
    );
    assert_eq!(
        after.active_anthropic_account,
        before.active_anthropic_account
    );
    assert_eq!(
        serde_json::to_value(&after.anthropic_accounts[0]).unwrap(),
        serde_json::to_value(&before.anthropic_accounts[0]).unwrap()
    );
    assert_eq!(
        crate::auth::account_pins::claude_pin(&pin.label)
            .unwrap()
            .record_id,
        pin.record_id
    );
    assert_eq!(claude::get_active_account_override(), selection);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn copied_saved_file_validation_binding_io_is_preflighted() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    let (fixture, original, _) = copied_saved_file_fixture();
    let before = auth_bytes();
    let result = claude_cli_completion::with_validation_refreshes_from_source(
        original.clone(),
        LoginSource::File(fixture.external.clone()),
        async {
            let _hook = claude::SourceWriteTestHook::set(|phase| {
                anyhow::ensure!(
                    phase != claude::SourceWritePhase::BeforePrimaryWrite,
                    "injected primary publication failure"
                );
                Ok(())
            });
            refresh_selected_with(&original.refresh_token, |_| async {
                panic!("binding I/O must fail before the provider future polls")
            })
            .await?;
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(auth_bytes(), before);
}

#[tokio::test]
async fn copied_saved_file_validation_rechecks_source_and_uuid_after_exchange() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    for change in ["approval", "file", "record", "rename"] {
        let (fixture, original, pin) = copied_saved_file_fixture();
        let before = claude::load_auth_file().unwrap();
        let (_, proof) = fixture.source();
        let acquired = claude_cli_completion::capture(
            &original,
            LoginSource::File(fixture.external.clone()),
            None,
        )
        .unwrap();
        let result = claude_cli_completion::with_validation_refreshes_from_source(
            original.clone(),
            LoginSource::File(fixture.external.clone()),
            async {
                refresh_selected_with(&original.refresh_token, |_| async {
                    match change {
                        "approval" => crate::config::Config::revoke_external_auth_source_for_path(
                            claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                            &fixture.external,
                        )?,
                        "file" => {
                            let text = std::fs::read_to_string(&fixture.external)?;
                            std::fs::write(
                                &fixture.external,
                                text.replace("external-source-access", "replaced-file-access"),
                            )?;
                        }
                        "record" => {
                            claude::remove_account(&pin.label)?;
                            let mut replacement = login(&pin.label, &original.refresh_token);
                            replacement.access = original.access_token.clone();
                            replacement.expires = original.expires_at;
                            claude::upsert_account(replacement)?;
                        }
                        "rename" => claude::rename_account(&pin.label, "claude-renamed-copy")?,
                        _ => unreachable!(),
                    }
                    Ok(fresh_rotation())
                })
                .await?;
                Ok(())
            },
        )
        .await;
        let label = if change == "rename" {
            "claude-renamed-copy"
        } else {
            pin.label.as_str()
        };
        let saved = claude::load_credentials_for_account(label).unwrap();
        if change == "rename" {
            let validated = result.unwrap();
            assert_eq!(saved.refresh_token, "rotated-refresh");
            assert_eq!(proof.reload().unwrap().refresh_token, saved.refresh_token);
            assert_eq!(fixture.source().0.refresh_token, saved.refresh_token);
            assert_eq!(
                crate::auth::account_pins::claude_pin(label)
                    .unwrap()
                    .record_id,
                pin.record_id
            );
            assert!(
                claude_cli_completion::capture(
                    &validated,
                    LoginSource::File(fixture.external.clone()),
                    Some(&acquired),
                )
                .is_err(),
                "rename keeps the existing receipt account-choice check"
            );
        } else {
            assert!(result.is_err(), "{change}");
            assert!(proof.reload().is_err(), "{change}");
            assert_eq!(saved.refresh_token, original.refresh_token);
            if change == "record" {
                assert_ne!(
                    crate::auth::account_pins::claude_pin(label)
                        .unwrap()
                        .record_id,
                    pin.record_id
                );
            }
        }
        let after = claude::load_auth_file().unwrap();
        assert_eq!(
            after.anthropic_accounts.len(),
            before.anthropic_accounts.len()
        );
        assert_eq!(
            after.active_anthropic_account,
            before.active_anthropic_account
        );
        assert_eq!(
            serde_json::to_value(&after.anthropic_accounts[0]).unwrap(),
            serde_json::to_value(&before.anthropic_accounts[0]).unwrap()
        );
    }
}

#[tokio::test]
async fn copied_saved_file_validation_owned_cancel_preserves_original_binding() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    let (fixture, original, pin) = copied_saved_file_fixture();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let path = fixture.external.clone();
    let cache = claude::jcode_path().unwrap();
    let expected_id = pin.record_id.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(
        claude_cli_completion::with_validation_refreshes_from_source(
            original.clone(),
            LoginSource::File(path),
            async move {
                run_refresh_transaction(async move {
                    let result = refresh_selected_with(&original.refresh_token, |_| async move {
                        let map: serde_json::Value =
                            serde_json::from_slice(&std::fs::read(cache).unwrap()).unwrap();
                        assert!(
                            map["_claude_source_bindings"]
                                .as_object()
                                .unwrap()
                                .values()
                                .any(|entry| {
                                    entry["record_id"].as_str() == expected_id.as_deref()
                                })
                        );
                        started_tx.send(()).unwrap();
                        release_rx.await.unwrap();
                        Ok(fresh_rotation())
                    })
                    .await;
                    done_tx.send(result.is_ok()).unwrap();
                    result
                })
                .await?;
                Ok(())
            },
        ),
    );
    started_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    assert!(done_rx.await.unwrap());
    let (current, source) = fixture.source();
    assert_eq!(current.refresh_token, "rotated-refresh");
    assert_eq!(source.saved_pin().unwrap().record_id, pin.record_id);
    refresh_external_with("external-source-refresh", &source, |_| async {
        panic!("owned completion must not leave the original grant spendable")
    })
    .await
    .unwrap();
    assert_eq!(claude::list_accounts().unwrap().len(), 2);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn captured_external_import_and_new_bound_caller_share_one_admission() {
    use std::cell::Cell;
    for old_first in [true, false] {
        let fixture = ExternalFixture::new();
        claude::remove_account("work").unwrap();
        let (original, proof) = fixture.source();
        assert!(proof.saved_pin().is_none());
        let foreign = std::fs::read(&fixture.external).unwrap();
        let key = proof.flight_key(&original.refresh_token).unwrap();
        let (held_tx, held_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let holder = tokio::spawn(async {
            crate::auth::refresh_coordinator::single_flight(
                key,
                || None::<()>,
                |_| false,
                |_| async {
                    held_tx.send(()).unwrap();
                    release_rx.await.unwrap();
                    Ok(())
                },
            )
            .await
            .unwrap();
        });
        held_rx.await.unwrap();
        let calls = Cell::new(0);
        let old = refresh_external_with(&original.refresh_token, &proof, |_| async {
            calls.set(calls.get() + 1);
            Ok(fresh_rotation())
        });
        tokio::pin!(old);
        if old_first {
            assert!(futures::poll!(old.as_mut()).is_pending());
        }
        let label = claude::import_native_credentials_into_account_from(original.clone()).unwrap();
        let pin = crate::auth::account_pins::claude_pin(&label).unwrap();
        let bound =
            refresh_claude_tokens_for_account_with(&original.refresh_token, &label, |_| async {
                calls.set(calls.get() + 1);
                Ok(fresh_rotation())
            });
        tokio::pin!(bound);
        assert!(
            futures::poll!(bound.as_mut()).is_pending(),
            "bound admission must wait for the same grant"
        );
        if !old_first {
            assert!(futures::poll!(old.as_mut()).is_pending());
        }
        release_tx.send(()).unwrap();
        holder.await.unwrap();
        let (a, b) = tokio::join!(old, bound);
        assert_eq!(a.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(b.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(calls.get(), 1);
        assert_eq!(
            crate::auth::account_pins::load_claude(&pin)
                .unwrap()
                .0
                .refresh_token,
            "rotated-refresh"
        );
        assert_eq!(proof.reload().unwrap().refresh_token, "rotated-refresh");
        let (_, current) = fixture.source();
        assert_eq!(current.saved_pin().unwrap().record_id, pin.record_id);
        assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    }
}

#[tokio::test]
async fn live_file_validation_publication_is_loadable_after_validation_exits() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    let fixture = ExternalFixture::new();
    let text = std::fs::read_to_string(&fixture.external).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["claudeAiOauth"]["expiresAt"] =
        serde_json::json!(chrono::Utc::now().timestamp_millis() + 3_600_000);
    std::fs::write(&fixture.external, value.to_string()).unwrap();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let before = claude::load_auth_file().unwrap();
    let selection = claude::get_active_account_override();
    let (original, captured_source) = fixture.source();
    let acquired = claude_cli_completion::capture(
        &original,
        LoginSource::File(fixture.external.clone()),
        None,
    )
    .unwrap();
    let validated = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        refresh_selected_with(&original.refresh_token, |grant| async move {
            assert_eq!(grant, "external-source-refresh");
            Ok(fresh_rotation())
        })
        .await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(validated.refresh_token, "rotated-refresh");
    let completed = claude_cli_completion::capture(
        &validated,
        LoginSource::File(fixture.external.clone()),
        Some(&acquired),
    )
    .unwrap();
    let loaded = claude::load_credentials_with_source().unwrap();
    assert_eq!(
        claude_cli_completion::fingerprint(&loaded.0),
        completed.fingerprint,
        "receipt validation must not mask a daemon loader still serving the original file"
    );
    let claude::ClaudeRefreshSource::External(source) = loaded.1 else {
        panic!("external witness was discarded")
    };
    let saved = completed.saved_account.clone().unwrap();
    assert_eq!(
        source.saved_pin().unwrap().record_id,
        crate::auth::account_pins::claude_pin(&saved)
            .unwrap()
            .record_id
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    let after = claude::load_auth_file().unwrap();
    assert_eq!(
        after.active_anthropic_account,
        before.active_anthropic_account
    );
    assert_eq!(
        serde_json::to_value(&after.anthropic_accounts[0]).unwrap(),
        serde_json::to_value(&before.anthropic_accounts[0]).unwrap()
    );
    assert_eq!(claude::get_active_account_override(), selection);
    let successor =
        refresh_claude_tokens_for_account_with("rotated-refresh", &saved, |grant| async move {
            assert_eq!(grant, "rotated-refresh");
            let mut tokens = fresh_rotation();
            tokens.access_token = "second-access".into();
            tokens.refresh_token = "second-refresh".into();
            Ok(tokens)
        })
        .await
        .unwrap();
    assert_eq!(
        captured_source.reload().unwrap().refresh_token,
        "second-refresh"
    );
    let (loaded, source) = fixture.source();
    assert_eq!(loaded.refresh_token, "second-refresh");
    assert_eq!(
        source.saved_pin().unwrap().record_id,
        crate::auth::account_pins::claude_pin(&saved)
            .unwrap()
            .record_id
    );
    let continued = claude_cli_completion::capture(
        &loaded,
        LoginSource::File(fixture.external.clone()),
        Some(&completed),
    )
    .unwrap();
    assert_eq!(continued.saved_account.as_deref(), Some(saved.as_str()));
    assert_eq!(
        continued.fingerprint,
        claude_cli_completion::fingerprint(&loaded)
    );
    let flow = claude_cli_completion::LoginFlow::new().unwrap();
    let attempt = claude_cli_completion::claim(&flow.path).unwrap();
    claude_cli_completion::finish(&flow.path, &attempt, Some(continued.clone())).unwrap();
    claude_cli_completion::with_verified_receipt(
        &flow.path,
        &attempt,
        &continued.fingerprint,
        || {
            assert_eq!(
                claude_cli_completion::fingerprint(&claude::load_credentials()?),
                continued.fingerprint
            );
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(successor.refresh_token, loaded.refresh_token);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    assert_eq!(
        claude::load_auth_file().unwrap().active_anthropic_account,
        before.active_anthropic_account
    );
    assert_eq!(claude::get_active_account_override(), selection);
}

#[tokio::test]
async fn native_import_during_exchange_registers_the_original_grant_before_publication() {
    use std::cell::Cell;
    for different_access in [false, true] {
        let fixture = ExternalFixture::new();
        claude::remove_account("work").unwrap();
        let (original, proof) = fixture.source();
        let calls = Cell::new(0);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let request = refresh_external_with(&original.refresh_token, &proof, |_| async {
            calls.set(calls.get() + 1);
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(fresh_rotation())
        });
        tokio::pin!(request);
        assert!(futures::poll!(request.as_mut()).is_pending());
        started_rx.await.unwrap();
        let mut imported = original.clone();
        if different_access {
            imported.access_token = "native-copy-access".into();
        }
        let native = serde_json::json!({"claudeAiOauth": {"accessToken":imported.access_token,
            "refreshToken":imported.refresh_token,"expiresAt":i64::MAX}})
        .to_string();
        claude::trust_native_source().unwrap();
        let _native = EnvGuard::set(
            "CLAUDE_CODE_OAUTH_TOKEN",
            Some(std::ffi::OsStr::new(&native)),
        );
        let label = claude::import_native_credentials_into_account_from(imported).unwrap();
        let bound =
            refresh_claude_tokens_for_account_with(&original.refresh_token, &label, |_| async {
                calls.set(calls.get() + 1);
                Ok(fresh_rotation())
            });
        tokio::pin!(bound);
        assert!(futures::poll!(bound.as_mut()).is_pending());
        release_tx.send(()).unwrap();
        let (a, b) = tokio::join!(request, bound);
        assert_eq!(a.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(b.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(calls.get(), 1);
        assert_eq!(
            claude::load_credentials_for_account(&label)
                .unwrap()
                .refresh_token,
            "rotated-refresh"
        );
        assert_eq!(proof.reload().unwrap().refresh_token, "rotated-refresh");
    }
}

#[tokio::test]
async fn promotion_rejects_replaced_record_and_revoked_original_source() {
    for change in ["record", "revoke", "member"] {
        let fixture = ExternalFixture::new();
        claude::remove_account("work").unwrap();
        let (original, source) = fixture.source();
        let label = claude::import_native_credentials_into_account_from(original.clone()).unwrap();
        match change {
            "record" => {
                claude::remove_account(&label).unwrap();
                let mut replacement = login(&label, &original.refresh_token);
                replacement.access = original.access_token.clone();
                claude::upsert_account(replacement).unwrap();
            }
            "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &fixture.external,
            )
            .unwrap(),
            "member" => {
                let text = std::fs::read_to_string(&fixture.external).unwrap();
                std::fs::write(
                    &fixture.external,
                    text.replace("external-source-access", "replacement-access"),
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        let before = auth_bytes();
        assert!(
            refresh_external_with(&original.refresh_token, &source, |_| async {
                panic!("a revoked or replaced admission must reject before exchange")
            })
            .await
            .is_err()
        );
        assert_eq!(auth_bytes(), before);
    }
}

#[tokio::test]
async fn validation_binding_io_fails_before_exchange_and_cancellation_keeps_publication_owned() {
    use crate::auth::claude_cli_completion;
    let fixture = ExternalFixture::new();
    let (original, _) = fixture.source();
    let before = auth_bytes();
    let error = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        std::fs::create_dir(fixture.cache()).unwrap();
        refresh_selected_with(&original.refresh_token, |_| async {
            panic!("unavailable binding storage must reject before provider exchange")
        })
        .await?;
        Ok(())
    })
    .await;
    assert!(error.is_err());
    assert_eq!(auth_bytes(), before);
    std::fs::remove_dir(fixture.cache()).unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(claude_cli_completion::with_validation_refreshes(
        original.clone(),
        async move {
            run_refresh_transaction(async move {
                let result = refresh_selected_with(&original.refresh_token, |_| async {
                    started_tx.send(()).unwrap();
                    release_rx.await.unwrap();
                    Ok(fresh_rotation())
                })
                .await;
                done_tx.send(result.is_ok()).unwrap();
                result
            })
            .await?;
            Ok(())
        },
    ));
    started_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    assert!(done_rx.await.unwrap());
    let (loaded, source) = fixture.source();
    assert_eq!(loaded.refresh_token, "rotated-refresh");
    assert!(source.saved_pin().is_some());
}

#[tokio::test]
async fn receipt_capture_rejects_missing_binding_instead_of_accepting_original_file_fingerprint() {
    use crate::auth::claude_cli_completion::{self, LoginSource};
    let fixture = ExternalFixture::new();
    let (original, _) = fixture.source();
    let acquired = claude_cli_completion::capture(
        &original,
        LoginSource::File(fixture.external.clone()),
        None,
    )
    .unwrap();
    let validated = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        refresh_selected_with(&original.refresh_token, |_| async { Ok(fresh_rotation()) }).await?;
        Ok(())
    })
    .await
    .unwrap();
    let mut broken: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    broken
        .as_object_mut()
        .unwrap()
        .remove("_claude_source_bindings");
    crate::storage::write_json_secret(&claude::jcode_path().unwrap(), &broken).unwrap();
    assert!(
        claude_cli_completion::capture(
            &validated,
            LoginSource::File(fixture.external.clone()),
            Some(&acquired)
        )
        .is_err()
    );
}

#[tokio::test]
async fn native_import_during_validation_uses_the_registered_original_grant_record() {
    use crate::auth::claude_cli_completion;
    let fixture = ExternalFixture::new();
    let (original, _) = fixture.source();
    let mut admitted = String::new();
    let validated = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        refresh_selected_with(&original.refresh_token, |_| async {
            admitted = claude::import_native_credentials_into_account_from(original.clone())?;
            Ok(fresh_rotation())
        })
        .await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(validated.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account(&admitted)
            .unwrap()
            .refresh_token,
        "rotated-refresh"
    );
    assert_eq!(fixture.source().0.refresh_token, "rotated-refresh");
    assert_eq!(claude::list_accounts().unwrap().len(), 2);
}
