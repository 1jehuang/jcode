use super::*;

pub(super) fn repository() -> (tempfile::TempDir, tempfile::TempDir, RepoManifest) {
    let root = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--quiet"]).unwrap();
    git(root.path(), &["config", "user.name", "Cloud Test"]).unwrap();
    git(
        root.path(),
        &["config", "user.email", "cloud@example.invalid"],
    )
    .unwrap();
    std::fs::write(root.path().join("file.txt"), "original\n").unwrap();
    git(root.path(), &["add", "."]).unwrap();
    git(root.path(), &["commit", "--quiet", "-m", "initial"]).unwrap();
    let repo = snapshot_repo(root.path(), "earlier-session", stage.path())
        .unwrap()
        .unwrap();
    git(
        root.path(),
        &[
            "update-ref",
            "refs/jcode-cloud/earlier-session/base",
            &repo.snapshot,
        ],
    )
    .unwrap();
    (root, stage, repo)
}

#[test]
fn snapshot_index_copy_errors_are_reported_without_mutating_real_index() {
    let (root, _stage, _) = repository();
    let scratch = tempfile::tempdir().unwrap();
    let index_path = root.path().join(".git/index");
    let original_index = std::fs::read(&index_path).unwrap();
    for name in ["snapshot.index", "ours.index"] {
        std::fs::create_dir(scratch.path().join(name)).unwrap();
    }
    let error = prepare_repo_snapshot(root.path(), "copy-error", scratch.path()).unwrap_err();
    assert!(format!("{error:#}").contains("failed to copy Git index"));
    let error = snapshot_worktree_tree(root.path(), scratch.path()).unwrap_err();
    assert!(format!("{error:#}").contains("failed to copy Git index"));
    assert_eq!(std::fs::read(index_path).unwrap(), original_index);
}

#[test]
fn snapshot_rebuilds_a_missing_git_index_without_creating_the_real_index() {
    let (root, _stage, _) = repository();
    let scratch = tempfile::tempdir().unwrap();
    let index_path = root.path().join(".git/index");
    std::fs::remove_file(&index_path).unwrap();
    let tree = snapshot_worktree_tree(root.path(), scratch.path()).unwrap();
    assert_eq!(
        tree,
        git(root.path(), &["rev-parse", "HEAD^{tree}"]).unwrap()
    );
    assert!(!index_path.exists());
}

#[test]
fn cloud_unreturned_work_is_rescued_and_move_proceeds() {
    let (root, _earlier_stage, _) = repository();
    let stage = tempfile::tempdir().unwrap();
    let repo = snapshot_repo(root.path(), "new-session", stage.path())
        .unwrap()
        .unwrap();
    std::fs::write(root.path().join("file.txt"), "valuable cloud work\n").unwrap();
    std::fs::write(root.path().join("untracked.txt"), "also valuable\n").unwrap();
    restore_repo(
        &repo,
        &stage.path().join("repo.bundle"),
        &stage.path().join("ignored.tar"),
        "new-session",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file.txt")).unwrap(),
        "original\n"
    );
    let rescued = git(
        root.path(),
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/jcode-cloud/rescued",
        ],
    )
    .unwrap();
    let rescued = rescued.lines().next().expect("rescue ref");
    assert!(rescued.ends_with("-new-session"), "{rescued}");
    assert_eq!(
        git(root.path(), &["show", &format!("{rescued}:file.txt")]).unwrap(),
        "valuable cloud work"
    );
    assert_eq!(
        git(root.path(), &["show", &format!("{rescued}:untracked.txt")]).unwrap(),
        "also valuable"
    );
}

#[test]
fn cloud_restore_keeps_a_folder_that_is_not_a_checkout() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let (_root, stage, mut repo) = repository();
    let parent = tempfile::tempdir().unwrap();
    let dest = parent.path().join("project");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("file.txt"), "only copy\n").unwrap();
    repo.root = dest.to_string_lossy().into_owned();
    // The second run finds the restored checkout and must not set it aside.
    for _ in 0..2 {
        restore_repo(
            &repo,
            &stage.path().join("repo.bundle"),
            &stage.path().join("missing.tar"),
            "earlier-session",
        )
        .unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(dest.join("file.txt")).unwrap(),
        "original\n"
    );
    let saved: Vec<_> = std::fs::read_dir(parent.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| *path != dest)
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(
        std::fs::read_to_string(saved[0].join("file.txt")).unwrap(),
        "only copy\n"
    );
}

#[test]
fn cloud_restore_refuses_a_folder_that_holds_a_live_session() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let (_root, stage, mut repo) = repository();
    let parent = tempfile::tempdir().unwrap();
    let dest = parent.path().join("project");
    let nested = dest.join(".worktrees/feature");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "--quiet"]).unwrap();
    std::fs::write(nested.join("file.txt"), "cloud work\n").unwrap();
    storage::write_session_lease(&storage::SessionLease {
        session_id: "live-session".into(),
        epoch: 1,
        away_host: None,
        repo_root: Some(nested.to_string_lossy().into_owned()),
        last_sync_snapshot: None,
        last_sync_head: None,
        updated_at: String::new(),
    })
    .unwrap();
    repo.root = dest.to_string_lossy().into_owned();
    let result = restore_repo(
        &repo,
        &stage.path().join("repo.bundle"),
        &stage.path().join("missing.tar"),
        "earlier-session",
    );
    let error = format!("{:#}", result.expect_err("a live session owns the folder"));
    assert!(error.contains("live-session"), "{error}");
    assert_eq!(
        std::fs::read_to_string(nested.join("file.txt")).unwrap(),
        "cloud work\n"
    );
    assert!(!dest.join(".git").exists());
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
}

#[test]
fn cloud_restore_accepts_unchanged_snapshot_on_retry() {
    let (root, stage, _) = repository();
    std::fs::write(root.path().join("file.txt"), "local uncommitted work\n").unwrap();
    let repo = snapshot_repo(root.path(), "retry-session", stage.path())
        .unwrap()
        .unwrap();
    let restored = restore_repo(
        &repo,
        &stage.path().join("repo.bundle"),
        &stage.path().join("ignored.tar"),
        "retry-session",
    )
    .unwrap();
    assert_eq!(restored, repo.snapshot);
    assert_eq!(
        std::fs::read_to_string(root.path().join("file.txt")).unwrap(),
        "local uncommitted work\n"
    );
}

#[test]
fn cloud_restore_accepts_incremental_bundle_without_branch_advertisement() {
    let (root, stage, mut repo) = repository();
    let dest = tempfile::tempdir().unwrap();
    git(
        root.path(),
        &[
            "clone",
            "--quiet",
            "--no-local",
            repo.root.as_str(),
            dest.path().to_str().unwrap(),
        ],
    )
    .unwrap();
    let bundle = stage.path().join("incremental.bundle");
    let snapshot_ref = "refs/jcode-cloud/earlier-session/outgoing";
    git(
        root.path(),
        &[
            "bundle",
            "create",
            bundle.to_str().unwrap(),
            snapshot_ref,
            &format!("^{}", repo.head),
        ],
    )
    .unwrap();
    let heads = git(
        root.path(),
        &["bundle", "list-heads", bundle.to_str().unwrap()],
    )
    .unwrap();
    assert!(!heads.contains("refs/heads/"), "{heads}");
    repo.root = dest.path().to_string_lossy().into_owned();
    assert_eq!(
        restore_repo(
            &repo,
            &bundle,
            &stage.path().join("missing.tar"),
            "earlier-session"
        )
        .unwrap(),
        repo.snapshot
    );
    assert_eq!(git(dest.path(), &["rev-parse", "HEAD"]).unwrap(), repo.head);
    assert_eq!(git(dest.path(), &["status", "--porcelain"]).unwrap(), "");
}

#[test]
fn cloud_restore_rejects_missing_bundle_prerequisite_before_checkout_changes() {
    let (root, stage, mut repo) = repository();
    let dest = tempfile::tempdir().unwrap();
    git(dest.path(), &["init", "--quiet"]).unwrap();
    let bundle = stage.path().join("incremental.bundle");
    git(
        root.path(),
        &[
            "bundle",
            "create",
            bundle.to_str().unwrap(),
            "refs/jcode-cloud/earlier-session/outgoing",
            &format!("^{}", repo.head),
        ],
    )
    .unwrap();
    repo.root = dest.path().to_string_lossy().into_owned();
    assert!(
        restore_repo(
            &repo,
            &bundle,
            &stage.path().join("missing.tar"),
            "earlier-session"
        )
        .is_err()
    );
    assert!(git(dest.path(), &["rev-parse", "--verify", "HEAD"]).is_err());
    assert_eq!(
        git(dest.path(), &["for-each-ref", "--format=%(refname)"]).unwrap(),
        ""
    );
    assert!(!dest.path().join("file.txt").exists());
}

#[test]
fn returned_session_state_does_not_block_a_new_session() {
    let (root, _stage, _repo) = repository();
    let incoming = tempfile::tempdir().unwrap();
    let repo = snapshot_repo(root.path(), "new-session", incoming.path())
        .unwrap()
        .unwrap();
    let stage = incoming;
    // The earlier session edited files on the cloud and was then returned:
    // export recorded exactly this working state as its outgoing snapshot.
    std::fs::write(root.path().join("file.txt"), "returned cloud work\n").unwrap();
    std::fs::write(root.path().join("untracked.txt"), "also returned\n").unwrap();
    let returned = tempfile::tempdir().unwrap();
    snapshot_repo(root.path(), "earlier-session", returned.path())
        .unwrap()
        .unwrap();
    restore_repo(
        &repo,
        &stage.path().join("repo.bundle"),
        &stage.path().join("ignored.tar"),
        "new-session",
    )
    .expect("state already returned by another session must not block a new move");
    assert_eq!(
        std::fs::read_to_string(root.path().join("file.txt")).unwrap(),
        "original\n"
    );
}
