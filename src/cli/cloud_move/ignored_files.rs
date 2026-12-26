//! Keep an ignored file of the host, such as `.env`, before a move replaces it.
use super::{RepoManifest, git, now_secs, untar};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// No rescue ref holds an ignored file. Keep a differing copy inside the Git
/// directory, where a secret cannot be committed by accident.
pub(super) fn save_replaced(
    repo: &RepoManifest,
    root: &Path,
    ignored_tar: &Path,
    session_id: &str,
) -> Result<()> {
    let incoming = tempfile::tempdir()?;
    untar(ignored_tar, incoming.path())?;
    for name in &repo.ignored_files {
        let current = root.join(name);
        if !current.is_file() {
            continue;
        }
        let old = std::fs::read(&current)
            .with_context(|| format!("read {} before replacing it", current.display()))?;
        // A link that leads nowhere in the temporary folder counts as different.
        if std::fs::read(incoming.path().join(name)).is_ok_and(|new| new == old) {
            continue;
        }
        let saved = PathBuf::from(git(root, &["rev-parse", "--absolute-git-dir"])?)
            .join("jcode-cloud-saved")
            .join(format!("{}-{session_id}", now_secs()));
        std::fs::create_dir_all(&saved)?;
        std::fs::copy(&current, saved.join(name))
            .with_context(|| format!("save {} before replacing it", current.display()))?;
        eprintln!(
            "[cloud receive] kept the previous {name} in {}",
            saved.display()
        );
    }
    Ok(())
}
