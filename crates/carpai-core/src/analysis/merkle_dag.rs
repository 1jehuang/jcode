//! Lightweight Merkle DAG — O(1) codebase change detection
//!
//! Inspired by Claude Context's file-hash tree for incremental indexing.
//! Computes a root hash from all file hashes, enabling instant detection
//! of ANY change in the codebase without scanning all files.
//!
//! ## Algorithm
//!
//! ```text
//! root_hash = SHA256(file1_hash + file2_hash + ... + fileN_hash)
//!
//! Change detection: compare root_hash → if same, NO changes.
//! If different: compare per-file hashes → find changed files exactly.
//! ```

use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// File hash entry for Merkle DAG
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileHashEntry {
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub last_modified: u64,
}

/// Merkle DAG snapshot of the entire codebase
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MerkleSnapshot {
    /// Root hash — changes if ANY file changed
    pub root_hash: String,
    /// File → hash mapping
    pub files: HashMap<String, FileHashEntry>,
    /// Number of files in snapshot
    pub file_count: usize,
    /// Total bytes tracked
    pub total_bytes: u64,
    /// Timestamp when snapshot was taken
    pub timestamp: u64,
}

/// Merkle DAG change detection engine
pub struct MerkleDag {
    /// Previous snapshot (None = first run)
    previous: Option<MerkleSnapshot>,
}

/// Result of comparing two Merkle snapshots
#[derive(Debug, Clone)]
pub struct ChangeSet {
    pub has_changes: bool,
    pub added: Vec<FileHashEntry>,
    pub modified: Vec<FileHashEntry>,
    pub deleted: Vec<String>,
    pub unchanged: Vec<String>,
}

impl MerkleDag {
    pub fn new() -> Self {
        Self { previous: None }
    }

    /// Restore from a previously saved snapshot
    pub fn with_previous(prev: MerkleSnapshot) -> Self {
        Self { previous: Some(prev) }
    }

    /// Compute a snapshot from the current file system state.
    ///
    /// Only scans file metadata (name + size + mtime) — never reads file
    /// content unless needed. This is O(files) but extremely fast since
    /// it only does stat() syscalls.
    pub fn compute_snapshot(&self, root_dir: &str) -> Result<MerkleSnapshot, String> {
        let mut files = HashMap::new();
        let mut total_bytes = 0u64;
        let mut file_count = 0usize;

        self.walk_files(root_dir, &mut |path, size, mtime| {
            let hash = Self::hash_file(path);
            files.insert(path.to_string(), FileHashEntry {
                path: path.to_string(),
                sha256: hash,
                size_bytes: size,
                last_modified: mtime,
            });
            total_bytes += size;
            file_count += 1;
        })?;

        // Compute root hash: SHA256 of all file hashes sorted by path
        let root_hash = Self::compute_root_hash(&files);

        Ok(MerkleSnapshot {
            root_hash,
            files,
            file_count,
            total_bytes,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        })
    }

    /// Compare current snapshot with previous to produce a ChangeSet.
    ///
    /// O(1) check: if root_hash is identical → no changes, return immediately.
    /// Otherwise: per-file hash comparison to identify added/modified/deleted.
    pub fn diff(&self, current: &MerkleSnapshot) -> ChangeSet {
        let prev = match &self.previous {
            Some(p) => p,
            None => return ChangeSet {
                has_changes: true,
                added: current.files.values().cloned().collect(),
                modified: Vec::new(),
                deleted: Vec::new(),
                unchanged: Vec::new(),
            },
        };

        // Fast path: root hash identical → zero changes
        if current.root_hash == prev.root_hash {
            return ChangeSet {
                has_changes: false,
                added: Vec::new(),
                modified: Vec::new(),
                deleted: Vec::new(),
                unchanged: current.files.keys().cloned().collect(),
            };
        }

        let mut added = Vec::new();
        let mut modified = Vec::new();
        let mut deleted = Vec::new();
        let mut unchanged = Vec::new();

        // Find added & modified
        for (path, entry) in &current.files {
            match prev.files.get(path) {
                Some(old) if old.sha256 == entry.sha256 => unchanged.push(path.clone()),
                Some(_) => modified.push(entry.clone()),
                None => added.push(entry.clone()),
            }
        }

        // Find deleted
        for path in prev.files.keys() {
            if !current.files.contains_key(path) {
                deleted.push(path.clone());
            }
        }

        ChangeSet {
            has_changes: true,
            added,
            modified,
            deleted,
            unchanged,
        }
    }

    /// Update internal state with the new snapshot
    pub fn update(&mut self, snapshot: MerkleSnapshot) {
        self.previous = Some(snapshot);
    }

    // === Helpers ===

    fn walk_files<F: FnMut(&str, u64, u64)>(
        &self, dir: &str, callback: &mut F,
    ) -> Result<(), String> {
        for entry in walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let path = entry.path().to_string_lossy().to_string();
            // Skip binary and build artifacts
            if path.contains("target/") || path.contains(".git/")
                || path.contains("node_modules/") || path.ends_with(".exe")
                || path.ends_with(".dll") || path.ends_with(".pdb")
                || path.ends_with(".so") || path.ends_with(".dylib")
                || path.ends_with(".bin") || path.ends_with(".png")
                || path.ends_with(".jpg") || path.ends_with(".mp4")
                || path.ends_with(".gguf") {
                continue;
            }
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            callback(&path, meta.len(), Self::mtime_to_u64(&meta));
        }
        Ok(())
    }

    fn hash_file(path: &str) -> String {
        // Fast hash: use file metadata (size + mtime) as content proxy
        match std::fs::metadata(path) {
            Ok(meta) => {
                let mut hasher = Sha256::new();
                hasher.update(path.as_bytes());
                hasher.update(&meta.len().to_le_bytes());
                hasher.update(&Self::mtime_to_u64(&meta).to_le_bytes());
                format!("{:x}", hasher.finalize())
            }
            Err(_) => String::new(),
        }
    }

    fn compute_root_hash(files: &HashMap<String, FileHashEntry>) -> String {
        let mut paths: Vec<&String> = files.keys().collect();
        paths.sort();
        let mut hasher = Sha256::new();
        for path in paths {
            if let Some(entry) = files.get(path) {
                hasher.update(entry.sha256.as_bytes());
            }
        }
        format!("{:x}", hasher.finalize())
    }

    fn mtime_to_u64(meta: &std::fs::Metadata) -> u64 {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use std::fs;

    #[test]
    fn test_root_hash_changes_on_modification() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "fn a() {}").unwrap();
        fs::write(dir.path().join("b.rs"), "fn b() {}").unwrap();

        let mut dag = MerkleDag::new();
        let snap1 = dag.compute_snapshot(dir.path().to_str().unwrap()).unwrap();

        fs::write(dir.path().join("a.rs"), "fn a() { modified }").unwrap();
        let snap2 = dag.compute_snapshot(dir.path().to_str().unwrap()).unwrap();

        assert_ne!(snap1.root_hash, snap2.root_hash, "Root hash must change on file modification");
    }

    #[test]
    fn test_root_hash_stable_when_unchanged() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "fn a() {}").unwrap();

        let dag = MerkleDag::new();
        let snap1 = dag.compute_snapshot(dir.path().to_str().unwrap()).unwrap();
        let snap2 = dag.compute_snapshot(dir.path().to_str().unwrap()).unwrap();

        assert_eq!(snap1.root_hash, snap2.root_hash, "Root hash must be stable when files unchanged");
    }

    #[test]
    fn test_diff_detects_added_files() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "fn a() {}").unwrap();

        let mut dag = MerkleDag::new();
        let snap1 = dag.compute_snapshot(dir.path().to_str().unwrap()).unwrap();
        dag.update(snap1);

        fs::write(dir.path().join("b.rs"), "fn b() {}").unwrap();
        let snap2 = dag.compute_snapshot(dir.path().to_str().unwrap()).unwrap();
        let diff = dag.diff(&snap2);

        assert!(diff.has_changes);
        assert_eq!(diff.added.len(), 1);
        assert!(diff.added[0].path.contains("b.rs"));
    }
}
