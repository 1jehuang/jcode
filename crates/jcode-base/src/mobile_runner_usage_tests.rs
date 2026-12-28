use super::*;
use jcode_protocol::AccountUsageWindow;
use serde_json::{Value, json};

fn snapshot() -> AccountUsageSnapshot {
    serde_json::from_value(json!({
        "label":"private-login-slot", "email":"someone@example.test", "exhausted":false,
        "primary_label":"5-hour window", "five_hour_ratio":0.125,
        "five_hour_resets_at":"2030-01-01T01:00:00+01:00",
        "secondary_label":"7-day", "seven_day_ratio":0.25,
        "seven_day_resets_at":"private diagnostics", "banked_resets":2,
        "banked_expires_at":"9999-12-31T23:59:59.999Z", "banked_next_at":"private",
        "additional_windows":[
            {"label":"Opus 7d", "usage_ratio":1.0},
            {"label":"Sonnet 7d", "usage_ratio":0.5},
            {"label":"sk-private-token", "usage_ratio":0.0},
            {"label":"Gemini", "usage_ratio":0.01},
            {"label":"Claude", "usage_ratio":0.42}
        ]
    }))
    .unwrap()
}

fn rows(accounts: &[AccountUsageSnapshot]) -> Value {
    serde_json::to_value(LiveAccountUsage::from_snapshots(
        accounts,
        &[],
        &AuthStatus::default(),
        1,
    ))
    .unwrap()
}

#[test]
fn only_masked_aggregate_limits_are_serialized() {
    assert_eq!(
        rows(&[snapshot()]),
        json!([{
            "provider":"anthropic", "auth_method":"oauth", "email":"s***e@example.test",
            "windows":[
                {"label":"5h", "left_pct":87, "resets_at_ms":1893456000000_i64},
                {"label":"7d", "left_pct":75},
                {"label":"Opus", "left_pct":0},
                {"label":"Sonnet", "left_pct":50},
                {"label":"Other", "left_pct":100},
                {"label":"Gemini", "left_pct":99}
            ],
            "banked_resets":2, "banked_expires_at_ms":253402300799999_i64
        }])
    );
}

#[test]
fn errors_never_disclose_diagnostics_or_stale_windows() {
    for (error, status) in [
        ("Usage authentication failed (401)", "expired"),
        (
            "Couldn't fetch usage (429: lookup throttled) (retry at private)",
            "throttled",
        ),
        (
            "Private request failed for raw@example.test: sk-secret",
            "unavailable",
        ),
    ] {
        let mut a = snapshot();
        a.email = Some("x@example.test".into());
        a.error = Some(error.into());
        a.exhausted = true;
        a.banked_resets = Some(0);
        assert_eq!(
            rows(&[a]),
            json!([{
                "provider":"anthropic", "auth_method":"oauth", "email":"x*@example.test", "status":status
            }])
        );
    }
}

#[test]
fn malformed_identity_numbers_and_rolled_windows_are_not_relayed() {
    let mut a = snapshot();
    a.five_hour_resets_at = Some("1970-01-01T00:00:00.001Z".into());
    a.seven_day_ratio = Some(f32::NAN);
    a.additional_windows = [-0.01, 1.01, f32::INFINITY]
        .map(|usage_ratio| AccountUsageWindow {
            label: "Other".into(),
            usage_ratio,
            resets_at: None,
        })
        .into();
    a.banked_resets = Some(1001);
    for bad in [
        "nickname",
        "a@b@c",
        "a@/path",
        "a@bad domain",
        "a@x\nsecret",
        "*@example.test",
        &format!("a@{}", "界".repeat(253)),
    ] {
        a.email = Some(bad.into());
        assert_eq!(rows(&[a.clone()]), json!([]));
    }
    a.email = None;
    a.exhausted = true;
    a.banked_resets = Some(1000);
    a.banked_expires_at = Some("1970-01-01T00:00:00.001Z".into());
    assert_eq!(
        rows(&[a.clone()]),
        json!([{"provider":"anthropic", "auth_method":"oauth", "status":"exhausted"}])
    );
    a.banked_expires_at = Some("9999-12-31T23:59:59-01:00".into());
    assert_eq!(
        rows(&[a]),
        json!([{"provider":"anthropic", "auth_method":"oauth", "status":"exhausted", "banked_resets":1000}])
    );
}

#[test]
fn configured_rows_do_not_inherit_an_email_or_limits() {
    let mut auth = AuthStatus {
        openai_has_api_key: true,
        antigravity: AuthState::Available,
        gemini: AuthState::Available,
        gemini_uses_api_key: true,
        ..Default::default()
    };
    auth.anthropic.has_api_key = true;
    let usage = LiveAccountUsage::from_snapshots(&[], &[snapshot()], &auth, 1);
    let rows = serde_json::to_value(usage).unwrap();
    assert_eq!(rows[0]["provider"], "openai");
    assert_eq!(
        &rows.as_array().unwrap()[1..],
        &[
            json!({"provider":"openai", "auth_method":"api_key"}),
            json!({"provider":"anthropic", "auth_method":"api_key"}),
            json!({"provider":"google", "auth_method":"oauth"}),
            json!({"provider":"gemini", "auth_method":"api_key"}),
        ]
    );
    let auth = AuthStatus {
        google: AuthState::Available,
        copilot: AuthState::Available,
        gemini: AuthState::Expired,
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(LiveAccountUsage::from_snapshots(&[], &[], &auth, 1)).unwrap(),
        json!([
            {"provider":"gemini", "auth_method":"oauth", "status":"expired"}
        ])
    );
}

#[test]
fn count_and_serialized_utf8_limits_apply_independently() {
    let mut a = snapshot();
    assert_eq!(rows(&vec![a.clone(); 50]).as_array().unwrap().len(), 16);
    a.email = Some(format!("someone@{}", "界".repeat(248)));
    let accounts = vec![a; 50];
    let usage = LiveAccountUsage::from_snapshots(&accounts, &[], &AuthStatus::default(), 1);
    let wire = serde_json::to_vec(&usage).unwrap();
    assert!(wire.len() <= 8192);
    assert!((1..16).contains(&usage.0.len()));
    assert!(wire.len() + 1 + serde_json::to_vec(&usage.0[0]).unwrap().len() > 8192);
}
