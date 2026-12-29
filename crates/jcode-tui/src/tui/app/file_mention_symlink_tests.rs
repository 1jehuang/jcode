use std::path::PathBuf;

use super::*;

/// A symlinked directory must not leak its children into the lazy ignored-dir
/// scan: typing `@link/` offers nothing from the link target (greptile J9Bqr).
#[cfg(unix)]
#[test]
fn lazy_scan_rejects_symlinked_directory_components() {
    use super::cache::ensure_ignored_dir_scanned;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    std::fs::create_dir_all(cwd.join("docs")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "private").unwrap();
    std::os::unix::fs::symlink(outside.path(), cwd.join("docs/private")).unwrap();

    let mut index = PathIndex::empty(cwd.to_path_buf());
    index.built = true;
    ensure_ignored_dir_scanned("docs/private/", &mut index);
    assert!(
        index.lazy_entries.is_empty(),
        "no child of a symlinked directory may enter the lazy layer"
    );
    assert!(
        index
            .scanned_ignored_dirs
            .contains(&std::sync::Arc::from("docs/private")),
        "the symlinked dir must be marked scanned, not rescanned per keystroke"
    );

    // A real directory still scans normally.
    std::fs::create_dir_all(cwd.join("docs/real")).unwrap();
    std::fs::write(cwd.join("docs/real/note.txt"), "n").unwrap();
    ensure_ignored_dir_scanned("docs/real/", &mut index);
    assert!(
        index
            .lazy_entries
            .iter()
            .any(|e| e.path.as_ref() == "docs/real/note.txt")
    );
}

/// A chip whose path traverses a symlinked directory must be skipped at send
/// time: the final file is regular inside the target, but reading it pulls
/// workspace-external content into the prompt (greptile J9Bqr).
#[cfg(unix)]
#[test]
fn build_prompt_with_files_skips_paths_through_symlinked_parents() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    std::fs::create_dir_all(cwd.join("docs")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "private").unwrap();
    std::os::unix::fs::symlink(outside.path(), cwd.join("docs/private")).unwrap();

    let prompt = build_prompt_with_files("Q", &[PathBuf::from("docs/private/secret.txt")], cwd);

    assert!(prompt.contains("[skipped: not a regular file docs/private/secret.txt]"));
    assert!(!prompt.contains("private content"));
    assert!(!prompt.contains("--- docs/private/secret.txt ---\nprivate"));
}
