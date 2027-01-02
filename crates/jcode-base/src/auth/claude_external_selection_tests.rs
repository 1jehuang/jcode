use super::*;
use crate::auth::external::ExternalAuthSource;
use crate::config::Config;

fn chooser_fixture() -> ExternalFixture {
    let fixture = ExternalFixture::new();
    Config::revoke_external_auth_source_for_path(
        claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &fixture.external,
    )
    .unwrap();
    claude::save_auth_file(&JcodeAuthFile::default()).unwrap();
    fixture
}

fn candidate(source: ExternalAuthSource, access: &str, refresh: &str, expires: i64) {
    let path = source.path().unwrap();
    assert!(path.starts_with(crate::storage::jcode_dir().unwrap()));
    let value = match source {
        ExternalAuthSource::Pi => serde_json::json!({"anthropic": {
            "type":"oauth", "access":access, "refresh":refresh, "expires":expires
        }}),
        ExternalAuthSource::Hermes => serde_json::json!({"credential_pool":{"anthropic":[{
            "auth_type":"oauth_external", "access_token":access,
            "refresh_token":refresh, "expires_at_ms":expires
        }]}}),
        _ => unreachable!(),
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, value.to_string()).unwrap();
    Config::allow_external_auth_source_for_path(source.source_id(), &path).unwrap();
}

async fn rotate_pi(
    _fixture: &ExternalFixture,
    expires: i64,
) -> claude::ExternalClaudeRefreshSource {
    candidate(ExternalAuthSource::Pi, "pi-access", "pi-refresh", i64::MAX);
    let source =
        claude::ExternalClaudeRefreshSource::capture_tokens("pi-access", "pi-refresh").unwrap();
    refresh_external_with("pi-refresh", &source, |token| async move {
        assert_eq!(token, "pi-refresh");
        let mut tokens = fresh_rotation();
        tokens.access_token = "pi-successor-access".into();
        tokens.refresh_token = "pi-successor-refresh".into();
        tokens.expires_at = expires;
        Ok(tokens)
    })
    .await
    .unwrap();
    source
}

#[tokio::test]
async fn retained_pi_successor_precedes_unrelated_fresh_hermes() {
    let fixture = chooser_fixture();
    let proof = rotate_pi(&fixture, i64::MAX).await;
    candidate(ExternalAuthSource::Pi, "pi-access", "pi-refresh", 1);
    candidate(
        ExternalAuthSource::Hermes,
        "hermes-access",
        "hermes-refresh",
        i64::MAX,
    );
    let pi = std::fs::read(ExternalAuthSource::Pi.path().unwrap()).unwrap();
    let hermes = std::fs::read(ExternalAuthSource::Hermes.path().unwrap()).unwrap();
    let saved = auth_bytes();
    assert_eq!(proof.reload().unwrap().access_token, "pi-successor-access");
    assert_eq!(
        claude::load_credentials().unwrap().access_token,
        "pi-successor-access"
    );
    assert_eq!(auth_bytes(), saved);
    assert_eq!(
        std::fs::read(ExternalAuthSource::Pi.path().unwrap()).unwrap(),
        pi
    );
    assert_eq!(
        std::fs::read(ExternalAuthSource::Hermes.path().unwrap()).unwrap(),
        hermes
    );
}

#[test]
fn no_overlay_keeps_source_order_and_raw_expiry_preference() {
    for (pi_expiry, hermes_expiry, expected) in [
        (i64::MAX, i64::MAX, "pi-access"),
        (1, i64::MAX, "hermes-access"),
        (i64::MAX, 1, "pi-access"),
        (1, 1, "pi-access"),
    ] {
        let _fixture = chooser_fixture();
        candidate(ExternalAuthSource::Pi, "pi-access", "pi-refresh", pi_expiry);
        candidate(
            ExternalAuthSource::Hermes,
            "hermes-access",
            "hermes-refresh",
            hermes_expiry,
        );
        assert_eq!(claude::load_credentials().unwrap().access_token, expected);
        assert_eq!(
            crate::auth::external::load_anthropic_oauth_tokens()
                .unwrap()
                .access_token,
            expected
        );
    }
}

#[tokio::test]
async fn chooser_compares_retained_expiry_across_original_source_expiry() {
    for (retained_expiry, expected) in [(i64::MAX, "pi-successor-access"), (1, "hermes-access")] {
        let fixture = chooser_fixture();
        rotate_pi(&fixture, retained_expiry).await;
        candidate(
            ExternalAuthSource::Hermes,
            "hermes-access",
            "hermes-refresh",
            i64::MAX,
        );
        for original_expiry in [i64::MAX, 1] {
            candidate(
                ExternalAuthSource::Pi,
                "pi-access",
                "pi-refresh",
                original_expiry,
            );
            assert_eq!(claude::load_credentials().unwrap().access_token, expected);
            // Raw import APIs and other providers still compare the foreign expiry.
            assert_eq!(
                crate::auth::external::load_anthropic_oauth_tokens()
                    .unwrap()
                    .access_token,
                if original_expiry == 1 {
                    "hermes-access"
                } else {
                    "pi-access"
                }
            );
        }
    }
}

#[tokio::test]
async fn chooser_does_not_transfer_successors_to_changed_or_unapproved_sources() {
    for change in ["approval", "pair"] {
        let fixture = chooser_fixture();
        let proof = rotate_pi(&fixture, i64::MAX).await;
        candidate(ExternalAuthSource::Pi, "pi-access", "pi-refresh", 1);
        candidate(
            ExternalAuthSource::Hermes,
            "hermes-access",
            "hermes-refresh",
            i64::MAX,
        );
        if change == "approval" {
            Config::revoke_external_auth_source_for_path(
                ExternalAuthSource::Pi.source_id(),
                &ExternalAuthSource::Pi.path().unwrap(),
            )
            .unwrap();
        } else {
            candidate(
                ExternalAuthSource::Pi,
                "replacement-access",
                "replacement-refresh",
                1,
            );
        }
        assert!(proof.reload().is_err(), "{change}");
        assert_eq!(
            claude::load_credentials().unwrap().access_token,
            "hermes-access",
            "{change}"
        );
    }
}

#[tokio::test]
async fn chooser_does_not_hide_revoked_saved_binding_behind_fresh_hermes() {
    let fixture = chooser_fixture();
    let mut account = login("pi-saved", "pi-refresh");
    account.access = "pi-access".into();
    claude::upsert_account(account).unwrap();
    let proof = rotate_pi(&fixture, i64::MAX).await;
    let mut replacement = claude::load_auth_file()
        .unwrap()
        .anthropic_accounts
        .remove(0);
    replacement.expires = 1;
    claude::remove_account(&replacement.label).unwrap();
    let replaced_label = replacement.label.clone();
    claude::upsert_account(replacement).unwrap();
    assert_ne!(
        crate::auth::account_pins::claude_pin(&replaced_label)
            .unwrap()
            .record_id,
        proof.saved_pin().unwrap().record_id
    );
    candidate(ExternalAuthSource::Pi, "pi-access", "pi-refresh", 1);
    candidate(
        ExternalAuthSource::Hermes,
        "hermes-access",
        "hermes-refresh",
        i64::MAX,
    );
    let before = auth_bytes();
    assert!(proof.reload().is_err());
    assert!(claude::load_credentials().is_err());
    assert_eq!(auth_bytes(), before);
}

#[tokio::test]
async fn chooser_does_not_hide_invalid_retained_grant_behind_fresh_hermes() {
    let fixture = chooser_fixture();
    rotate_pi(&fixture, i64::MAX).await;
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.cache()).unwrap()).unwrap();
    for tokens in stored.as_object_mut().unwrap().values_mut() {
        tokens["access_token"] = serde_json::json!("");
    }
    std::fs::write(fixture.cache(), stored.to_string()).unwrap();
    candidate(ExternalAuthSource::Pi, "pi-access", "pi-refresh", 1);
    candidate(
        ExternalAuthSource::Hermes,
        "hermes-access",
        "hermes-refresh",
        i64::MAX,
    );
    assert!(claude::load_credentials().is_err());
}
