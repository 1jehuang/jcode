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

#[test]
fn moved_session_expands_its_folded_original_at_the_destination() {
    let _lock = storage::lock_test_env();
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let session_id = "move-e2e-session";

    // Fold on the source machine with the real pipeline, so the ledger and
    // owners index look exactly like production.
    let _home = HomeGuard::new(source.path());
    let output = "line of tool output that folds\n".repeat(200);
    let folded = crate::folding::fold_tool_output_for_session(session_id, "bash", &output, false);
    assert!(folded.folded, "long repetitive output must fold");
    let ref_id = folded
        .ref_id
        .expect("folded output carries a ref id")
        .to_string();

    stage_fold_state(session_id, stage.path()).unwrap();
    drop(_home);

    // Arrival on a fresh machine: install the archive slice and expand the
    // citation with the real lookup path. Greptile J85Bq claimed the move
    // ships only the ledger; this proves the original and its access record
    // both travel and resolve at the destination.
    let _home = HomeGuard::new(destination.path());
    install_fold_state(stage.path()).unwrap();
    let expanded = crate::folding::expand_ref_for_session(session_id, &ref_id)
        .expect("the moved session must recover its original at the destination");
    assert_eq!(expanded, output);

    // A session that never owned the ref on either machine is still denied.
    assert!(crate::folding::expand_ref_for_session("stranger", &ref_id).is_none());
}

#[test]
#[cfg(unix)]
fn install_keeps_a_competing_owner_write_during_the_merge() {
    use std::sync::mpsc;

    let _lock = storage::lock_test_env();
    let destination = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();

    // Stage an incoming ref with a grant for the moved session.
    let ref_id = "0123456789abcdef-120.txt";
    let staged_dir = stage.path().join("folding");
    std::fs::create_dir_all(&staged_dir).unwrap();
    std::fs::write(staged_dir.join(ref_id), "staged original").unwrap();
    std::fs::write(
        staged_dir.join("owners.json"),
        serde_json::to_vec(&serde_json::json!({ ref_id: ["moved-session"] })).unwrap(),
    )
    .unwrap();

    let _home = HomeGuard::new(destination.path());
    let ledger = destination.path().join("folding");
    std::fs::create_dir_all(&ledger).unwrap();

    // Hold the shared ownership lock the way a concurrent local fold does
    // while it writes its grant, and run the import concurrently. The
    // import must block on the lock instead of racing its read-modify-save
    // against the writer (greptile JQ2d).
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ledger.join(".owners.lock"))
        .unwrap();
    jcode_sys::flock(&lock_file, libc::LOCK_EX).unwrap();

    let (installed_tx, installed_rx) = mpsc::channel::<()>();
    let stage_path = stage.path().to_path_buf();
    let install = std::thread::spawn(move || {
        let done = install_fold_state(&stage_path);
        installed_tx.send(()).unwrap();
        done
    });
    // The import must still be blocked on the held lock.
    assert!(
        installed_rx
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_err(),
        "install must hold off until the concurrent owners writer releases the lock"
    );

    // The competing writer lands its grant, then releases the lock.
    std::fs::write(
        ledger.join("owners.json"),
        serde_json::to_vec(&serde_json::json!({
            "bbbbbbbbbbbbbbbb-90.txt": ["local-session"],
        }))
        .unwrap(),
    )
    .unwrap();
    drop(lock_file);

    install.join().unwrap().unwrap();
    let owners: HashMap<String, Vec<String>> =
        serde_json::from_slice(&std::fs::read(ledger.join("owners.json")).unwrap()).unwrap();
    assert!(
        owners[ref_id].contains(&"moved-session".to_string()),
        "the import's grant must land"
    );
    assert!(
        owners
            .get("bbbbbbbbbbbbbbbb-90.txt")
            .is_some_and(|sessions| sessions.contains(&"local-session".to_string())),
        "the competing writer's grant must survive the import's merge"
    );
}

#[test]
fn install_leaves_an_existing_original_untouched() {
    let _lock = storage::lock_test_env();
    let destination = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();

    // The destination already holds the same content-addressed original,
    // possibly mid-expansion by another session.
    let ref_id = "0123456789abcdef-120.txt";
    let ledger = destination.path().join("folding");
    std::fs::create_dir_all(&ledger).unwrap();
    std::fs::write(ledger.join(ref_id), "existing original content").unwrap();
    std::fs::write(
        ledger.join("owners.json"),
        serde_json::to_vec(&serde_json::json!({})).unwrap(),
    )
    .unwrap();

    let staged_dir = stage.path().join("folding");
    std::fs::create_dir_all(&staged_dir).unwrap();
    std::fs::write(staged_dir.join(ref_id), "staged copy").unwrap();
    std::fs::write(
        staged_dir.join("owners.json"),
        serde_json::to_vec(&serde_json::json!({ ref_id: ["moved-session"] })).unwrap(),
    )
    .unwrap();

    let _home = HomeGuard::new(destination.path());
    install_fold_state(stage.path()).unwrap();
    assert_eq!(
        std::fs::read(ledger.join(ref_id)).unwrap(),
        b"existing original content",
        "the existing original must never be truncated or rewritten"
    );
    // No publish temp files may linger next to the ledger.
    let leftovers: Vec<_> = std::fs::read_dir(&ledger)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".tmp-move-"))
        .collect();
    assert!(leftovers.is_empty(), "found {leftovers:?}");
    // The grant still merges.
    let owners: HashMap<String, Vec<String>> =
        serde_json::from_slice(&std::fs::read(ledger.join("owners.json")).unwrap()).unwrap();
    assert!(owners[ref_id].contains(&"moved-session".to_string()));
}
