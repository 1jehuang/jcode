//! Budgeted, mtime-prioritized filesystem walks for session discovery.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Upper bound on entries collected per directory before the visit budget is
/// spent. A directory with tens of thousands of records would otherwise be
/// fully read, statted, and sorted before the first budget check, defeating
/// the walk's purpose; the cap trades strict newest-first order inside one
/// oversized directory for bounded memory and traversal cost.
const MAX_ENTRIES_PER_DIR: usize = 1000;

pub(super) fn collect_files_recursive(root: &Path, extension: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, extension, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case(extension))
                .unwrap_or(false)
            {
                out.push(path);
            }
        }
    }

    let mut files = Vec::new();
    walk(root, extension, &mut files);
    files.sort_by(|a, b| {
        let a_time = std::fs::metadata(a).and_then(|meta| meta.modified()).ok();
        let b_time = std::fs::metadata(b).and_then(|meta| meta.modified()).ok();
        b_time.cmp(&a_time).then_with(|| b.cmp(a))
    });
    files
}

pub(super) fn collect_recent_files_recursive(
    root: &Path,
    extension: &str,
    limit: usize,
) -> Vec<PathBuf> {
    let (files, truncated) = collect_recent_files_with_truncation(root, extension, limit);
    if truncated {
        crate::logging::warn(&format!(
            "session scan hit its visit budget before exhausting {} (extension {extension}); \
             newest-first results may be incomplete",
            root.display()
        ));
    }
    files
}

pub(super) fn collect_recent_files_with_truncation(
    root: &Path,
    extension: &str,
    limit: usize,
) -> (Vec<PathBuf>, bool) {
    // Walk budget: without a traversal ceiling the walk stats every record
    // in a session directory (readdir + metadata for tens of thousands of
    // files before the first result comes back). read_dir order is
    // arbitrary, so each directory's entries are ordered newest-first
    // (files and subdirectories interleaved by mtime) before the budget is
    // spent: the cut always falls on the oldest entries of every directory
    // the walk reaches, and newer subdirectories are descended into first.
    // This is not a global newest-first guarantee once the budget cuts the
    // walk short, so truncation is reported back to the caller instead of
    // being presented as a complete newest-first result.
    const VISIT_BUDGET: usize = 500;

    fn mtime_key(path: &Path) -> u64 {
        path.metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            // Milliseconds, not seconds: same-second edits must not tie and
            // fall back to path-byte ordering.
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Bounded max-heap of size `limit` over the newest paths. (4837096711)
    type Newest = BinaryHeap<Reverse<(u64, PathBuf)>>;
    fn is_match(p: &Path, ext: &str) -> bool {
        matches!(p.extension().and_then(OsStr::to_str), Some(e) if e.eq_ignore_ascii_case(ext))
    }
    /// Returns true when the budget cut the walk short anywhere.
    fn walk(dir: &Path, ext: &str, budget: &mut usize, out: &mut Newest, limit: usize) -> bool {
        // read_dir is arbitrary; without a cap, a huge directory would be
        // fully collected, statted, and sorted before the budget is spent,
        // so a bad actor (or a busy tool writing tens of thousands of
        // records) bypasses the walk budget. Stopping collection early
        // bounds memory and work the same way the visit budget bounds the
        // traversal; newest-first order inside the directory is then partial,
        // which the reported truncation already covers.
        let mut truncated = false;
        let mut entries: Vec<(u64, PathBuf, bool)> = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entries.len() >= MAX_ENTRIES_PER_DIR {
                truncated = true;
                break;
            }
            let path = entry.path();
            // file_type() reads the dirent's d_type where the platform
            // provides it; fall back to a stat only when it does not.
            // A d_type can also report a symlink without following it, and
            // linked project directories are legitimate history locations
            // (the previous walk followed them), so links get one stat to
            // resolve their target instead of silently vanishing from the
            // walk. Plain files and real directories never pay that stat.
            let file_type = entry.file_type();
            let is_dir = match file_type {
                Ok(ft) if ft.is_dir() => true,
                Ok(ft) if ft.is_symlink() => path.is_dir(),
                Ok(_) => false,
                Err(_) => path.is_dir(),
            };
            entries.push((mtime_key(&path), path, is_dir));
        }
        // Newest first, path bytes as the tiebreaker: the budget is spent on
        // the newest entries of this directory, and newer subdirectories
        // recurse before older ones.
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (mtime, path, is_dir) in entries {
            if *budget == 0 {
                return true;
            }
            *budget -= 1;
            if is_dir {
                truncated |= walk(&path, ext, budget, out, limit);
            } else if is_match(&path, ext) {
                // Push then trim: popping drops the oldest entry, keeping
                // the newest `limit` paths. (4837096711)
                out.push(Reverse((mtime, path)));
                if out.len() > limit {
                    out.pop();
                }
            }
        }
        truncated
    }
    if limit == 0 {
        return (Vec::new(), false);
    }
    let mut entries = Newest::new();
    // Fixed ceiling: the budget guards the walk cost, so it must not grow
    // with the result limit. It only needs to cover `limit` matches.
    let mut budget = VISIT_BUDGET.max(limit);
    let truncated = walk(root, extension, &mut budget, &mut entries, limit);
    // into_sorted_vec() already yields newest-first here; keep that order for
    // first-wins consumers like scan_opencode_model_provider. (4838153818)
    let sorted = entries.into_sorted_vec();
    (
        sorted.into_iter().map(|Reverse((_, p))| p).collect(),
        truncated,
    )
}
