//! Layer 1: Local implementation of VirtualFileSystem trait
//!
//! Direct filesystem operations via tokio::fs with path sandboxing.
//! All operations are scoped to a configurable workspace root to prevent
//! path traversal.

use async_trait::async_trait;
use carpai_internal::*;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::pin::Pin;

/// Layer 1: Local filesystem implementation with workspace root sandboxing
pub struct LocalFileSystem {
    working_dir: PathBuf,
    vfs_root: Option<PathBuf>,
}

impl LocalFileSystem {
    pub fn new(working_dir: &Path, vfs_root: Option<&Path>) -> Self {
        Self {
            working_dir: working_dir.to_path_buf(),
            vfs_root: vfs_root.map(|p| p.to_path_buf()),
        }
    }

    fn resolve_path(&self, path: &Path) -> Result<PathBuf, FsError> {
        let root = self.vfs_root.as_ref().unwrap_or(&self.working_dir);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let canonical = resolved.canonicalize().map_err(|_| {
            FsError::NotFound(resolved.to_string_lossy().to_string())
        })?;
        let root_canonical = root.canonicalize().map_err(|_| {
            FsError::NotFound(root.to_string_lossy().to_string())
        })?;
        if !canonical.starts_with(&root_canonical) {
            return Err(FsError::PathEscape {
                path: canonical.to_string_lossy().to_string(),
                root: root_canonical.to_string_lossy().to_string(),
            });
        }
        Ok(canonical)
    }

    fn compute_hash(&self, content: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(content);
        format!("{:x}", hasher.finalize())
    }

    fn entry_to_file_entry(&self, entry: &walkdir::DirEntry, meta: &std::fs::Metadata) -> FileEntry {
        let path = entry.path().to_path_buf();
        FileEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path: path.clone(),
            meta: FileMeta {
                path: path.clone(),
                size: meta.len(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                modified_at: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                created_at: meta.created().ok(),
                extension: path.extension().map(|e| e.to_string_lossy().to_string()),
                content_hash: None,
            },
        }
    }
}

#[async_trait]
impl VirtualFileSystem for LocalFileSystem {
    async fn read_file(&self, path: &Path) -> Result<String, FsError> {
        let abs = self.resolve_path(path)?;
        tokio::fs::read_to_string(&abs).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound(abs.to_string_lossy().to_string())
            } else {
                FsError::Io(e)
            }
        })
    }

    async fn read_file_bytes(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        let abs = self.resolve_path(path)?;
        tokio::fs::read(&abs).await.map_err(FsError::Io)
    }

    async fn write_file(&self, path: &Path, content: &str) -> Result<FileWriteResult, FsError> {
        let abs = self.resolve_path(path)?;
        let exists = abs.exists();
        if let Some(parent) = abs.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(FsError::Io)?;
        }
        tokio::fs::write(&abs, content).await.map_err(FsError::Io)?;
        Ok(FileWriteResult {
            bytes_written: content.len() as u64,
            created: !exists,
            audit_id: None,
            previous_hash: None,
            new_hash: self.compute_hash(content.as_bytes()),
        })
    }

    async fn write_file_bytes(&self, path: &Path, data: &[u8]) -> Result<FileWriteResult, FsError> {
        let abs = self.resolve_path(path)?;
        let exists = abs.exists();
        if let Some(parent) = abs.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(FsError::Io)?;
        }
        tokio::fs::write(&abs, data).await.map_err(FsError::Io)?;
        Ok(FileWriteResult {
            bytes_written: data.len() as u64,
            created: !exists,
            audit_id: None,
            previous_hash: None,
            new_hash: self.compute_hash(data),
        })
    }

    async fn delete_file(&self, path: &Path) -> Result<(), FsError> {
        let abs = self.resolve_path(path)?;
        tokio::fs::remove_file(&abs).await.map_err(FsError::Io)
    }

    async fn exists(&self, path: &Path) -> Result<bool, FsError> {
        let abs = self.resolve_path(path)?;
        Ok(abs.exists())
    }

    async fn metadata(&self, path: &Path) -> Result<FileMeta, FsError> {
        let abs = self.resolve_path(path)?;
        let meta = tokio::fs::metadata(&abs).await.map_err(FsError::Io)?;
        Ok(FileMeta {
            path: abs.clone(),
            size: meta.len(),
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            modified_at: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
            created_at: meta.created().ok(),
            extension: abs.extension().map(|e| e.to_string_lossy().to_string()),
            content_hash: None,
        })
    }

    async fn list_dir(&self, path: &Path, recursive: bool) -> Result<Vec<FileEntry>, FsError> {
        let abs = self.resolve_path(path)?;
        let mut entries = Vec::new();

        if recursive {
            let walker = walkdir::WalkDir::new(&abs).follow_links(false);
            for entry in walker.into_iter().filter_map(|e| e.ok()) {
                if let Ok(meta) = entry.metadata() {
                    entries.push(self.entry_to_file_entry(&entry, &meta));
                }
            }
        } else {
            let mut reader = tokio::fs::read_dir(&abs).await.map_err(FsError::Io)?;
            while let Some(entry) = reader.next_entry().await.map_err(FsError::Io)? {
                let meta = entry.metadata().await.map_err(FsError::Io)?;
                entries.push(FileEntry {
                    name: entry.file_name().to_string_lossy().to_string(),
                    path: entry.path(),
                    meta: FileMeta {
                        path: entry.path(),
                        size: meta.len(),
                        is_dir: meta.is_dir(),
                        is_symlink: meta.file_type().is_symlink(),
                        modified_at: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                        created_at: meta.created().ok(),
                        extension: entry.path().extension().map(|e| e.to_string_lossy().to_string()),
                        content_hash: None,
                    },
                });
            }
        }
        Ok(entries)
    }

    async fn create_dir(&self, path: &Path) -> Result<(), FsError> {
        let abs = self.resolve_path(path)?;
        tokio::fs::create_dir_all(&abs).await.map_err(FsError::Io)
    }

    async fn delete_dir(&self, path: &Path, recursive: bool) -> Result<(), FsError> {
        let abs = self.resolve_path(path)?;
        if recursive {
            tokio::fs::remove_dir_all(&abs).await.map_err(FsError::Io)
        } else {
            tokio::fs::remove_dir(&abs).await.map_err(FsError::Io)
        }
    }

    async fn search_files(
        &self,
        pattern: &str,
        in_path: &Path,
        max_results: usize,
    ) -> Result<Vec<SearchResult>, FsError> {
        let abs = self.resolve_path(in_path)?;
        let abs_clone = abs.clone();
        let glob_pattern = abs_clone.join(pattern);
        let pattern_str = glob_pattern.to_string_lossy().to_string();
        let mut results = Vec::new();

        for entry in glob::glob(&pattern_str).map_err(|e| FsError::Internal(e.into()))? {
            if results.len() >= max_results {
                break;
            }
            if let Ok(path) = entry {
                if let Ok(meta) = tokio::fs::metadata(&path).await {
                    results.push(SearchResult {
                        path: path.clone(),
                        meta: FileMeta {
                            path: path.clone(),
                            size: meta.len(),
                            is_dir: meta.is_dir(),
                            is_symlink: meta.file_type().is_symlink(),
                            modified_at: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                            created_at: meta.created().ok(),
                            extension: path.extension().map(|e| e.to_string_lossy().to_string()),
                            content_hash: None,
                        },
                        score: 1.0,
                    });
                }
            }
        }
        Ok(results)
    }

    async fn search_content(
        &self,
        query: &str,
        in_path: &Path,
        options: SearchOptions,
    ) -> Result<Vec<ContentMatch>, FsError> {
        let abs = self.resolve_path(in_path)?;
        let mut matches = Vec::new();

        let walker = walkdir::WalkDir::new(&abs).follow_links(false);
        for entry in walker.into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Ok(content) = tokio::fs::read_to_string(entry.path()).await {
                for (line_num, line) in content.lines().enumerate() {
                    let matched = if options.case_insensitive {
                        line.to_lowercase().contains(&query.to_lowercase())
                    } else {
                        line.contains(query)
                    };
                    if matched {
                        let start = line.find(query).unwrap_or(0);
                        matches.push(ContentMatch {
                            file: entry.path().to_path_buf(),
                            line_number: line_num + 1,
                            line: line.to_string(),
                            byte_offset: start,
                            match_length: query.len(),
                            before_context: vec![],
                            after_context: vec![],
                        });
                        if matches.len() >= 100 {
                            return Ok(matches);
                        }
                    }
                }
            }
        }
        Ok(matches)
    }

    async fn git_diff(&self, path: &Path, staged: bool) -> Result<String, FsError> {
        let abs = self.resolve_path(path)?;
        let output = tokio::process::Command::new("git")
            .arg("diff")
            .arg(if staged { "--cached" } else { "" })
            .arg(&abs)
            .output()
            .await
            .map_err(|e| FsError::Internal(anyhow::anyhow!("git diff failed: {}", e)))?;
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    async fn git_status(&self, path: &Path) -> Result<String, FsError> {
        let abs = self.resolve_path(path)?;
        let output = tokio::process::Command::new("git")
            .arg("status")
            .arg(&abs)
            .output()
            .await
            .map_err(|e| FsError::Internal(anyhow::anyhow!("git status failed: {}", e)))?;
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    async fn git_blame(&self, path: &Path) -> Result<String, FsError> {
        let abs = self.resolve_path(path)?;
        let output = tokio::process::Command::new("git")
            .arg("blame")
            .arg(&abs)
            .output()
            .await
            .map_err(|e| FsError::Internal(anyhow::anyhow!("git blame failed: {}", e)))?;
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    async fn watch(
        &self,
        _path: &Path,
    ) -> Result<Pin<Box<dyn tokio_stream::Stream<Item = FsEvent> + Send>>, FsError> {
        Err(FsError::Unsupported)
    }

    fn resolve(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.resolve_path(path)
    }

    fn root(&self) -> &Path {
        self.vfs_root.as_ref().unwrap_or(&self.working_dir)
    }

    fn is_allowed(&self, path: &Path) -> bool {
        self.resolve_path(path).is_ok()
    }
}
