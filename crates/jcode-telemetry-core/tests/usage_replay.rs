//! Exercise the real (non-cfg(test)) opt-in path without starting a sender.
use jcode_telemetry_core::{is_enabled, set_usage_telemetry_enabled};
use std::fs;

#[test]
fn reenable_waits_for_opted_out_backlog_to_be_cleared() {
    // This integration binary has its own process. Keep all state in a fresh home.
    let home = tempfile::tempdir().unwrap();
    jcode_core::env::set_var("JCODE_HOME", home.path());
    jcode_core::env::remove_var("JCODE_NO_TELEMETRY");
    jcode_core::env::remove_var("DO_NOT_TRACK");
    assert_eq!(jcode_storage::jcode_dir().unwrap(), home.path());
    let dir = home.path().join("telemetry_usage_outbox");
    fs::create_dir(&dir).unwrap();
    let report = dir.join("report.json");
    fs::write(&report, b"private").unwrap();
    fs::write(home.path().join("no_telemetry"), b"1").unwrap();
    assert!(!is_enabled());

    let lease = fs::File::create(dir.join("delivery.lock")).unwrap();
    lease.lock().unwrap();
    assert!(!set_usage_telemetry_enabled(true));
    assert!(!is_enabled());
    assert_eq!(fs::read(&report).unwrap(), b"private");
    drop(lease);

    assert!(set_usage_telemetry_enabled(true));
    assert!(!report.exists());
    assert!(is_enabled());
}
