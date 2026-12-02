// Purpose: Test that telemetry categories gate events independently and account email needs explicit opt-in.
use super::*;

#[test]
fn telemetry_categories_gate_events_independently() {
    let _guard = lock_test_env();
    set_category_settings([false, true, false, true, true, true]);
    assert!(is_enabled());
    assert!(!TelemetryCategory::Crashes.enabled());
    assert!(TelemetryCategory::Usage.enabled());
    assert!(!categories::payload_allowed(
        &serde_json::json!({"event": "session_crash"})
    ));
    assert!(!categories::payload_allowed(
        &serde_json::json!({"event": "transcript"})
    ));
    assert!(categories::payload_allowed(
        &serde_json::json!({"event": "session_start"})
    ));
    assert_eq!(category_settings(), [false, true, false, true, true, true]);

    set_category_settings([false; 6]);
    assert!(!is_enabled());
    set_category_settings([true; 6]);
    assert!(content_sharing_enabled());
    assert_eq!(category_settings(), [true; 6]);
}

#[test]
fn account_email_telemetry_requires_explicit_opt_in() {
    let _guard = global_test_lock();
    assert_eq!(category_settings(), [false, true, true, true, true, false]);
    // Legacy opt-out preferences do not constitute positive consent.
    let dir = storage::jcode_dir().unwrap();
    std::fs::write(dir.join("no_telemetry_accounts"), b"1").unwrap();
    std::fs::remove_file(dir.join("no_telemetry_accounts")).unwrap();
    assert!(!TelemetryCategory::Accounts.enabled());
    assert!(!oauth_account::enqueue_oauth_account(
        "openai",
        "test@example.com"
    ));
    assert!(!categories::payload_allowed(
        &serde_json::json!({"event":"oauth_account"})
    ));
    let mut settings = category_settings();
    settings[5] = true;
    set_category_settings(settings);
    assert!(TelemetryCategory::Accounts.enabled());
    assert!(categories::payload_allowed(
        &serde_json::json!({"event":"oauth_account"})
    ));
    settings[5] = false;
    set_category_settings(settings);
    assert!(!TelemetryCategory::Accounts.enabled());
    assert!(!dir.join("telemetry_share_accounts_v1").exists());
    settings[5] = true;
    set_category_settings(settings);
    jcode_core::env::set_var("DO_NOT_TRACK", "1");
    assert!(!TelemetryCategory::Accounts.enabled());
}
