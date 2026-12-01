//! Purpose: Exercise actual bundle round trips and malformed filesystem bundle rejection.
//! Invariants: Malicious bundle fixtures cannot commit destination artifact heads.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/transfer_tests.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/tests.rs
//! ├── external: serde_json [test]
//! └── external: std [test]
use super::{
    tests::{IsolatedTempDir, fixture},
    *,
};
use std::fs;

#[test]
fn bundle_round_trip_rebinds_owner_without_importing_authority() {
    let (temp, repo, owner, mutation) = fixture();
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    let bundle = temp.path().join("bundle");
    repo.export_bundle(&owner, &receipt.revision, &bundle)
        .unwrap();
    let other_temp = IsolatedTempDir::new();
    let other_repo = Repository::open(other_temp.path()).unwrap();
    let (other, _) = other_repo.enroll_local().unwrap();
    let imported = other_repo
        .import_bundle(&other, &bundle, "imported", None, "transfer")
        .unwrap();
    assert_eq!(
        other_repo
            .import_bundle(&other, &bundle, "imported", None, "transfer")
            .unwrap(),
        imported
    );
    let revision = other_repo.revision(&other, &imported.revision).unwrap();
    assert_eq!(revision.owner, other.id());
    assert_eq!(revision.content, mutation.content);
    assert_eq!(
        other_repo
            .read_blob(&other, &imported.revision, &revision.content)
            .unwrap(),
        b"# original"
    );
    assert!(
        repo.export_bundle(&other, &receipt.revision, &temp.path().join("denied"))
            .is_err()
    );
}

#[test]
fn bundle_tampering_unknown_members_and_traversal_are_rejected_before_commit() {
    let (temp, repo, owner, mutation) = fixture();
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    let bundle = temp.path().join("bundle");
    repo.export_bundle(&owner, &receipt.revision, &bundle)
        .unwrap();
    let path = bundle.join("manifest.json");
    let original = fs::read(&path).unwrap();
    let mut manifest: transfer::TransferManifest = serde_json::from_slice(&original).unwrap();
    manifest
        .revision
        .assets
        .insert("../outside".into(), mutation.content.clone());
    manifest.revision_id = manifest.revision.id().unwrap();
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(
        repo.import_bundle(&owner, &bundle, "new", None, "bad")
            .is_err()
    );
    fs::write(&path, &original).unwrap();
    fs::write(bundle.join("extra"), b"undeclared").unwrap();
    assert!(
        repo.import_bundle(&owner, &bundle, "new", None, "bad")
            .is_err()
    );
    fs::remove_file(bundle.join("extra")).unwrap();
    fs::write(
        bundle.join("blobs").join(&mutation.content.digest),
        b"tampered",
    )
    .unwrap();
    assert!(
        repo.import_bundle(&owner, &bundle, "new", None, "bad")
            .is_err()
    );
    assert!(repo.head(&owner, "new").is_err());
}

#[cfg(unix)]
#[test]
fn bundle_symlink_files_and_directories_are_rejected() {
    use std::os::unix::fs::symlink;
    let (temp, repo, owner, mutation) = fixture();
    let receipt = repo.mutate(&owner, mutation.clone()).unwrap();
    let bundle = temp.path().join("bundle");
    repo.export_bundle(&owner, &receipt.revision, &bundle)
        .unwrap();
    let blob = bundle.join("blobs").join(&mutation.content.digest);
    fs::remove_file(&blob).unwrap();
    symlink(
        temp.path().join("blobs").join(&mutation.content.digest),
        &blob,
    )
    .unwrap();
    assert!(
        repo.import_bundle(&owner, &bundle, "new", None, "bad")
            .is_err()
    );
    let alias = temp.path().join("alias");
    symlink(&bundle, &alias).unwrap();
    assert!(
        repo.import_bundle(&owner, &alias, "new", None, "bad")
            .is_err()
    );
}
