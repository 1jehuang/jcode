use super::*;
use crate::auth::claude_cli_completion::{self, LoginSource};

#[tokio::test]
async fn approved_future_dated_file_validation_continuation_loads_the_new_saved_successor() {
    let fixture = ExternalFixture::new();
    let (original, _) = fixture.source();
    assert!(original.expires_at > chrono::Utc::now().timestamp_millis());
    let foreign = std::fs::read(&fixture.external).unwrap();
    let saved_before = claude::load_auth_file().unwrap();
    let override_before = claude::get_active_account_override();
    let acquired = claude_cli_completion::capture(
        &original,
        LoginSource::File(fixture.external.clone()),
        None,
    )
    .unwrap();
    let original_fingerprint = acquired.fingerprint.clone();
    let observed = original.refresh_token.clone();
    let successor = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        tokio::spawn(claude_cli_completion::inherit_validation_refreshes(
            async move {
                refresh_claude_tokens_for_account_with(&observed, "work", |token| async move {
                    assert_eq!(token, "external-source-refresh");
                    Ok(fresh_rotation())
                })
                .await
            },
        ))
        .await??;
        Ok(())
    })
    .await
    .unwrap();
    let completed = claude_cli_completion::capture(
        &successor,
        LoginSource::File(fixture.external.clone()),
        Some(&acquired),
    )
    .unwrap();
    let label = completed.saved_account.as_deref().unwrap();
    assert_ne!(label, "work");
    assert_ne!(original_fingerprint, completed.fingerprint);
    assert_eq!(
        claude_cli_completion::fingerprint(&original),
        original_fingerprint
    );
    let flow = claude_cli_completion::LoginFlow::new().unwrap();
    let attempt = claude_cli_completion::claim(&flow.path).unwrap();
    claude_cli_completion::finish(&flow.path, &attempt, Some(completed.clone())).unwrap();
    claude_cli_completion::with_verified_receipt(
        &flow.path,
        &attempt,
        &completed.fingerprint,
        || {
            let daemon = claude::load_credentials()?;
            let pinned = claude::load_credentials_for_account(label)?;
            for current in [daemon, pinned] {
                assert_eq!(current.access_token, "rotated-access");
                assert_eq!(current.refresh_token, "rotated-refresh");
                assert_eq!(
                    claude_cli_completion::fingerprint(&current),
                    completed.fingerprint
                );
                assert_ne!(
                    claude_cli_completion::fingerprint(&current),
                    original_fingerprint
                );
            }
            Ok(())
        },
    )
    .unwrap();
    let after = claude::load_auth_file().unwrap();
    assert_eq!(
        serde_json::to_value(&after.anthropic_accounts[0]).unwrap(),
        serde_json::to_value(&saved_before.anthropic_accounts[0]).unwrap()
    );
    assert_eq!(
        after.active_anthropic_account,
        saved_before.active_anthropic_account
    );
    assert_eq!(claude::get_active_account_override(), override_before);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    assert_eq!(
        claude::load_claude_code_credentials()
            .unwrap()
            .refresh_token,
        original.refresh_token
    );
    assert!(
        claude_cli_completion::with_verified_receipt(
            &flow.path,
            &attempt,
            &original_fingerprint,
            || Ok(())
        )
        .is_err()
    );
    let mut next = fresh_rotation();
    next.access_token = "next-access".into();
    next.refresh_token = "next-refresh".into();
    refresh_claude_tokens_for_account_with("rotated-refresh", label, |_| async {
        Ok(next.clone())
    })
    .await
    .unwrap();
    for current in [
        claude::load_credentials().unwrap(),
        claude::load_credentials_for_account(label).unwrap(),
    ] {
        assert_eq!(current.access_token, "next-access");
        assert_eq!(current.refresh_token, "next-refresh");
        assert_ne!(
            claude_cli_completion::fingerprint(&current),
            completed.fingerprint
        );
        assert_ne!(
            claude_cli_completion::fingerprint(&current),
            original_fingerprint
        );
    }
    let after_next = claude::load_auth_file().unwrap();
    assert_eq!(
        serde_json::to_value(&after_next.anthropic_accounts[0]).unwrap(),
        serde_json::to_value(&saved_before.anthropic_accounts[0]).unwrap()
    );
    assert_eq!(
        after_next.active_anthropic_account,
        saved_before.active_anthropic_account
    );
    assert_eq!(claude::get_active_account_override(), override_before);
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
}

#[tokio::test]
async fn unsaved_proof_promotes_after_native_import_and_owned_worker_keeps_validation() {
    let fixture = ExternalFixture::new();
    let (original, source) = fixture.source();
    let active = claude::active_account_label();
    let label = claude::import_native_credentials_into_account_from(original.clone()).unwrap();
    let proof = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        crate::auth::oauth::refresh_claude_source_owned_with(
            original.refresh_token.clone(),
            claude::ClaudeRefreshSource::External(source.clone()),
            |token| async move {
                assert_eq!(token, "external-source-refresh");
                Ok(fresh_rotation())
            },
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(proof.refresh_token, "rotated-refresh");
    assert_eq!(
        claude::load_credentials_for_account(&label)
            .unwrap()
            .refresh_token,
        proof.refresh_token
    );
    assert_eq!(source.reload().unwrap().refresh_token, proof.refresh_token);
    assert_eq!(claude::active_account_label(), active);
    let current = claude::load_credentials_for_account(&label).unwrap();
    claude::import_native_credentials_into_account_from(current).unwrap();
    assert!(
        source.reload().is_err(),
        "ordinary reimport revokes old source authority"
    );
}

#[tokio::test]
async fn old_opaque_rotation_recovers_current_chain_after_actual_native_import() {
    let fixture = ExternalFixture::new();
    let (original, source) = fixture.source();
    let active = claude::active_account_label();
    let old = std::collections::BTreeMap::from([(
        source.legacy_key_for_test().to_owned(),
        fresh_rotation(),
    )]);
    crate::storage::write_json_secret(&fixture.cache(), &old).unwrap();
    let mut newest = fresh_rotation();
    newest.access_token = "newest-access".into();
    newest.refresh_token = "newest-refresh".into();
    source.commit(&source.reload().unwrap(), &newest).unwrap();
    let label = claude::import_native_credentials_into_account_from(original).unwrap();
    let recovered = refresh_external_with("external-source-refresh", &source, |_| async {
        anyhow::bail!("late import must recover R2 without redeeming R0 or R1")
    })
    .await
    .unwrap();
    assert_eq!(recovered.refresh_token, "newest-refresh");
    assert_eq!(
        claude::load_credentials_for_account(&label)
            .unwrap()
            .refresh_token,
        "newest-refresh"
    );
    assert_eq!(
        claude::load_credentials().unwrap().access_token,
        "newest-access"
    );
    assert_eq!(source.reload().unwrap().refresh_token, "newest-refresh");
    assert_eq!(claude::active_account_label(), active);
}

#[tokio::test]
async fn owned_validation_worker_keeps_its_original_source_after_same_pair_path_relocation() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let fixture = ExternalFixture::new();
    let (original, _) = fixture.source();
    let before = auth_bytes();
    let polled = Arc::new(AtomicBool::new(false));
    let requested = Arc::clone(&polled);
    let observed = original.refresh_token.clone();
    let proof = claude_cli_completion::with_validation_refreshes(original.clone(), async {
        let (release, gate) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(claude_cli_completion::inherit_validation_refreshes(
            async move {
                gate.await?;
                refresh_claude_tokens_for_account_with(&observed, "work", |_| async move {
                    requested.store(true, Ordering::SeqCst);
                    Ok(fresh_rotation())
                })
                .await
            },
        ));
        let other = fixture.sandbox.root().join("other-approved-file");
        std::fs::create_dir(&other).unwrap();
        let other_file = other.join(".credentials.json");
        std::fs::copy(&fixture.external, &other_file).unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &other_file,
        )
        .unwrap();
        crate::env::set_var("CLAUDE_CONFIG_DIR", &other);
        release.send(()).unwrap();
        let result = worker.await?;
        assert!(
            result.is_err(),
            "same-pair relocation must not replace the original source proof"
        );
        assert!(!polled.load(Ordering::SeqCst));
        assert_eq!(auth_bytes(), before);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(proof.refresh_token, original.refresh_token);
}

#[tokio::test]
async fn captured_and_default_saved_dispatch_admit_the_validation_grant_first() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    for captured in [true, false] {
        let fixture = ExternalFixture::new();
        let before = claude::load_auth_file().unwrap();
        let auth_before = auth_bytes();
        let override_before = claude::get_active_account_override();
        let (_, source) = claude::list_accounts_with_refresh_sources()
            .unwrap()
            .remove(0);
        assert_eq!(auth_bytes(), auth_before);
        if !captured {
            let mut raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&fixture.external).unwrap()).unwrap();
            raw["claudeAiOauth"]["expiresAt"] = serde_json::json!(1);
            std::fs::write(&fixture.external, raw.to_string()).unwrap();
        }
        let original = claude::load_claude_code_credentials().unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let requested = Arc::clone(&called);
        let observed = if captured {
            original.refresh_token.clone()
        } else {
            before.anthropic_accounts[0].refresh.clone()
        };
        let proof = claude_cli_completion::with_validation_refreshes(original.clone(), async {
            let request = move |token: String| async move {
                requested.store(true, Ordering::SeqCst);
                assert_eq!(token, "external-source-refresh");
                Ok(fresh_rotation())
            };
            let tokens = if captured {
                crate::auth::oauth::refresh_claude_source_owned_with(
                    observed,
                    source.clone(),
                    request,
                )
                .await?
            } else {
                refresh_selected_with(&observed, request).await?
            };
            assert_eq!(tokens.access_token, "rotated-access");
            assert_eq!(tokens.refresh_token, "rotated-refresh");
            assert_eq!(tokens.scopes, original.scopes);
            Ok(())
        })
        .await
        .unwrap();
        assert!(called.load(Ordering::SeqCst));
        assert_eq!(proof.refresh_token, "rotated-refresh");
        let after = claude::load_auth_file().unwrap();
        assert_eq!(
            serde_json::to_value(&after.anthropic_accounts[0]).unwrap(),
            serde_json::to_value(&before.anthropic_accounts[0]).unwrap()
        );
        assert!(after.anthropic_accounts.iter().any(|a| a.label != "work"
            && a.access == "rotated-access"
            && a.refresh == "rotated-refresh"));
        assert_eq!(
            after.active_anthropic_account,
            before.active_anthropic_account
        );
        assert_eq!(claude::get_active_account_override(), override_before);
        let claude::ClaudeRefreshSource::Saved(saved) = source else {
            panic!("expected captured saved proof")
        };
        assert_eq!(
            saved.reload().unwrap().refresh,
            before.anthropic_accounts[0].refresh
        );
    }
}
