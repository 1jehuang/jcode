//! The controller captures and integrates these proposals. Workers receive only JSON text.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

const MAX_FILES: usize = 12;
const MAX_FILE: usize = 256 * 1024;
const MAX_TOTAL: usize = 768 * 1024;
const INLINE_CONTEXT_LIMIT: usize = 24 * 1024;
const MAX_EDITS: usize = 32;
const MAX_FORBIDDEN: usize = 64;
static INTEGRATION: Mutex<()> = Mutex::new(());

#[cfg(all(test, unix))]
#[path = "proposal/tests.rs"]
mod tests;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub path: String,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Snapshot {
    repo: Repo,
    files: BTreeMap<String, ScopedFile>,
    #[serde(default)]
    forbidden: Vec<String>,
    #[serde(default)]
    path_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ScopedFile {
    baseline: Baseline,
    writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Repo {
    root: PathBuf,
    metadata: [PathBuf; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Baseline {
    // Directory identities also protect an absent file's parent from replacement.
    directories: Vec<(u64, u64)>,
    file: Option<FileBaseline>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct FileBaseline {
    identity: (u64, u64),
    mode: u32,
    content: String,
}

impl Baseline {
    fn content(&self) -> Option<&str> {
        self.file.as_ref().map(|file| file.content.as_str())
    }
}

#[derive(Debug)]
pub(super) struct Proposal {
    snapshot: Snapshot,
    diff: String,
    modified_files: Vec<String>,
}

impl Snapshot {
    pub(super) fn capture(
        cwd: &Path,
        writable: &[String],
        readable: &[String],
        forbidden: &[String],
    ) -> Result<Self> {
        ensure!(
            writable.len().saturating_add(readable.len()) <= MAX_FILES,
            "proposal scope exceeds {MAX_FILES} files"
        );
        ensure!(forbidden.len() <= MAX_FORBIDDEN, "too many forbidden paths");
        ensure!(!writable.is_empty(), "proposal scope needs a writable path");
        let (repo, strip_prefix) = Repo::discover_for_scope(cwd, writable)?;
        let mut path_aliases = BTreeMap::new();
        let remap = |raw: &str| -> Result<String> {
            let _ = checked_path(raw)?;
            if let Some(prefix) = strip_prefix.as_deref() {
                let mapped = raw
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .with_context(|| format!("proposal path '{raw}' is outside nested repository '{prefix}'"))?;
                let _ = checked_path(mapped)?;
                Ok(mapped.to_string())
            } else {
                Ok(raw.to_string())
            }
        };
        let mut denied: Vec<String> = Vec::new();
        for raw in forbidden {
            let _ = checked_path(raw)?;
            if let Some(prefix) = strip_prefix.as_deref() {
                if let Some(mapped) = raw.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) {
                    denied.push(checked_path(mapped)?);
                }
            } else {
                denied.push(checked_path(raw)?);
            }
        }
        denied.sort();
        denied.dedup();
        let mut names = BTreeSet::<String>::new();
        let mut paths = Vec::new();
        for (raw, is_writable) in writable
            .iter()
            .map(|p| (p, true))
            .chain(readable.iter().map(|p| (p, false)))
        {
            let path = remap(raw)?;
            if path != *raw {
                path_aliases.insert(raw.clone(), path.clone());
            }
            let key = checked_path(&path)?;
            ensure!(
                !denied.iter().any(|denied| overlaps(denied, &key)),
                "proposal path overlaps a forbidden path: {raw}"
            );
            ensure!(
                !names.iter().any(|other| overlaps(other, &key)),
                "proposal paths overlap: {raw}"
            );
            let absolute = repo.root.join(&path);
            ensure!(
                !repo.metadata.iter().any(|meta| {
                    absolute.starts_with(meta)
                        || meta.starts_with(&absolute)
                        || meta.strip_prefix(&repo.root).ok().is_some_and(|relative| {
                            overlaps(&key, &relative.to_string_lossy().to_ascii_lowercase())
                        })
                }),
                "proposal path overlaps Git metadata: {raw}"
            );
            names.insert(key);
            paths.push((path, is_writable));
        }
        let mut files = BTreeMap::new();
        let mut total = 0;
        for (path, is_writable) in paths {
            let baseline = read_file(&repo.root, &path, is_writable)
                .with_context(|| format!("capture proposal path {path}"))?;
            total += baseline.content().map_or(0, str::len);
            ensure!(
                total <= MAX_TOTAL,
                "proposal snapshot exceeds {MAX_TOTAL} bytes"
            );
            files.insert(path, ScopedFile { baseline, writable: is_writable });
        }
        Ok(Self {
            repo,
            files,
            forbidden: denied,
            path_aliases,
        })
    }

    fn check_read_scope(&self, path: &str) -> Result<PathBuf> {
        let trimmed = path.trim().trim_start_matches("./").trim_end_matches('/');
        let key = checked_path(trimmed)?;
        ensure!(
            !self
                .forbidden
                .iter()
                .any(|denied| overlaps(denied, &key)),
            "read path overlaps a forbidden path: {path}"
        );
        let candidate = self.repo.root.join(trimmed);
        let canonical = candidate
            .canonicalize()
            .with_context(|| format!("path not found or inaccessible: {path}"))?;
        ensure!(
            canonical.starts_with(&self.repo.root),
            "path escapes repository root: {path}"
        );
        ensure!(
            !self.repo.metadata.iter().any(|meta| {
                canonical.starts_with(meta)
                    || meta.starts_with(&canonical)
                    || meta.strip_prefix(&self.repo.root).ok().is_some_and(|rel| {
                        overlaps(&key, &rel.to_string_lossy().to_ascii_lowercase())
                    })
            }),
            "path overlaps Git metadata: {path}"
        );
        Ok(canonical)
    }

    fn is_read_excluded(&self, rel: &str) -> bool {
        let lower = rel.to_ascii_lowercase();
        if self
            .forbidden
            .iter()
            .any(|denied| overlaps(denied, &lower))
        {
            return true;
        }
        lower.split('/').any(|part| {
            matches!(
                part,
                ".git" | "target" | "node_modules" | ".next" | "dist" | ".cache"
            )
        })
    }

    pub(super) fn read_scoped_file(
        &self,
        path: &str,
        start_line: Option<usize>,
        limit: Option<usize>,
    ) -> Result<String> {
        let canonical = self.check_read_scope(path)?;
        let meta = fs::symlink_metadata(&canonical)?;
        ensure!(meta.is_file(), "expected a regular file: {path}");
        ensure!(
            meta.len() <= 256 * 1024,
            "file exceeds 256 KiB read limit: {path}"
        );
        let raw = fs::read_to_string(&canonical)
            .with_context(|| format!("file is not valid UTF-8 text: {path}"))?;
        check_text(&raw)?;
        let start = start_line.unwrap_or(1).max(1);
        let max_lines = limit.unwrap_or(250).clamp(1, 400);
        let mut out = String::new();
        let mut shown = 0usize;
        let total = raw.lines().count();
        for (idx, line) in raw.lines().enumerate() {
            let line_no = idx + 1;
            if line_no < start {
                continue;
            }
            if shown >= max_lines || out.len() > 24 * 1024 {
                break;
            }
            use std::fmt::Write as _;
            let _ = writeln!(out, "{line_no}\t{line}");
            shown += 1;
        }
        if start + shown <= total {
            use std::fmt::Write as _;
            let _ = writeln!(out, "... ({} total lines; use start_line={})", total, start + shown);
        }
        if out.is_empty() {
            Ok(format!("(empty or start_line={start} past EOF; {total} lines)"))
        } else {
            Ok(out)
        }
    }

    pub(super) fn list_scoped_files(
        &self,
        subdir: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<String>> {
        let max_entries = limit.unwrap_or(100).clamp(1, 200);
        let base = match subdir.map(str::trim).filter(|s| !s.is_empty() && *s != ".") {
            Some(sub) => self.check_read_scope(sub)?,
            None => self.repo.root.clone(),
        };
        let mut files = Vec::new();
        let mut stack = vec![base];
        while let Some(dir) = stack.pop() {
            if files.len() >= max_entries {
                break;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<_> = entries.flatten().collect();
            children.sort_by_key(|e| e.file_name());
            for entry in children {
                if files.len() >= max_entries {
                    break;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let full = entry.path();
                let Ok(rel_path) = full.strip_prefix(&self.repo.root) else {
                    continue;
                };
                let rel = rel_path.to_string_lossy().replace('\\', "/");
                if self.is_read_excluded(&rel) {
                    continue;
                }
                if ft.is_dir() {
                    stack.push(full);
                } else if ft.is_file() {
                    files.push(rel);
                }
            }
        }
        files.sort();
        Ok(files)
    }

    pub(super) fn grep_scoped_files(
        &self,
        query: &str,
        subdir: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<String>> {
        ensure!(!query.trim().is_empty(), "grep query must be non-empty");
        ensure!(query.len() <= 256, "grep query too long");
        let max_hits = limit.unwrap_or(30).clamp(1, 60);
        let candidates = self.list_scoped_files(subdir, Some(200))?;
        let mut hits = Vec::new();
        let mut total_bytes = 0usize;
        for rel in candidates {
            if hits.len() >= max_hits || total_bytes >= 16 * 1024 {
                break;
            }
            let full = self.repo.root.join(&rel);
            let Ok(meta) = fs::symlink_metadata(&full) else {
                continue;
            };
            if !meta.is_file() || meta.len() > 256 * 1024 {
                continue;
            }
            let Ok(text) = fs::read_to_string(&full) else {
                continue;
            };
            if check_text(&text).is_err() {
                continue;
            }
            for (idx, line) in text.lines().enumerate() {
                if line.contains(query) {
                    let preview: String = line.trim().chars().take(200).collect();
                    let entry = format!("{rel}:{}: {preview}", idx + 1);
                    total_bytes += entry.len();
                    hits.push(entry);
                    if hits.len() >= max_hits || total_bytes >= 16 * 1024 {
                        break;
                    }
                }
            }
        }
        Ok(hits)
    }

    pub(super) fn context(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.files
                .iter()
                .map(|(path, file)| {
                    let val = match file.baseline.content() {
                        Some(text) if text.len() > INLINE_CONTEXT_LIMIT => {
                            let mut end = INLINE_CONTEXT_LIMIT;
                            while !text.is_char_boundary(end) && end > 0 {
                                end -= 1;
                            }
                            let line_count = text.lines().count();
                            serde_json::json!({
                                "content_preview": &text[..end],
                                "truncated": true,
                                "total_bytes": text.len(),
                                "line_count": line_count,
                                "hint": "Use read_file(path, start_line, limit) to inspect remaining lines before editing",
                                "writable": file.writable,
                            })
                        }
                        content => serde_json::json!({
                            "content": content,
                            "writable": file.writable,
                        }),
                    };
                    (path.clone(), val)
                })
                .collect(),
        )
    }

    pub(super) fn propose(&self, edits: &[Edit]) -> Result<Proposal> {
        ensure!(
            !edits.is_empty() && edits.len() <= MAX_EDITS,
            "expected 1 to {MAX_EDITS} edits"
        );
        let mut edit_bytes = 0;
        let mut results = BTreeMap::<&str, String>::new();
        for edit in edits {
            let resolved_path = self
                .path_aliases
                .get(&edit.path)
                .map(String::as_str)
                .unwrap_or(edit.path.as_str());
            let (path, file) = self
                .files
                .get_key_value(resolved_path)
                .with_context(|| format!("edit {:?} is outside the proposal scope", edit.path))?;
            let path = path.as_str();
            ensure!(file.writable, "edit {path} targets a read-only path");
            ensure!(
                edit.old.len() <= MAX_FILE && edit.new.len() <= MAX_FILE,
                "edit {path} exceeds the per-file byte limit"
            );
            edit_bytes += edit.old.len() + edit.new.len();
            ensure!(edit_bytes <= MAX_TOTAL, "edits exceed {MAX_TOTAL} bytes");
            ensure!(edit.old != edit.new, "edit {path} has no effect");
            let current = results
                .entry(path)
                .or_insert_with(|| file.baseline.content().unwrap_or_default().to_owned());
            let start = if edit.old.is_empty() {
                ensure!(
                    current.is_empty(),
                    "empty old text requires empty contents: {path}"
                );
                0
            } else {
                let start = current
                    .find(&edit.old)
                    .with_context(|| format!("old text not found: {path}"))?;
                // Find overlapping matches too, without splitting a UTF-8 code point.
                let next = start + edit.old.chars().next().expect("nonempty").len_utf8();
                ensure!(
                    !current[next..].contains(&edit.old),
                    "old text is ambiguous: {path}"
                );
                start
            };
            ensure!(
                current.len() - edit.old.len() + edit.new.len() <= MAX_FILE,
                "edited file exceeds {MAX_FILE} bytes: {path}"
            );
            current.replace_range(start..start + edit.old.len(), &edit.new);
            check_text(current)?;
        }

        let mut total = 0;
        let mut diff = String::new();
        let mut modified_files = Vec::new();
        for (path, file) in &self.files {
            let before = file.baseline.content();
            let after = results.get(path.as_str()).map(String::as_str).or(before);
            total += after.map_or(0, str::len);
            ensure!(total <= MAX_TOTAL, "edited scope exceeds {MAX_TOTAL} bytes");
            if let Some(after) = after.filter(|after| Some(*after) != before) {
                if let Some(baseline) = &file.baseline.file {
                    // Git represents regular files as 100644 or 100755 and replaces
                    // them on apply. Never let it broaden a private or special mode.
                    ensure!(
                        matches!(baseline.mode & 0o7777, 0o644 | 0o755),
                        "Git cannot safely preserve file permissions: {path}"
                    );
                }
                append_diff(&mut diff, path, before, after);
                modified_files.push(path.clone());
            }
        }
        ensure!(!modified_files.is_empty(), "proposal has no net changes");
        Ok(Proposal {
            snapshot: self.clone(),
            diff,
            modified_files,
        })
    }
}

impl Proposal {
    pub(super) fn diff(&self) -> &str {
        &self.diff
    }

    pub(super) fn modified_files(&self) -> &[String] {
        &self.modified_files
    }

    pub(super) fn apply(&self) -> Result<()> {
        // Serialize proposals within this process. External editors do not honor this
        // lock, so recheck immediately before the single worktree-only Git apply.
        let _lock = INTEGRATION
            .lock()
            .map_err(|_| anyhow::anyhow!("proposal integration lock poisoned"))?;
        ensure!(
            Repo::discover(&self.snapshot.repo.root)? == self.snapshot.repo,
            "proposal repository changed since capture"
        );
        let git_dir = Self::isolated_git_dir()?;
        self.check_baselines()?;
        self.git_apply(git_dir.path(), true)?;
        self.check_baselines()?;
        self.git_apply(git_dir.path(), false)
    }

    fn isolated_git_dir() -> Result<tempfile::TempDir> {
        // Even worktree-only Git apply runs configured content filters. Use
        // private Git metadata with no user/repo config and override conversion
        // attributes at Git's highest precedence. This also leaves the real
        // index completely out of integration.
        let git_dir = tempfile::tempdir().context("create private Git apply metadata")?;
        let output = isolated_git(git_dir.path())
            .args(["init", "--quiet", "--bare", "--template="])
            .output()
            .context("initialize private Git apply metadata")?;
        ensure!(
            output.status.success(),
            "failed to initialize private Git apply metadata: {}",
            String::from_utf8_lossy(&output.stderr)
                .trim()
                .escape_debug()
        );
        fs::create_dir_all(git_dir.path().join("info"))?;
        fs::write(
            git_dir.path().join("info/attributes"),
            "* -filter -ident -text -crlf -eol -working-tree-encoding\n",
        )?;
        Ok(git_dir)
    }

    fn check_baselines(&self) -> Result<()> {
        for (path, scoped) in &self.snapshot.files {
            let now = read_file(&self.snapshot.repo.root, path, scoped.writable)
                .with_context(|| format!("recheck proposal baseline for {path}"))?;
            ensure!(now == scoped.baseline, "proposal baseline changed: {path}");
        }
        Ok(())
    }

    fn git_apply(&self, git_dir: &Path, check: bool) -> Result<()> {
        let mut git = isolated_git(&self.snapshot.repo.root);
        git.env("GIT_DIR", git_dir)
            .env("GIT_WORK_TREE", &self.snapshot.repo.root);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: umask is async-signal-safe. The callback runs only in the
            // subprocess and ensures its inherited umask is no more permissive.
            unsafe {
                git.pre_exec(|| {
                    let inherited = libc::umask(0o022);
                    libc::umask(inherited | 0o022);
                    Ok(())
                });
            }
        }
        git.args([
            "-c",
            "apply.ignoreWhitespace=no",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.sharedRepository=false",
            "apply",
            "--whitespace=nowarn",
        ]);
        if check {
            git.arg("--check");
        }
        let mut child = git
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("start git apply")?;
        let write = child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(self.diff.as_bytes());
        let output = child.wait_with_output().context("wait for git apply")?;
        ensure!(
            output.status.success(),
            "git apply{} refused proposal: {}",
            if check { " --check" } else { "" },
            String::from_utf8_lossy(&output.stderr)
                .trim()
                .escape_debug()
        );
        write.context("send proposal patch to git apply")
    }
}

impl Repo {
    fn discover_for_scope(cwd: &Path, writable: &[String]) -> Result<(Self, Option<String>)> {
        let cwd_canon = cwd
            .canonicalize()
            .context("canonicalize proposal working directory")?;
        if let Some(first) = writable.first()
            && checked_path(first).is_ok()
        {
            // Walk safely down non-symlink ancestors of the first writable path to see if it resides
            // inside a nested Git repository strictly beneath cwd (e.g. ~/project/repo when cwd is ~).
            let mut probe = cwd_canon.clone();
            for part in first.split('/') {
                let next = probe.join(part);
                match fs::symlink_metadata(&next) {
                    Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => probe = next,
                    _ => break,
                }
            }
            if probe != cwd_canon
                && let Ok(nested) = Self::discover(&probe)
                && nested.root != cwd_canon
                && nested.root.starts_with(&cwd_canon)
                && let Ok(rel) = nested.root.strip_prefix(&cwd_canon)
            {
                let prefix = rel.to_string_lossy().replace('\\', "/");
                if !prefix.is_empty() {
                    return Ok((nested, Some(prefix)));
                }
            }
        }
        Ok((Self::discover(&cwd_canon)?, None))
    }

    fn discover(cwd: &Path) -> Result<Self> {
        let cwd = cwd
            .canonicalize()
            .context("canonicalize proposal working directory")?;
        let output = git(&cwd)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
            ])
            .output()
            .context("locate proposal Git worktree")?;
        ensure!(output.status.success(), "proposal requires a Git worktree");
        let paths: Vec<_> = std::str::from_utf8(&output.stdout)?.lines().collect();
        let [root, git_dir, common] = paths.as_slice() else {
            bail!("ambiguous Git worktree paths");
        };
        ensure!(
            paths.iter().all(|path| Path::new(path).is_absolute()),
            "Git did not return absolute worktree paths"
        );
        let root = fs::canonicalize(root).context("canonicalize Git worktree root")?;
        ensure!(
            cwd.starts_with(&root) && root.is_dir(),
            "working directory is outside the Git worktree"
        );
        let metadata = [fs::canonicalize(git_dir)?, fs::canonicalize(common)?];
        Ok(Self { root, metadata })
    }
}

fn git(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(cwd);
    // An inherited alternate worktree, index, pathspec mode, or config must not
    // redirect discovery or integration away from the controller's worktree.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    command
}

fn isolated_git(cwd: &Path) -> Command {
    let mut command = git(cwd);
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_ATTR_NOSYSTEM", "1");
    command.env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    );
    command
}

fn checked_path(path: &str) -> Result<String> {
    // Use a conservative unquoted Git patch pathname alphabet. In particular,
    // no path separator aliases, whitespace, C-quoting, or platform prefixes.
    ensure!(
        !path.is_empty() && path.len() <= 240,
        "invalid proposal path length"
    );
    let lower = path.to_ascii_lowercase();
    ensure!(
        lower.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or_default();
            !part.is_empty()
                && !part.ends_with('.')
                && part != ".git"
                && !matches!(
                    stem,
                    "aux"
                        | "con"
                        | "nul"
                        | "prn"
                        | "com1"
                        | "com2"
                        | "com3"
                        | "com4"
                        | "com5"
                        | "com6"
                        | "com7"
                        | "com8"
                        | "com9"
                        | "lpt1"
                        | "lpt2"
                        | "lpt3"
                        | "lpt4"
                        | "lpt5"
                        | "lpt6"
                        | "lpt7"
                        | "lpt8"
                        | "lpt9"
                )
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        }),
        "unsafe proposal path: {path:?}"
    );
    Ok(lower)
}

fn overlaps(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b)
            .is_some_and(|suffix| suffix.starts_with('/'))
        || b.strip_prefix(a)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn check_text(text: &str) -> Result<()> {
    // Reviewable text only. Do not let terminal escapes or deceptive controls
    // enter the worker context or the diff offered to the controller.
    ensure!(!text.chars().any(|c| (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')), "proposal requires UTF-8 text without control characters (except tabs and LF)");
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // libc stat's integer widths vary across Unix targets.
fn read_file(root: &Path, path: &str, allow_missing: bool) -> Result<Baseline> {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::io::ErrorKind;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    fn open_at(directory: &File, name: &str, flags: libc::c_int) -> std::io::Result<File> {
        let name = CString::new(name)?;
        // A single validated component and O_NOFOLLOW prevent symlink traversal.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | flags,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh owned file descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn stat_at(directory: &File, name: &str) -> std::io::Result<libc::stat> {
        let name = CString::new(name)?;
        let mut metadata = std::mem::MaybeUninit::uninit();
        // SAFETY: all inputs are valid, and fstatat initializes metadata on success.
        let result = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { metadata.assume_init() })
    }

    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let metadata = directory.metadata()?;
    let identity = |meta: &fs::Metadata| (meta.dev(), meta.ino());
    let mut directories = vec![identity(&metadata)];
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            directory = open_at(&directory, part, libc::O_DIRECTORY)?;
            directories.push(identity(&directory.metadata()?));
            match stat_at(&directory, ".git") {
                Err(err) if err.kind() == ErrorKind::NotFound => (),
                _ => bail!("proposal path crosses a nested Git worktree"),
            }
            continue;
        }
        if allow_missing {
            // Preflight every writable parent. Git's patch check only validates
            // patch applicability, not whether its output files can be created.
            // SAFETY: faccessat inspects a fixed NUL-terminated path and a live fd.
            let access = unsafe {
                libc::faccessat(
                    directory.as_raw_fd(),
                    c".".as_ptr(),
                    libc::W_OK | libc::X_OK,
                    libc::AT_EACCESS,
                )
            };
            if access != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("proposal parent is not writable");
            }
            ensure!(
                stat_at(&directory, ".")?.st_mode & libc::S_ISVTX == 0,
                "proposal parent has a sticky bit"
            );
        }
        let stat = match stat_at(&directory, part) {
            Ok(stat) => stat,
            Err(err) if allow_missing && err.kind() == ErrorKind::NotFound => {
                return Ok(Baseline {
                    directories,
                    file: None,
                });
            }
            Err(err) => return Err(err.into()),
        };
        ensure!(
            stat.st_mode & libc::S_IFMT == libc::S_IFREG,
            "expected a regular file"
        );
        // Also enforce type and identity on the opened descriptor after the stat.
        // Nonblocking avoids hanging if a racing writer replaced it with a FIFO.
        let mut file = open_at(&directory, part, libc::O_NONBLOCK)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "expected an unaliased regular file"
        );
        ensure!(
            metadata.dev() == stat.st_dev as u64 && metadata.ino() == stat.st_ino as u64,
            "file changed while opening it"
        );
        ensure!(
            metadata.len() <= MAX_FILE as u64,
            "file exceeds {MAX_FILE} bytes"
        );
        let mut content = String::new();
        (&mut file)
            .take(MAX_FILE as u64 + 1)
            .read_to_string(&mut content)?;
        ensure!(content.len() <= MAX_FILE, "file exceeds {MAX_FILE} bytes");
        let after = file.metadata()?;
        ensure!(
            metadata.len() == after.len()
                && metadata.mode() == after.mode()
                && metadata.nlink() == after.nlink()
                && metadata.mtime() == after.mtime()
                && metadata.mtime_nsec() == after.mtime_nsec()
                && metadata.ctime() == after.ctime()
                && metadata.ctime_nsec() == after.ctime_nsec(),
            "file changed while being captured"
        );
        check_text(&content)?;
        return Ok(Baseline {
            directories,
            file: Some(FileBaseline {
                identity: identity(&metadata),
                mode: metadata.mode(),
                content,
            }),
        });
    }
    unreachable!("paths are nonempty and validated before reading")
}

#[cfg(not(unix))]
fn read_file(_root: &Path, _path: &str, _allow_missing: bool) -> Result<Baseline> {
    bail!("guarded work-mode proposals are not supported on this platform")
}

fn append_diff(out: &mut String, path: &str, before: Option<&str>, after: &str) {
    use std::fmt::Write as _;
    writeln!(out, "diff --git a/{path} b/{path}").expect("write to String");
    if before.is_none() {
        out.push_str("new file mode 100644\n");
        if after.is_empty() {
            return;
        }
    }
    writeln!(
        out,
        "--- {}",
        before.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{path}"))
    )
    .expect("write to String");
    writeln!(out, "+++ b/{path}").expect("write to String");
    let old: Vec<_> = before.unwrap_or_default().split_inclusive('\n').collect();
    let new: Vec<_> = after.split_inclusive('\n').collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    // Full context, including each edge of the baseline, so Git has as much
    // context as possible when validating and applying the reviewed patch.
    writeln!(
        out,
        "@@ -{},{} +{},{} @@",
        usize::from(!old.is_empty()),
        old.len(),
        usize::from(!new.is_empty()),
        new.len()
    )
    .expect("write to String");
    fn lines(out: &mut String, sign: char, lines: &[&str]) {
        for line in lines {
            out.push(sign);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    lines(out, ' ', &old[..prefix]);
    lines(out, '-', &old[prefix..old.len() - suffix]);
    lines(out, '+', &new[prefix..new.len() - suffix]);
    lines(out, ' ', &old[old.len() - suffix..]);
}
