//! Purpose: Exercise concurrent CAS, authentication, corruption, restart and recovery in isolated directories.
//! Invariants: Tests never read normal settings, history or credentials.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/tests.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, Barrier},
};

pub(super) struct IsolatedTempDir(pub tempfile::TempDir);
impl IsolatedTempDir {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    pub fn path(&self) -> &std::path::Path {
        self.0.path()
    }
}
pub(super) fn request(content: BlobRef, operation: &str, expected: Option<String>) -> Mutation {
    Mutation {
        artifact: "object".into(),
        expected,
        operation_id: operation.into(),
        title: "fixture".into(),
        kind: Kind::Markdown,
        content,
        assets: BTreeMap::new(),
        legacy_identity: None,
    }
}
pub(super) fn fixture() -> (IsolatedTempDir, Repository, LocalPrincipal, Mutation) {
    let temp = IsolatedTempDir::new();
    let repo = Repository::open(temp.path()).unwrap();
    let (owner, _) = repo.enroll_local().unwrap();
    let blob = repo
        .put_blob(&owner, b"# original", "text/markdown")
        .unwrap();
    (temp, repo, owner, request(blob, "create", None))
}

#[test]
fn immutable_revisions_authenticated_reads_and_bound_replays() {
    let (_temp, repo, owner, mutation) = fixture();
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    assert_eq!(repo.mutate(&owner, mutation.clone()).unwrap(), receipt);
    let mut changed = mutation.clone();
    changed.title = "different".into();
    assert!(
        repo.mutate(&owner, changed)
            .unwrap_err()
            .to_string()
            .contains("payload mismatch")
    );
    let (other, _) = repo.enroll_local().unwrap();
    assert!(repo.head(&other, "object").is_err());
    assert!(repo.revision(&other, &receipt.revision).is_err());
    assert!(
        repo.read_blob(&other, &receipt.revision, &mutation.content)
            .is_err()
    );
    assert!(repo.mutate(&other, mutation.clone()).is_err());
    let mut stolen = mutation.clone();
    stolen.artifact = "stolen".into();
    assert!(
        repo.mutate(&other, stolen)
            .unwrap_err()
            .to_string()
            .contains("staging grant")
    );
    let next = repo.put_blob(&owner, b"# edited", "text/markdown").unwrap();
    let second = repo
        .mutate(
            &owner,
            request(next, "edit", Some(receipt.revision.clone())),
        )
        .unwrap();
    assert_ne!(second.revision, receipt.revision);
    assert_eq!(
        repo.read_blob(&owner, &receipt.revision, &mutation.content)
            .unwrap(),
        b"# original"
    );
    assert_eq!(repo.head(&owner, "object").unwrap().0, second.revision);
}

#[test]
fn actual_concurrent_cas_has_exactly_one_winner() {
    let (temp, repo, owner, mutation) = fixture();
    let first = repo.mutate(&owner, mutation.clone()).unwrap();
    let barrier = Arc::new(Barrier::new(9));
    let workers: Vec<_> = (0..8)
        .map(|n| {
            let path = temp.path().to_path_buf();
            let owner = owner.clone();
            let barrier = barrier.clone();
            let mut request = mutation.clone();
            request.expected = Some(first.revision.clone());
            request.operation_id = format!("race_{n}");
            request.title = format!("writer {n}");
            std::thread::spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                let repository = loop {
                    match Repository::open(&path) {
                        Ok(repository) => break repository,
                        Err(error)
                            if error.to_string().contains("busy")
                                && std::time::Instant::now() < deadline =>
                        {
                            std::thread::yield_now()
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                barrier.wait();
                loop {
                    match repository.mutate(&owner, request.clone()) {
                        Err(error)
                            if error.to_string().contains("busy")
                                && std::time::Instant::now() < deadline =>
                        {
                            std::thread::yield_now()
                        }
                        result => break result,
                    }
                }
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| r
                .as_ref()
                .is_err_and(|e| e.to_string().contains("version conflict")))
            .count(),
        7
    );
    let winner = results.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(
        Repository::open(temp.path())
            .unwrap()
            .head(&owner, "object")
            .unwrap()
            .0,
        winner.revision
    );
}

#[test]
fn restart_ignores_partial_uncommitted_files_and_retains_acknowledged_receipt() {
    let (temp, repo, owner, mutation) = fixture();
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    let old_index = fs::read(temp.path().join("index.json")).unwrap();
    fs::write(temp.path().join(".partial-index"), b"{\"schema\":").unwrap();
    fs::write(temp.path().join("blobs/.partial-upload"), b"incomplete").unwrap();
    let orphan = repo
        .put_blob(&owner, b"uncommitted draft", "text/markdown")
        .unwrap();
    drop(repo);
    let recovered = Repository::open(temp.path()).unwrap();
    assert_eq!(
        recovered.head(&owner, "object").unwrap().0,
        receipt.revision
    );
    assert_eq!(recovered.mutate(&owner, mutation.clone()).unwrap(), receipt);
    assert!(
        recovered
            .read_blob(&owner, &receipt.revision, &orphan)
            .is_err()
    );
    // Simulate crash before the staging grant/index rename: prior committed index
    // plus finalized orphan bytes remains valid, with no visible new revision.
    fs::write(temp.path().join("index.json"), old_index).unwrap();
    assert_eq!(
        Repository::open(temp.path())
            .unwrap()
            .head(&owner, "object")
            .unwrap()
            .0,
        receipt.revision
    );
    fs::write(temp.path().join("index.json"), b"{broken").unwrap();
    assert!(Repository::open(temp.path()).is_err());
}

#[test]
fn wrong_credentials_cross_repository_handles_and_corruption_fail_closed() {
    let (temp, repo, owner, mutation) = fixture();
    assert!(repo.authenticate(owner.id(), &"0".repeat(64)).is_err());
    let other_temp = IsolatedTempDir::new();
    let other_repo = Repository::open(other_temp.path()).unwrap();
    assert!(
        other_repo
            .put_blob(&owner, b"bad", "text/markdown")
            .is_err()
    );
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    fs::write(
        temp.path().join("blobs").join(&mutation.content.digest),
        b"corrupt",
    )
    .unwrap();
    assert!(
        repo.read_blob(&owner, &receipt.revision, &mutation.content)
            .is_err()
    );
    assert!(Repository::open(temp.path()).is_err());
}

#[test]
fn missing_assets_wrong_sizes_and_bounds_do_not_commit() {
    let (_temp, repo, owner, mut mutation) = fixture();
    let missing = BlobRef {
        digest: digest(b"missing"),
        bytes: 7,
        mime: "text/plain".into(),
    };
    mutation.assets.insert("asset.txt".into(), missing);
    assert!(repo.mutate(&owner, mutation.clone()).is_err());
    assert!(repo.head(&owner, "object").is_err());
    mutation.assets.clear();
    mutation.content.bytes += 1;
    assert!(repo.mutate(&owner, mutation.clone()).is_err());
    mutation.content.bytes -= 1;
    mutation
        .assets
        .insert("../escape".into(), mutation.content.clone());
    assert!(repo.mutate(&owner, mutation).is_err());
    assert!(
        repo.put_blob(&owner, &vec![0; MAX_BLOB_BYTES + 1], "text/plain")
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn symlink_blob_and_index_are_rejected() {
    use std::os::unix::fs::symlink;
    let (temp, repo, owner, mutation) = fixture();
    let path = temp.path().join("blobs").join(&mutation.content.digest);
    let original = temp.path().join("original");
    fs::rename(&path, &original).unwrap();
    symlink(&original, &path).unwrap();
    assert!(repo.mutate(&owner, mutation).is_err());
    fs::remove_file(temp.path().join("index.json")).unwrap();
    symlink(&original, temp.path().join("index.json")).unwrap();
    assert!(Repository::open(temp.path()).is_err());
}

#[test]
fn recovery_reclaims_only_aged_orphans_and_keeps_revision_and_staging_pins() {
    let (temp, repo, owner, mutation) = fixture();
    repo.mutate(&owner, mutation.clone()).unwrap();
    let staged = repo
        .put_blob(&owner, b"retained draft", "text/plain")
        .unwrap();
    let orphan_name = digest(b"old orphan");
    let orphan = temp.path().join("blobs").join(&orphan_name);
    fs::write(&orphan, b"old orphan").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(90000);
    for name in [&orphan_name, &staged.digest, &mutation.content.digest] {
        fs::File::options()
            .write(true)
            .open(temp.path().join("blobs").join(name))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    }
    assert!(repo.recover(&owner, false).unwrap().removed.is_empty());
    let receipt = repo.recover(&owner, true).unwrap();
    assert_eq!(receipt.removed, vec![orphan_name]);
    assert!(!orphan.exists());
    assert!(receipt.retained.contains(&staged.digest));
    assert!(receipt.retained.contains(&mutation.content.digest));
    assert!(Repository::open(temp.path()).is_ok());
}

#[test]
fn malformed_head_and_cross_owner_parent_indexes_fail_closed() {
    let (temp, repo, owner, mutation) = fixture();
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    let path = temp.path().join("index.json");
    let original = fs::read(&path).unwrap();
    let mut index: serde_json::Value = serde_json::from_slice(&original).unwrap();
    index["heads"]["wrong_artifact"] = receipt.revision.clone().into();
    fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(Repository::open(temp.path()).is_err());
    fs::write(&path, original).unwrap();
    let (other, _) = repo.enroll_local().unwrap();
    let blob = repo.put_blob(&other, b"other", "text/markdown").unwrap();
    let mut other_request = request(blob, "other", None);
    other_request.artifact = "other".into();
    let other_receipt = repo.mutate(&other, other_request).unwrap();
    let mut index: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut revision = repo.revision(&owner, &receipt.revision).unwrap();
    revision.parent = Some(other_receipt.revision);
    let forged = revision.id().unwrap();
    index["revisions"][&forged] = serde_json::to_value(revision).unwrap();
    fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(Repository::open(temp.path()).is_err());
}

#[test]
fn held_lock_returns_busy_without_waiting() {
    let (_temp, repo, owner, mutation) = fixture();
    let _lock = repo.lock().unwrap();
    let start = std::time::Instant::now();
    assert!(
        repo.mutate(&owner, mutation)
            .unwrap_err()
            .to_string()
            .contains("busy")
    );
    assert!(start.elapsed() < std::time::Duration::from_millis(500));
}
