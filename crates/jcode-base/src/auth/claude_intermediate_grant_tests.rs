use super::*;
use crate::auth::external::ExternalAuthSource;
use std::cell::Cell;

fn successor(generation: u8) -> OAuthTokens {
    let mut tokens = fresh_rotation();
    tokens.access_token = format!("intermediate-access-{generation}");
    tokens.refresh_token = format!("intermediate-refresh-{generation}");
    tokens
}

struct History {
    fixture: ExternalFixture,
    path: std::path::PathBuf,
    bytes: Vec<u8>,
    retained: claude::ExternalClaudeRefreshSource,
    pin: jcode_provider_core::AccountPin,
}

impl History {
    async fn admitted() -> Self {
        let fixture = ExternalFixture::new();
        let original = claude::load_claude_code_credentials().unwrap();
        let first = claude::ExternalClaudeRefreshSource::capture_tokens(
            &original.access_token,
            &original.refresh_token,
        )
        .unwrap();
        let calls = Cell::new(0);
        refresh_external_with(&original.refresh_token, &first, |grant| {
            assert_eq!(grant, original.refresh_token);
            calls.set(calls.get() + 1);
            async { Ok(successor(1)) }
        })
        .await
        .unwrap();
        let path = ExternalAuthSource::OpenClaw.path().unwrap();
        assert!(path.starts_with(fixture.sandbox.root()));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = serde_json::to_vec(&serde_json::json!({"profiles": {
            "anthropic:b": {"type":"oauth", "access":"intermediate-access-1",
                "refresh":"intermediate-refresh-1", "expires":i64::MAX}
        }}))
        .unwrap();
        std::fs::write(&path, &bytes).unwrap();
        crate::config::Config::allow_external_auth_source_for_path(
            ExternalAuthSource::OpenClaw.source_id(),
            &path,
        )
        .unwrap();
        let retained = Self::capture_b();
        assert!(retained.saved_pin().is_none());
        refresh_external_with("intermediate-refresh-1", &first, |grant| {
            assert_eq!(grant, "intermediate-refresh-1");
            calls.set(calls.get() + 1);
            async { Ok(successor(2)) }
        })
        .await
        .unwrap();
        assert_eq!(calls.get(), 2);
        let foreign = std::fs::read(&fixture.external).unwrap();
        let label = claude::import_native_credentials_into_account_from(original).unwrap();
        let pin = crate::auth::account_pins::claude_pin(&label).unwrap();
        assert_eq!(
            crate::auth::account_pins::load_claude(&pin)
                .unwrap()
                .0
                .refresh_token,
            "intermediate-refresh-2"
        );
        assert_eq!(std::fs::read(&fixture.external).unwrap(), foreign);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            claude::load_auth_file()
                .unwrap()
                .active_anthropic_account
                .as_deref(),
            Some("work")
        );
        claude::set_active_account_override(Some("work".into()));
        Self {
            fixture,
            path,
            bytes,
            retained,
            pin,
        }
    }

    fn capture_b() -> claude::ExternalClaudeRefreshSource {
        claude::ExternalClaudeRefreshSource::capture_tokens(
            "intermediate-access-1",
            "intermediate-refresh-1",
        )
        .unwrap()
    }

    async fn rotate_and_remove_a(&self) {
        let calls = Cell::new(0);
        refresh_claude_tokens_for_account_with(
            "intermediate-refresh-2",
            &self.pin.label,
            |grant| {
                assert_eq!(grant, "intermediate-refresh-2");
                calls.set(calls.get() + 1);
                async { Ok(successor(3)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.get(), 1);
        std::fs::remove_file(&self.fixture.external).unwrap();
    }

    fn assert_b(&self, source: &claude::ExternalClaudeRefreshSource) {
        assert_eq!(
            source.reload().unwrap().refresh_token,
            "intermediate-refresh-3"
        );
        let current = Self::capture_b();
        assert_eq!(current.saved_pin().unwrap().record_id, self.pin.record_id);
        assert_eq!(
            claude::get_active_account_override().as_deref(),
            Some("work")
        );
        assert_eq!(
            claude::load_auth_file()
                .unwrap()
                .active_anthropic_account
                .as_deref(),
            Some("work")
        );
        assert_eq!(std::fs::read(&self.path).unwrap(), self.bytes);
    }
}

#[tokio::test]
async fn intermediate_grant_retained_copy_follows_native_admission_and_saved_rotation() {
    let history = History::admitted().await;
    history.rotate_and_remove_a().await;
    history.assert_b(&history.retained);
    let reused = refresh_external_with("intermediate-refresh-1", &history.retained, |_| async {
        panic!("the intermediate proof must reuse its original saved UUID")
    })
    .await
    .unwrap();
    assert_eq!(reused.refresh_token, "intermediate-refresh-3");
}

#[tokio::test]
async fn intermediate_grant_fresh_copy_follows_native_admission_and_saved_rotation() {
    let history = History::admitted().await;
    history.rotate_and_remove_a().await;
    let fresh = History::capture_b();
    history.assert_b(&fresh);
    let reused = refresh_external_with("intermediate-refresh-1", &fresh, |_| async {
        panic!("a fresh independent B proof must not spend the old chain tip")
    })
    .await
    .unwrap();
    assert_eq!(reused.refresh_token, "intermediate-refresh-3");
}

#[tokio::test]
async fn intermediate_grant_queued_copy_promotes_and_rekeys_without_an_extra_exchange() {
    let history = History::admitted().await;
    let calls = Cell::new(0);
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let leader = refresh_claude_tokens_for_account_with(
        "intermediate-refresh-2",
        &history.pin.label,
        |_| async {
            calls.set(calls.get() + 1);
            release_rx.await.unwrap();
            Ok(successor(3))
        },
    );
    tokio::pin!(leader);
    assert!(futures::poll!(leader.as_mut()).is_pending());
    std::fs::remove_file(&history.fixture.external).unwrap();
    let follower = refresh_external_with("intermediate-refresh-1", &history.retained, |_| async {
        panic!("the queued intermediate copy must join and rekey to the saved successor")
    });
    tokio::pin!(follower);
    assert!(futures::poll!(follower.as_mut()).is_pending());
    release_tx.send(()).unwrap();
    let (a, b) = tokio::join!(leader, follower);
    assert_eq!(a.unwrap().refresh_token, "intermediate-refresh-3");
    assert_eq!(b.unwrap().refresh_token, "intermediate-refresh-3");
    assert_eq!(calls.get(), 1);
    history.assert_b(&history.retained);
}

async fn assert_b_fails_closed(history: &History) {
    assert!(history.retained.reload().is_err());
    assert!(
        claude::ExternalClaudeRefreshSource::capture_tokens(
            "intermediate-access-1",
            "intermediate-refresh-1",
        )
        .is_err()
    );
    let refreshed = refresh_external_with("intermediate-refresh-1", &history.retained, |_| async {
        panic!("a fail-closed intermediate proof must not exchange a grant")
    })
    .await;
    assert!(refreshed.is_err());
}

#[tokio::test]
async fn intermediate_grant_fails_closed_after_its_approval_is_revoked() {
    let history = History::admitted().await;
    history.rotate_and_remove_a().await;
    crate::config::Config::revoke_external_auth_source_for_path(
        ExternalAuthSource::OpenClaw.source_id(),
        &history.path,
    )
    .unwrap();
    assert_b_fails_closed(&history).await;
}

#[tokio::test]
async fn intermediate_grant_fails_closed_after_its_saved_record_is_replaced() {
    let history = History::admitted().await;
    history.rotate_and_remove_a().await;
    let mut auth = claude::load_auth_file().unwrap();
    let account = auth
        .anthropic_accounts
        .iter_mut()
        .find(|account| account.record_id == history.pin.record_id)
        .unwrap();
    account.record_id = Some(uuid::Uuid::new_v4().to_string());
    claude::save_auth_file(&auth).unwrap();
    assert_b_fails_closed(&history).await;
}
