use super::*;
use crate::auth::external::ExternalAuthSource;
use std::cell::Cell;

fn standalone_fixture() -> (ExternalFixture, std::path::PathBuf, serde_json::Value) {
    let fixture = ExternalFixture::new();
    claude::remove_account("work").unwrap();
    assert!(claude::list_accounts().unwrap().is_empty());
    crate::config::Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.external,
    )
    .unwrap();
    let kind = ExternalAuthSource::OpenClaw;
    let path = kind.path().unwrap();
    assert!(path.starts_with(fixture.sandbox.root()));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let members = serde_json::json!({"profiles": {
        "anthropic:a": {"type":"oauth", "access":"copy-a-access", "refresh":"copy-refresh", "expires":i64::MAX},
        "anthropic:b": {"type":"oauth", "access":"copy-b-access", "refresh":"copy-refresh", "expires":i64::MAX}
    }});
    std::fs::write(&path, members.to_string()).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(kind.source_id(), &path).unwrap();
    (fixture, path, members)
}

#[tokio::test]
async fn standalone_grant_removed_first_member_keeps_one_successor_for_the_other_copy() {
    let (fixture, path, mut members) = standalone_fixture();
    let (_, first) = fixture.source();
    let second =
        claude::ExternalClaudeRefreshSource::capture_tokens("copy-b-access", "copy-refresh")
            .unwrap();
    let calls = Cell::new(0);
    refresh_external_with("copy-refresh", &first, |_| async {
        calls.set(calls.get() + 1);
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    members["profiles"]
        .as_object_mut()
        .unwrap()
        .remove("anthropic:a");
    std::fs::write(&path, members.to_string()).unwrap();
    let (preferred, reloaded) = fixture.source();
    assert_eq!(preferred.refresh_token, "rotated-refresh");
    let tokens = refresh_external_with("copy-refresh", &reloaded, |_| async {
        calls.set(calls.get() + 1);
        Ok(fresh_rotation())
    })
    .await
    .unwrap();
    assert_eq!(tokens.refresh_token, "rotated-refresh");
    assert_eq!(second.reload().unwrap().refresh_token, "rotated-refresh");
    assert!(
        first.reload().is_err(),
        "removed proof cannot borrow another member's consent"
    );
    assert_eq!(calls.get(), 1);
    assert!(claude::list_accounts().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), members.to_string());
}

#[tokio::test]
async fn standalone_grant_concurrent_copies_share_the_actual_exchange() {
    let (fixture, path, _) = standalone_fixture();
    let (_, first) = fixture.source();
    let second =
        claude::ExternalClaudeRefreshSource::capture_tokens("copy-b-access", "copy-refresh")
            .unwrap();
    let foreign = std::fs::read(path).unwrap();
    let calls = Cell::new(0);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let leader = refresh_external_with("copy-refresh", &first, |_| async {
        calls.set(calls.get() + 1);
        started_tx.send(()).unwrap();
        release_rx.await.unwrap();
        Ok(fresh_rotation())
    });
    tokio::pin!(leader);
    assert!(futures::poll!(leader.as_mut()).is_pending());
    started_rx.await.unwrap();
    let follower = refresh_external_with("copy-refresh", &second, |_| async {
        calls.set(calls.get() + 1);
        Ok(fresh_rotation())
    });
    tokio::pin!(follower);
    assert!(
        futures::poll!(follower.as_mut()).is_pending(),
        "same refresh grant must have one flight"
    );
    release_tx.send(()).unwrap();
    let (a, b) = tokio::join!(leader, follower);
    assert_eq!(a.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(b.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(calls.get(), 1);
    assert_eq!(
        std::fs::read(ExternalAuthSource::OpenClaw.path().unwrap()).unwrap(),
        foreign
    );
    assert!(claude::list_accounts().unwrap().is_empty());
}

#[tokio::test]
async fn standalone_grant_each_queued_proof_keeps_its_own_member_and_consent_checks() {
    for change in ["revoke", "access", "refresh", "remove"] {
        let (fixture, path, mut members) = standalone_fixture();
        members["profiles"]
            .as_object_mut()
            .unwrap()
            .remove("anthropic:a");
        std::fs::write(&path, members.to_string()).unwrap();
        std::fs::write(
            &fixture.external,
            serde_json::json!({"claudeAiOauth": {
                "accessToken":"copy-a-access", "refreshToken":"copy-refresh", "expiresAt":i64::MAX
            }})
            .to_string(),
        )
        .unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &fixture.external,
        )
        .unwrap();
        let first =
            claude::ExternalClaudeRefreshSource::capture_tokens("copy-a-access", "copy-refresh")
                .unwrap();
        let second =
            claude::ExternalClaudeRefreshSource::capture_tokens("copy-b-access", "copy-refresh")
                .unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let leader = refresh_external_with("copy-refresh", &first, |_| async {
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(fresh_rotation())
        });
        tokio::pin!(leader);
        assert!(futures::poll!(leader.as_mut()).is_pending());
        started_rx.await.unwrap();
        let follower = refresh_external_with("copy-refresh", &second, |_| async {
            panic!("a revoked or replaced proof must not reach an endpoint")
        });
        tokio::pin!(follower);
        assert!(futures::poll!(follower.as_mut()).is_pending());
        match change {
            "revoke" => crate::config::Config::revoke_external_auth_source_for_path(
                ExternalAuthSource::OpenClaw.source_id(),
                &path,
            )
            .unwrap(),
            "remove" => {
                members["profiles"]
                    .as_object_mut()
                    .unwrap()
                    .remove("anthropic:b");
            }
            "access" => {
                members["profiles"]["anthropic:b"]["access"] = serde_json::json!("new-access")
            }
            "refresh" => {
                members["profiles"]["anthropic:b"]["refresh"] = serde_json::json!("new-refresh")
            }
            _ => unreachable!(),
        }
        std::fs::write(&path, members.to_string()).unwrap();
        release_tx.send(()).unwrap();
        let (a, b) = tokio::join!(leader, follower);
        assert_eq!(a.unwrap().refresh_token, "rotated-refresh");
        assert!(b.is_err(), "{change}");
        assert!(second.reload().is_err(), "{change}");
        assert_eq!(first.reload().unwrap().refresh_token, "rotated-refresh");
        assert_eq!(std::fs::read_to_string(path).unwrap(), members.to_string());
        assert!(claude::list_accounts().unwrap().is_empty());
    }
}

#[tokio::test]
async fn standalone_grant_same_access_with_different_refresh_grants_stays_parallel() {
    let (fixture, path, mut members) = standalone_fixture();
    members["profiles"]["anthropic:b"]["access"] = serde_json::json!("copy-a-access");
    members["profiles"]["anthropic:b"]["refresh"] = serde_json::json!("different-refresh");
    std::fs::write(&path, members.to_string()).unwrap();
    let first =
        claude::ExternalClaudeRefreshSource::capture_tokens("copy-a-access", "copy-refresh")
            .unwrap();
    let second =
        claude::ExternalClaudeRefreshSource::capture_tokens("copy-a-access", "different-refresh")
            .unwrap();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let leader = refresh_external_with("copy-refresh", &first, |_| async {
        release_rx.await.unwrap();
        Ok(fresh_rotation())
    });
    tokio::pin!(leader);
    assert!(futures::poll!(leader.as_mut()).is_pending());
    let independent = refresh_external_with("different-refresh", &second, |grant| async move {
        assert_eq!(grant, "different-refresh");
        let mut tokens = fresh_rotation();
        tokens.access_token = "independent-access".into();
        tokens.refresh_token = "independent-refresh".into();
        Ok(tokens)
    })
    .await
    .unwrap();
    release_tx.send(()).unwrap();
    assert_eq!(leader.await.unwrap().refresh_token, "rotated-refresh");
    assert_eq!(independent.refresh_token, "independent-refresh");
    assert_eq!(first.reload().unwrap().refresh_token, "rotated-refresh");
    assert_eq!(
        second.reload().unwrap().refresh_token,
        "independent-refresh"
    );
    assert!(claude::list_accounts().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), members.to_string());
    assert!(fixture.cache().is_file());
}

#[tokio::test]
async fn standalone_grant_original_and_successor_proofs_share_the_current_grant() {
    let (fixture, path, mut members) = standalone_fixture();
    let (_, first) = fixture.source();
    refresh_external_with("copy-refresh", &first, |_| async { Ok(fresh_rotation()) })
        .await
        .unwrap();
    members["profiles"]["anthropic:c"] = serde_json::json!({"type":"oauth", "access":"rotated-access",
        "refresh":"rotated-refresh", "expires":i64::MAX});
    std::fs::write(&path, members.to_string()).unwrap();
    let successor =
        claude::ExternalClaudeRefreshSource::capture_tokens("rotated-access", "rotated-refresh")
            .unwrap();
    let calls = Cell::new(0);
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let leader = refresh_external_with("rotated-refresh", &first, |grant| {
        assert_eq!(grant, "rotated-refresh");
        async {
            calls.set(calls.get() + 1);
            release_rx.await.unwrap();
            let mut tokens = fresh_rotation();
            tokens.refresh_token = "next-refresh".into();
            Ok(tokens)
        }
    });
    tokio::pin!(leader);
    assert!(futures::poll!(leader.as_mut()).is_pending());
    let follower = refresh_external_with("rotated-refresh", &successor, |_| async {
        calls.set(calls.get() + 1);
        Ok(fresh_rotation())
    });
    tokio::pin!(follower);
    assert!(futures::poll!(follower.as_mut()).is_pending());
    release_tx.send(()).unwrap();
    let (a, b) = tokio::join!(leader, follower);
    assert_eq!(a.unwrap().refresh_token, "next-refresh");
    assert_eq!(b.unwrap().refresh_token, "next-refresh");
    assert_eq!(first.reload().unwrap().refresh_token, "next-refresh");
    assert_eq!(successor.reload().unwrap().refresh_token, "next-refresh");
    assert_eq!(calls.get(), 1);
}
