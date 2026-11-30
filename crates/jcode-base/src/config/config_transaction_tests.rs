//! Purpose: Verify raw TOML preservation, explicit snapshot defaults, failure atomicity and permission-preserving replacements.
//! Invariants: Fixtures own temporary paths and assert original bytes survive dropped or invalid mutations.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_transaction_tests.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: toml [test]

use super::*;

#[test]
fn explicit_snapshot_save_writes_defaults_and_replaces_stale_known_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let snapshot = Config::default();
    save_snapshot(path.clone(), &snapshot).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        toml::to_string_pretty(&snapshot).unwrap()
    );
    {
        let mut update = ConfigUpdate::open(path.clone()).unwrap();
        update.provider.openai_reasoning_effort = Some("high".into());
        update.save().unwrap();
    }
    // Whole snapshot replacement is explicit compatibility, not a targeted
    // update that promises to reconcile stale fields.
    save_snapshot(path.clone(), &snapshot).unwrap();
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        toml::to_string_pretty(&snapshot).unwrap()
    );
}

#[test]
fn raw_update_rejects_invalid_replacement_and_preserves_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "# retain\n[display]\ncentered = false\n";
    std::fs::write(&path, original).unwrap();
    let update = RawConfigUpdate::open(path.clone()).unwrap();
    assert!(update.save("[invalid").is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn raw_transaction_preserves_unknown_tables_comments_and_removals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "# personal configuration\n[provider]\n# selected by me\nopenai_reasoning_effort = 'low' # keep note\nfuture_field = 'keep'\n[future.extension]\nsetting = 42\n";
    std::fs::write(&path, original).unwrap();
    {
        let mut update = ConfigUpdate::open(path.clone()).unwrap();
        update.provider.openai_reasoning_effort = Some("high".into());
        update.save().unwrap();
    }
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("# personal configuration"));
    assert!(content.contains("# selected by me"));
    assert!(content.contains("# keep note"));
    let value: toml::Value = toml::from_str(&content).unwrap();
    assert_eq!(value["provider"]["future_field"].as_str(), Some("keep"));
    assert_eq!(
        value["future"]["extension"]["setting"].as_integer(),
        Some(42)
    );
    assert_eq!(
        value["provider"]["openai_reasoning_effort"].as_str(),
        Some("high")
    );
    {
        let mut update = ConfigUpdate::open(path.clone()).unwrap();
        update.provider.openai_reasoning_effort = None;
        update.save().unwrap();
    }
    let value: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(value["provider"].get("openai_reasoning_effort").is_none());
    assert_eq!(value["provider"]["future_field"].as_str(), Some("keep"));
}

#[test]
fn malformed_and_dropped_config_transactions_preserve_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[broken").unwrap();
    assert!(ConfigUpdate::open(path.clone()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[broken");
    let original = "# unchanged\n[display]\ncentered = false\n";
    std::fs::write(&path, original).unwrap();
    let mut update = ConfigUpdate::open(path.clone()).unwrap();
    update.display.centered = true;
    drop(update);
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn distinct_concurrent_config_fields_survive_serialized_transactions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[future]\nkeep = true\n").unwrap();
    let mut first = ConfigUpdate::open(path.clone()).unwrap();
    first.provider.openai_reasoning_effort = Some("high".into());
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (loaded_tx, loaded_rx) = std::sync::mpsc::channel();
    let second_path = path.clone();
    let worker = std::thread::spawn(move || {
        entered_tx.send(()).unwrap();
        let mut update = ConfigUpdate::open(second_path).unwrap();
        loaded_tx
            .send(update.provider.openai_reasoning_effort.clone())
            .unwrap();
        update.display.centered = true;
        update.save().unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(loaded_rx.try_recv().is_err());
    first.save().unwrap();
    drop(first);
    assert_eq!(
        loaded_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .as_deref(),
        Some("high")
    );
    worker.join().unwrap();
    let value: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(
        value["provider"]["openai_reasoning_effort"].as_str(),
        Some("high")
    );
    assert_eq!(value["display"]["centered"].as_bool(), Some(true));
    assert_eq!(value["future"]["keep"].as_bool(), Some(true));
}

#[cfg(unix)]
#[test]
fn replacement_preserves_permissions_and_does_not_mutate_old_inode() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[display]\ncentered = false\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let old = File::open(&path).unwrap();
    let mut update = ConfigUpdate::open(path.clone()).unwrap();
    update.display.centered = true;
    update.save().unwrap();
    let new = std::fs::metadata(path).unwrap();
    assert_eq!(new.permissions().mode() & 0o777, 0o640);
    assert_ne!(old.metadata().unwrap().ino(), new.ino());
}
