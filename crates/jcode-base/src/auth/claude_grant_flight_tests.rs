use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn aliases() -> ExternalFixture {
    let fixture = ExternalFixture::new();
    let mut foreign: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture.external).unwrap()).unwrap();
    foreign["claudeAiOauth"]["expiresAt"] = serde_json::json!(1);
    std::fs::write(&fixture.external, foreign.to_string()).unwrap();
    let mut auth = claude::load_auth_file().unwrap();
    auth.anthropic_accounts[0].expires = 1;
    let mut sibling = login("alias-sibling", "alias-saved-refresh");
    sibling.access = "external-source-access".into();
    auth.anthropic_accounts.push(sibling);
    claude::save_auth_file(&auth).unwrap();
    fixture
}
fn flights() -> std::collections::BTreeSet<String> {
    let auth: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    auth["grant_lineage"]["links"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|b| b["flight"].as_str().map(str::to_owned))
        .collect()
}
#[tokio::test]
async fn access_alias_owned_refresh_uses_one_saved_flight_before_publication() {
    let fixture = aliases();
    let before = auth_bytes();
    let (selected, source) = claude::load_credentials_with_source().unwrap();
    assert!(matches!(source, claude::ClaudeRefreshSource::External(_)));
    assert_eq!(selected.refresh_token, "alias-saved-refresh");
    assert_eq!(auth_bytes(), before, "admission is read-only");
    let saved = claude::list_accounts_with_refresh_sources()
        .unwrap()
        .into_iter()
        .find(|(a, _)| a.label == "alias-sibling")
        .unwrap();
    let mut auth = claude::load_auth_file().unwrap();
    auth.anthropic_accounts[0].expires = i64::MAX;
    claude::save_auth_file(&auth).unwrap();
    let default = serde_json::to_value(&auth.anthropic_accounts[0]).unwrap();
    let foreign = std::fs::read(&fixture.external).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let result = crate::auth::oauth::refresh_claude_source_owned_with(
        selected.refresh_token.clone(),
        source.clone(),
        move |token| async move {
            count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(token, "alias-saved-refresh");
            assert_eq!(
                flights().len(),
                1,
                "no conflicting flight may reach the endpoint"
            );
            Ok(fresh_rotation())
        },
    )
    .await;
    eprintln!(
        "endpoint calls={}, persisted distinct flights={}",
        calls.load(Ordering::SeqCst),
        flights().len()
    );
    let tokens = result.expect("canonical owned refresh must not poison its first binding");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(flights().len(), 1);
    assert_eq!(
        claude::load_credentials().unwrap().refresh_token,
        tokens.refresh_token
    );
    assert_eq!(
        claude::load_credentials_for_account("alias-sibling")
            .unwrap()
            .access_token,
        tokens.access_token
    );
    let reused =
        crate::auth::oauth::refresh_claude_source_owned_with(saved.0.refresh, saved.1, |_| async {
            panic!("captured saved proof must reuse its successor")
        })
        .await
        .unwrap();
    assert_eq!(reused.refresh_token, tokens.refresh_token);
    let mut next = fresh_rotation();
    next.access_token = "alias-next-access".into();
    next.refresh_token = "alias-next-refresh".into();
    let count = calls.clone();
    crate::auth::oauth::refresh_claude_source_owned_with(
        tokens.refresh_token,
        source,
        move |token| async move {
            assert_eq!(token, "rotated-refresh");
            count.fetch_add(1, Ordering::SeqCst);
            Ok(next)
        },
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        claude::load_credentials().unwrap().refresh_token,
        "alias-next-refresh"
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    assert_eq!(
        serde_json::to_value(&claude::load_auth_file().unwrap().anthropic_accounts[0]).unwrap(),
        default
    );
}

#[tokio::test]
async fn access_alias_both_owned_flight_orders_preserve_pending_waiters_and_rename() {
    for external_first in [true, false] {
        let fixture = aliases();
        let (credentials, external) = claude::load_credentials_with_source().unwrap();
        let (_, saved) = claude::list_accounts_with_refresh_sources()
            .unwrap()
            .into_iter()
            .find(|(a, _)| a.label == "alias-sibling")
            .unwrap();
        let (first_source, second_source) = if external_first {
            (external, saved)
        } else {
            (saved, external)
        };
        let foreign = std::fs::read(&fixture.external).unwrap();
        let (entered, entrance) = tokio::sync::oneshot::channel();
        let (release, gate) = tokio::sync::oneshot::channel();
        let mut first = Box::pin(crate::auth::oauth::refresh_claude_source_owned_with(
            credentials.refresh_token.clone(),
            first_source,
            |token| async move {
                assert_eq!(token, "alias-saved-refresh");
                assert_eq!(flights().len(), 1);
                entered.send(()).unwrap();
                gate.await.unwrap();
                Ok(fresh_rotation())
            },
        ));
        assert!(futures::poll!(&mut first).is_pending());
        entrance.await.unwrap();
        let mut auth = claude::load_auth_file().unwrap();
        auth.anthropic_accounts[1].label = "renamed-alias".into();
        claude::save_auth_file(&auth).unwrap();
        let mut second = Box::pin(crate::auth::oauth::refresh_claude_source_owned_with(
            credentials.refresh_token,
            second_source,
            |_| async { panic!("duplicate alias exchange") },
        ));
        assert!(futures::poll!(&mut second).is_pending());
        tokio::task::yield_now().await;
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(second.await.unwrap().refresh_token, "rotated-refresh");
        assert_eq!(
            claude::load_credentials_for_account("renamed-alias")
                .unwrap()
                .refresh_token,
            "rotated-refresh"
        );
        assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
        assert_eq!(flights().len(), 1);
    }
}

#[tokio::test]
async fn access_alias_standalone_waiter_rekeys_outside_the_old_owned_flight() {
    let fixture = ExternalFixture::new();
    let (_, source) = fixture.source();
    let (release_old, old_gate) = tokio::sync::oneshot::channel();
    let old_key = source.flight_key("external-source-refresh").unwrap();
    let mut held = Box::pin(crate::auth::refresh_coordinator::single_flight(
        old_key.clone(),
        || None::<()>,
        |_| false,
        |_| async {
            old_gate.await.unwrap();
            Ok(())
        },
    ));
    assert!(futures::poll!(&mut held).is_pending());
    let mut old = Box::pin(crate::auth::oauth::refresh_claude_source_owned_with(
        "external-source-refresh".into(),
        claude::ClaudeRefreshSource::External(source.clone()),
        |_| async { panic!("the saved owner must exchange the successor") },
    ));
    assert!(futures::poll!(&mut old).is_pending());
    tokio::task::yield_now().await;
    let mut auth = claude::load_auth_file().unwrap();
    let mut sibling = login("alias-sibling", "alias-saved-refresh");
    sibling.access = "external-source-access".into();
    auth.anthropic_accounts.push(sibling);
    claude::save_auth_file(&auth).unwrap();
    let (_, saved) = claude::list_accounts_with_refresh_sources()
        .unwrap()
        .into_iter()
        .find(|(a, _)| a.label == "alias-sibling")
        .unwrap();
    let (entered, entrance) = tokio::sync::oneshot::channel();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut current = Box::pin(crate::auth::oauth::refresh_claude_source_owned_with(
        "alias-saved-refresh".into(),
        saved,
        |token| async move {
            assert_eq!(token, "alias-saved-refresh");
            entered.send(()).unwrap();
            gate.await.unwrap();
            Ok(fresh_rotation())
        },
    ));
    assert!(futures::poll!(&mut current).is_pending());
    entrance.await.unwrap();
    release_old.send(()).unwrap();
    held.await.unwrap();
    tokio::task::yield_now().await;
    let mut probe = Box::pin(crate::auth::refresh_coordinator::single_flight(
        old_key,
        || None::<()>,
        |_| false,
        |_| async { Ok(()) },
    ));
    assert!(
        futures::poll!(&mut probe).is_ready(),
        "promotion must release R0 before awaiting R1"
    );
    release.send(()).unwrap();
    assert_eq!(current.await.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(old.await.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(source.reload().unwrap().refresh_token, "rotated-refresh");
    assert_eq!(flights().len(), 1);
}

fn poisoned_alias() -> (ExternalFixture, claude::ExternalClaudeRefreshSource) {
    let fixture = aliases();
    let (_, source) = fixture.source();
    source.bind_saved().unwrap();
    let mut auth: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
    auth["grant_lineage"]["links"][source.legacy_key_for_test()]["flight"] = serde_json::json!(
        source
            .flight_key("external-source-refresh")
            .unwrap()
            .trim_start_matches("claude-grant:")
    );
    std::fs::write(fixture.sandbox.root().join("auth.json"), auth.to_string()).unwrap();
    assert_eq!(flights().len(), 2);
    (fixture, source)
}

#[tokio::test]
async fn access_alias_exact_persisted_split_recovers_only_under_locked_admission() {
    let (fixture, old) = poisoned_alias();
    let before = auth_bytes();
    let (credentials, fresh) = claude::load_credentials_with_source().unwrap();
    assert_eq!(
        auth_bytes(),
        before,
        "a readonly loader must not repair metadata"
    );
    let foreign = std::fs::read(&fixture.external).unwrap();
    let result = crate::auth::oauth::refresh_claude_source_owned_with(
        credentials.refresh_token,
        fresh,
        |token| async move {
            assert_eq!(token, "alias-saved-refresh");
            assert_eq!(flights().len(), 1, "repair precedes the exchange");
            Ok(fresh_rotation())
        },
    )
    .await
    .unwrap();
    assert_eq!(result.refresh_token, "rotated-refresh");
    assert_eq!(old.reload().unwrap().refresh_token, result.refresh_token);
    assert_eq!(
        claude::load_credentials_for_account("alias-sibling")
            .unwrap()
            .refresh_token,
        result.refresh_token
    );
    assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
    let reused = crate::auth::oauth::refresh_claude_source_owned_with(
        "alias-saved-refresh".into(),
        claude::ClaudeRefreshSource::External(old),
        |_| async { panic!("old legitimate proof must follow repaired current grant") },
    )
    .await
    .unwrap();
    assert_eq!(reused.refresh_token, "rotated-refresh");
}

#[tokio::test]
async fn access_alias_recovery_rejects_missing_or_ambiguous_authority_without_writes() {
    for change in [
        "missing-anchor",
        "wrong-anchor",
        "wrong-alias",
        "extra-conflict",
        "tombstone",
        "equal-replace",
        "remove",
        "email",
        "duplicate",
        "source",
        "revoke",
    ] {
        let (fixture, source) = poisoned_alias();
        let mut auth: serde_json::Value = serde_json::from_slice(&auth_bytes()).unwrap();
        let links = auth["grant_lineage"]["links"].as_object_mut().unwrap();
        let alias = source.legacy_key_for_test();
        let own = links.keys().find(|k| k.as_str() != alias).unwrap().clone();
        match change {
            "missing-anchor" => {
                let mut extra = links[alias].clone();
                extra["flight"] = serde_json::json!("b".repeat(64));
                links.remove(&own);
                links.insert("c".repeat(64), extra);
            }
            "wrong-anchor" => {
                links.get_mut(&own).unwrap()["flight"] = serde_json::json!("a".repeat(64));
            }
            "wrong-alias" => {
                links.get_mut(alias).unwrap()["flight"] = serde_json::json!("a".repeat(64));
            }
            "extra-conflict" => {
                let mut extra = links[alias].clone();
                extra["flight"] = serde_json::json!("b".repeat(64));
                links.insert("c".repeat(64), extra);
            }
            "tombstone" => {
                links.insert(alias.to_owned(), serde_json::Value::Null);
            }
            "email" => {
                links.get_mut(&own).unwrap()["email"] = serde_json::json!("a".repeat(64));
            }
            "duplicate" => {
                let mut duplicate = auth["anthropic_accounts"][1].clone();
                duplicate["label"] = serde_json::json!("duplicate");
                auth["anthropic_accounts"]
                    .as_array_mut()
                    .unwrap()
                    .push(duplicate);
            }
            _ => {}
        }
        std::fs::write(fixture.sandbox.root().join("auth.json"), auth.to_string()).unwrap();
        match change {
            "equal-replace" => {
                let a = claude::load_auth_file().unwrap().anthropic_accounts[1].clone();
                claude::upsert_account(a).unwrap();
            }
            "remove" => claude::remove_account("alias-sibling").unwrap(),
            "source" => {
                let bytes = std::fs::read_to_string(&fixture.external).unwrap();
                std::fs::write(
                    &fixture.external,
                    bytes.replace("external-source-access", "replacement-access"),
                )
                .unwrap();
            }
            "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                claude::CLAUDE_CODE_AUTH_SOURCE_ID,
                &fixture.external,
            )
            .unwrap(),
            _ => {}
        }
        let before = auth_bytes();
        let result = crate::auth::oauth::refresh_claude_source_owned_with(
            "alias-saved-refresh".into(),
            claude::ClaudeRefreshSource::External(source),
            |_| async { panic!("invalid source must fail before exchange") },
        )
        .await;
        assert!(result.is_err(), "{change}");
        assert_eq!(
            auth_bytes(),
            before,
            "{change}: rejected ambiguity must not be written"
        );
    }
}
