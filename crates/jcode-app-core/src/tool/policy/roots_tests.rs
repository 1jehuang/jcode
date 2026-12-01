//! Purpose: Prove symlink identity, stage/commit conflicts, network rejection, access separation, inert config and scoped inheritance of access roots.
//! Invariants: Tests use only tempfile directories and unique session ids.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/roots_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── external: std [test]
//! └── external: tempfile [test]

use super::*;
use std::fs;

fn sid(tag: &str) -> String {
    format!("roots-test-{tag}-{}", std::process::id())
}

fn add(session: &str, path: &Path, access: RootAccess) -> u64 {
    let staged = stage_add(session, path, access).unwrap();
    commit(staged, roots_revision(session), false).unwrap()
}

#[cfg(unix)]
#[test]
fn symlinked_root_resolves_to_target_identity() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let staged = stage_add(&sid("symlink"), &link, RootAccess::Read).unwrap();
    let meta = fs::metadata(&target).unwrap();
    assert_eq!(staged.entry.path, target.canonicalize().unwrap());
    assert_eq!(
        (staged.entry.dev, staged.entry.ino),
        (meta.dev(), meta.ino())
    );
}

#[cfg(unix)]
#[test]
fn swap_between_stage_and_commit_conflicts_and_keeps_roots() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    let session = sid("swap");
    let staged = stage_add(&session, &link, RootAccess::Write).unwrap();
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&b, &link).unwrap();
    assert!(matches!(
        commit(staged, 0, false),
        Err(RootError::Conflict(_))
    ));
    assert_eq!(roots_revision(&session), 0);
    assert!(session_roots(&session).is_empty());
    assert_eq!(roots_allow(&session, &a, false), None);

    // Same-path replacement by a new directory also changes identity.
    let staged = stage_add(&session, &a, RootAccess::Read).unwrap();
    fs::remove_dir(&a).unwrap();
    fs::create_dir(&b.join("x")).unwrap();
    fs::rename(b.join("x"), &a).unwrap();
    assert!(matches!(
        commit(staged, 0, false),
        Err(RootError::Conflict(_))
    ));
    clear_roots(&session);
}

#[test]
fn revision_mismatch_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let session = sid("revision");
    let first = stage_add(&session, dir.path(), RootAccess::Read).unwrap();
    let second = stage_add(&session, dir.path(), RootAccess::Write).unwrap();
    assert_eq!(commit(first, 0, false), Ok(1));
    assert!(matches!(
        commit(second, 0, false),
        Err(RootError::Conflict(_))
    ));
    assert_eq!(session_roots(&session)[0].access, RootAccess::Read);
    clear_roots(&session);
}

#[test]
fn rejects_files_and_network_filesystems() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f");
    fs::write(&file, "x").unwrap();
    assert!(matches!(
        stage_add(&sid("file"), &file, RootAccess::Read),
        Err(RootError::NotDirectory(_))
    ));
    // A real network mount cannot be created in a tempdir; the statfs probe
    // feeds this classifier, and a local tempdir must not be misclassified.
    for fs in ["nfs", "smbfs", "afpfs", "webdav", "cifs"] {
        assert!(is_network_fstype(fs), "{fs}");
    }
    for fs in ["apfs", "hfs", "ext4", "tmpfs", "local"] {
        assert!(!is_network_fstype(fs), "{fs}");
    }
    if let Some(fs) = fstype(dir.path()) {
        assert!(!is_network_fstype(&fs), "tempdir reported as {fs}");
    }
}

#[test]
fn read_root_does_not_admit_write() {
    let dir = tempfile::tempdir().unwrap();
    let (ro, rw) = (dir.path().join("ro"), dir.path().join("rw"));
    fs::create_dir(&ro).unwrap();
    fs::create_dir(&rw).unwrap();
    let session = sid("access");
    add(&session, &ro, RootAccess::Read);
    add(&session, &rw, RootAccess::Write);
    assert_eq!(
        roots_allow(&session, &ro.join("new.txt"), false),
        Some(true)
    );
    assert_eq!(
        roots_allow(&session, &ro.join("new.txt"), true),
        Some(false)
    );
    assert_eq!(roots_allow(&session, &rw.join("a/b.txt"), true), Some(true));
    assert_eq!(
        roots_allow(&session, &dir.path().join("other"), false),
        Some(false)
    );
    assert_eq!(
        roots_allow(&session, &rw.join("../ro/x"), true),
        Some(false)
    );
    clear_roots(&session);
}

#[test]
fn staging_is_inert_and_config_discovery_defaults_off() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "x").unwrap();
    fs::create_dir_all(dir.path().join(".jcode")).unwrap();
    let session = sid("config");
    let staged = stage_add(&session, dir.path(), RootAccess::Read).unwrap();
    assert!(!staged.entry.config_discovery);
    assert_eq!(staged.config_candidates.len(), 2);
    assert!(session_roots(&session).is_empty());
    commit(staged, 0, false).unwrap();
    assert!(!session_roots(&session)[0].config_discovery);
    let staged = stage_add(&session, dir.path(), RootAccess::Read).unwrap();
    commit(staged, 1, true).unwrap();
    assert!(session_roots(&session)[0].config_discovery);
    clear_roots(&session);
}

#[test]
fn only_intended_session_and_children_inherit() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let (parent, child, other) = (sid("parent"), sid("child"), sid("other"));
    add(&parent, &a, RootAccess::Read);
    add(&parent, &b, RootAccess::Write);
    let (ca, cb) = (a.canonicalize().unwrap(), b.canonicalize().unwrap());
    inherit(
        &parent,
        &child,
        &[
            (ca.clone(), RootAccess::Write),
            (cb.clone(), RootAccess::Read),
            (dir.path().join("unknown"), RootAccess::Write),
        ],
    );
    // Asking for more than the parent holds never escalates.
    assert_eq!(roots_allow(&child, &ca.join("x"), true), Some(false));
    assert_eq!(roots_allow(&child, &cb.join("x"), true), Some(false));
    assert_eq!(roots_allow(&child, &cb.join("x"), false), Some(true));
    assert_eq!(session_roots(&child).len(), 2);
    assert_eq!(roots_allow(&other, &ca, false), None);
    let grandchild = sid("grandchild");
    inherit(&child, &grandchild, &[(cb.clone(), RootAccess::Write)]);
    assert_eq!(roots_allow(&grandchild, &ca, false), Some(false));
    assert_eq!(roots_allow(&grandchild, &cb, true), Some(false));
    // An empty subset narrows to the working dir; it never lifts the restriction.
    let empty = sid("empty");
    inherit(&parent, &empty, &[]);
    assert_eq!(roots_allow(&empty, &ca, false), Some(false));
    // Provider-owned tools cannot honour roots, so such providers are refused.
    let ensure = super::super::ensure_provider_execution_supported;
    assert!(ensure(&empty, true, true).is_err());
    assert!(ensure(&other, true, true).is_ok());
    for s in [parent, child, grandchild, empty] {
        clear_roots(&s);
    }
}
