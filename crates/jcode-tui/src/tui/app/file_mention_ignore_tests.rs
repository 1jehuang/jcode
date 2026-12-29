use super::*;

/// A folder chip must honor nested .gitignore rules, not only the
/// workspace-root one: `config/.gitignore` excluding `secrets.env` must keep
/// that file's contents out of the attachment (greptile "folder attachments
/// expose ignored secrets").
#[test]
fn folder_attachment_excludes_files_ignored_by_nested_gitignore() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    std::fs::create_dir_all(cwd.join("config")).unwrap();
    std::fs::write(cwd.join("config/.gitignore"), "secrets.env\n").unwrap();
    std::fs::write(cwd.join("config/secrets.env"), "hunter2").unwrap();
    std::fs::write(cwd.join("config/keep.txt"), "kept").unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("config")], cwd);

    assert!(
        !prompt.contains("hunter2"),
        "a nested gitignore exclusion must stay out of the folder attachment"
    );
    assert!(
        prompt.contains("--- config/keep.txt ---"),
        "non-ignored files in the folder must still attach: {prompt}"
    );

    // Root-level rules keep working through the same path.
    std::fs::write(cwd.join(".gitignore"), "*.log\n").unwrap();
    std::fs::write(cwd.join("config/app.log"), "LOGDATA").unwrap();
    let prompt = build_prompt_with_files("Q", &[PathBuf::from("config")], cwd);
    assert!(
        !prompt.contains("LOGDATA"),
        "root .gitignore rules must still apply to folder attachments"
    );
}

/// A nested `.gitignore` ignoring a whole directory (`build/`) must prune
/// the descent: dir-only patterns only match when the path is treated as a
/// directory, so the descend-time check has to pass `is_dir=true` (greptile
/// "folder attachments expose ignored secrets").
#[test]
fn folder_attachment_excludes_directories_ignored_by_nested_gitignore() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    std::fs::create_dir_all(cwd.join("config/build")).unwrap();
    std::fs::write(cwd.join("config/.gitignore"), "build/\n").unwrap();
    std::fs::write(cwd.join("config/build/artifact.txt"), "BUILDARTIFACT").unwrap();
    std::fs::write(cwd.join("config/keep.txt"), "kept").unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("config")], cwd);

    assert!(
        !prompt.contains("BUILDARTIFACT"),
        "files inside a dir-only gitignore exclusion must stay out of the attachment"
    );
    assert!(
        prompt.contains("--- config/keep.txt ---"),
        "non-ignored files must still attach: {prompt}"
    );
}

/// A gitignore rule inherited from a directory above the workspace root must
/// keep a folder chip's contents out: both index paths (`git ls-files
/// --exclude-standard`, the `ignore` walker) honor parent rules, so an
/// attachment that ignored them would re-send files the index excludes
/// (greptile "folder attachments expose ignored secrets").
#[test]
fn folder_attachment_excludes_files_ignored_by_parent_gitignore() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let cwd = repo.join("workspace");
    std::fs::create_dir_all(cwd.join("config")).unwrap();
    // Rule in the parent dir of the workspace root. Gitignore patterns are
    // relative to the file's directory, so this excludes
    // repo/workspace/config/keys.env.
    std::fs::write(repo.join(".gitignore"), "workspace/config/keys.env\n").unwrap();
    std::fs::write(cwd.join("config/keys.env"), "PARENTSECRET").unwrap();
    std::fs::write(cwd.join("config/keep.txt"), "kept").unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("config")], &cwd);

    assert!(
        !prompt.contains("PARENTSECRET"),
        "a parent-dir gitignore rule must keep the file out of the attachment"
    );
    assert!(
        prompt.contains("--- config/keep.txt ---"),
        "non-ignored files must still attach: {prompt}"
    );
}

/// A negation in the nearest gitignore wins over an exclusion in a farther
/// one, like git itself: repo-root `*.txt` with a workspace `!keep.txt` must
/// keep `docs/keep.txt` in the attachment (greptile "kept files disappear").
#[test]
fn folder_attachment_keeps_files_whitelisted_by_nearest_gitignore() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let cwd = repo.join("workspace");
    std::fs::create_dir_all(cwd.join("docs")).unwrap();
    std::fs::write(repo.join(".gitignore"), "*.txt\n").unwrap();
    std::fs::write(cwd.join(".gitignore"), "!keep.txt\n").unwrap();
    std::fs::write(cwd.join("docs/keep.txt"), "KEPTCONTENT").unwrap();
    std::fs::write(cwd.join("docs/drop.txt"), "DROPPED").unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("docs")], &cwd);

    assert!(
        prompt.contains("--- docs/keep.txt ---"),
        "the workspace-level negation must keep the file attached: {prompt}"
    );
    assert!(
        !prompt.contains("DROPPED"),
        "the repo-level exclusion must still drop non-whitelisted .txt files"
    );
}

/// When the workspace is itself a repository root, gitignore files above it
/// do not apply: git never reads rules from outside the repository, so an
/// unrelated parent `.gitignore` must not remove files from the attachment
/// (greptile "outside rules remove attachments").
#[test]
fn folder_attachment_ignores_outside_rules_above_repo_root() {
    let temp = tempfile::tempdir().unwrap();
    let outer = temp.path();
    let cwd = outer.join("repo");
    std::fs::create_dir_all(cwd.join("docs")).unwrap();
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    std::fs::write(outer.join(".gitignore"), "repo/docs/keep.txt\n").unwrap();
    std::fs::write(cwd.join("docs/keep.txt"), "KEPTCONTENT").unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("docs")], &cwd);

    assert!(
        prompt.contains("--- docs/keep.txt ---"),
        "rules outside the workspace's repository must not drop files git includes: {prompt}"
    );
}

/// A linked worktree's `.git` is a file, not a directory; it must cap the
/// parent-rule walk the same way (greptile "outside rules remove attachments").
#[test]
fn folder_attachment_ignores_outside_rules_above_linked_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let outer = temp.path();
    let cwd = outer.join("worktree");
    std::fs::create_dir_all(cwd.join("docs")).unwrap();
    std::fs::write(cwd.join(".git"), "gitdir: /nowhere/main/.git\n").unwrap();
    std::fs::write(outer.join(".gitignore"), "worktree/docs/keep.txt\n").unwrap();
    std::fs::write(cwd.join("docs/keep.txt"), "KEPTCONTENT").unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("docs")], &cwd);

    assert!(
        prompt.contains("--- docs/keep.txt ---"),
        "the .git file form must end the parent-rule walk: {prompt}"
    );
}
