//! Round-trip tests for the fold-ledger slice that travels with a moved session.
use super::*;
use crate::storage;
use std::collections::HashMap;

struct HomeGuard(Option<std::ffi::OsString>);

impl HomeGuard {
    fn new(path: &Path) -> Self {
        let previous = crate::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", path);
        Self(previous)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => crate::env::set_var("JCODE_HOME", v),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }
}

/// Owners index on disk, same shape as folding.rs writes it.
fn write_owners(home: &Path, owners: &serde_json::Value) {
    let dir = home.join("folding");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("owners.json"), serde_json::to_vec(owners).unwrap()).unwrap();
}

#[test]
fn fold_state_travels_with_the_session_and_merges_on_arrival() {
    let _lock = storage::lock_test_env();
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();

    let ref_id = "0123456789abcdef-120.txt";
    let other_ref = "ffffffffffffffff-90.txt";
    let original = "WARN connection refused on port 5432, retrying\n".repeat(100);

    let _home = HomeGuard::new(source.path());
    let ledger = source.path().join("folding");
    std::fs::create_dir_all(&ledger).unwrap();
    std::fs::write(ledger.join(ref_id), &original).unwrap();
    std::fs::write(ledger.join(other_ref), "other session content").unwrap();
    write_owners(
        source.path(),
        &serde_json::json!({
            ref_id: ["moved-session", "local-session"],
            other_ref: ["other-session"],
        }),
    );

    stage_fold_state("moved-session", stage.path()).unwrap();
    let staged_dir = stage.path().join("folding");
    assert!(staged_dir.join(ref_id).is_file());
    assert!(
        !staged_dir.join(other_ref).exists(),
        "another session's ledger data must not travel"
    );
    let staged: serde_json::Value =
        serde_json::from_slice(&std::fs::read(staged_dir.join("owners.json")).unwrap()).unwrap();
    assert_eq!(staged[ref_id].as_array().unwrap().len(), 2);

    drop(_home);
    let _home = HomeGuard::new(destination.path());
    let dest_ledger = destination.path().join("folding");
    std::fs::create_dir_all(&dest_ledger).unwrap();
    std::fs::write(dest_ledger.join("local.txt"), "already here").unwrap();
    write_owners(
        destination.path(),
        &serde_json::json!({
            "aaaaaaaaaaaaaaaa-10.txt": ["dest-session"],
        }),
    );

    install_fold_state(stage.path()).unwrap();
    assert_eq!(
        std::fs::read(dest_ledger.join(ref_id)).unwrap(),
        original.as_bytes()
    );
    assert!(
        !dest_ledger.join(other_ref).exists(),
        "unrelated refs stay untransferred"
    );
    assert!(
        dest_ledger.join("local.txt").is_file(),
        "existing ledger intact"
    );
    let merged: HashMap<String, Vec<String>> =
        serde_json::from_slice(&std::fs::read(dest_ledger.join("owners.json")).unwrap()).unwrap();
    let mut moved = merged[ref_id].clone();
    moved.sort();
    assert_eq!(moved, ["local-session", "moved-session"]);
    assert!(merged.contains_key("aaaaaaaaaaaaaaaa-10.txt"));
}

#[test]
fn stage_and_install_survive_missing_folding_dirs() {
    let _lock = storage::lock_test_env();
    let source = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();

    let _home = HomeGuard::new(source.path());
    stage_fold_state("any-session", stage.path()).unwrap();
    drop(_home);
    let _home = HomeGuard::new(destination.path());
    stage_fold_state("any-session", stage.path()).unwrap();
    install_fold_state(stage.path()).unwrap();
}

#[test]
fn install_ignores_a_stage_without_fold_state() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let _home = HomeGuard::new(home.path());
    install_fold_state(stage.path()).unwrap();
}
