use super::{SourceState, dispatch_linux_prerelease};
use anyhow::{Context, Result, ensure};
use std::path::Path;

#[derive(PartialEq, Eq)]
enum ReleaseMode {
    Patch,
    Snapshot,
}

/// Capture eligibility before compiling. Only the build producer dispatches after
/// successful validation, never a watcher attached to the same build.
pub struct SelfDevRelease<'a> {
    repo: &'a Path,
    source: &'a SourceState,
    mode: ReleaseMode,
}

pub fn is_selfdev_test_session() -> bool {
    jcode_env::var("JCODE_TEST_SESSION").is_ok_and(|value| {
        let value = value.trim();
        !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
    })
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    // Eligibility requires a positive match. Never log potentially sensitive remote URLs.
    let Ok(out) = jcode_env::command("git")
        .current_dir(repo)
        .args(args)
        .output()
    else {
        return None;
    };
    if !out.status.success() {
        return None;
    }
    // Remove just Git's terminator. Extra whitespace or multiple URLs are not exact matches.
    let Ok(mut value) = String::from_utf8(out.stdout) else {
        return None;
    };
    (value.pop() == Some('\n')).then_some(value)
}

fn canonical_origin(repo: &Path) -> bool {
    // Check both the configured URL and the effective URLs after Git's insteadOf rewrites.
    let canonical = |args: &[&str]| {
        git(repo, args).is_some_and(|url| {
            matches!(
                url.strip_suffix(".git").unwrap_or(&url),
                "https://github.com/1jehuang/jcode"
                    | "git@github.com:1jehuang/jcode"
                    | "ssh://git@github.com/1jehuang/jcode"
            )
        })
    };
    canonical(&["config", "--local", "--get-all", "remote.origin.url"])
        && canonical(&["remote", "get-url", "--all", "origin"])
        && canonical(&["remote", "get-url", "--push", "--all", "origin"])
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl<'a> SelfDevRelease<'a> {
    pub fn candidate(repo: &'a Path, source: &'a SourceState) -> Option<Self> {
        if is_selfdev_test_session()
            || source.full_hash.len() != 40
            || !lower_hex(&source.full_hash)
        {
            return None;
        }
        let enabled = |args: &[&str]| git(repo, args).as_deref() == Some("true");
        let mode = if enabled(&["config", "--local", "--bool", "jcode.autoPatchRelease"]) {
            // No fallback to a network snapshot for a misconfigured patch producer.
            if !canonical_origin(repo) {
                return None;
            }
            ReleaseMode::Patch
        } else if enabled(&["config", "--bool", "jcode.linuxPrerelease"]) {
            ReleaseMode::Snapshot
        } else {
            return None;
        };
        if git(repo, &["symbolic-ref", "-q", "HEAD"]).as_deref() != Some("refs/heads/master")
            || git(repo, &["rev-parse", "HEAD"]).as_deref() != Some(source.full_hash.as_str())
        {
            return None;
        }
        Some(Self { repo, source, mode })
    }

    /// The local build already succeeded. A queue failure must be visible to the
    /// maintainer, but should not invalidate their binary or prevent a reload.
    #[must_use]
    pub fn dispatch_success(self, request_id: &str, public_notes: Option<&str>) -> String {
        let revision = &self.source.full_hash;
        if Self::candidate(self.repo, self.source).is_none_or(|now| now.mode != self.mode) {
            return format!(
                "Release skipped for {revision}: local master or release eligibility changed during the build."
            );
        }
        match self.mode {
            ReleaseMode::Patch => {
                match queue_patch(request_id, revision, public_notes.unwrap_or("")) {
                    Ok(id) => format!(
                        "Queued patch release {id} for master {revision} (local edits excluded). Push this commit to master if not already pushed. The patch release service processes the event asynchronously."
                    ),
                    Err(error) => {
                        format!("WARNING: Could not queue patch release for {revision}: {error:#}")
                    }
                }
            }
            ReleaseMode::Snapshot => {
                dispatch_linux_prerelease(self.repo, self.source, public_notes);
                format!(
                    "Checking pushed master {revision} for a Linux + macOS snapshot (local edits excluded). See selfdev status for publication progress."
                )
            }
        }
    }
}

pub fn linux_prerelease_candidate(repo: &Path, source: &SourceState) -> bool {
    SelfDevRelease::candidate(repo, source)
        .is_some_and(|release| release.mode == ReleaseMode::Snapshot)
}

fn queue_patch(request_id: &str, revision: &str, notes: &str) -> Result<String> {
    let uuid = request_id
        .strip_prefix("selfdev-build-")
        .unwrap_or(request_id);
    ensure!(
        uuid.len() == 32 && lower_hex(uuid),
        "invalid selfdev build ID"
    );
    let id = format!("selfdev-{uuid}");
    let dir = jcode_storage::jcode_dir()?.join("patch-releases/events");
    let path = dir.join(format!("{id}.json"));
    let event = serde_json::json!({
        "id": id,
        "kind": "selfdev",
        "revision": revision,
        "created_us": chrono::Utc::now().timestamp_micros(),
        "notes": notes,
    });
    persist_event(&dir, &path, event).with_context(|| format!("writing {}", path.display()))?;
    Ok(id)
}

fn persist_event(dir: &Path, path: &Path, mut event: serde_json::Value) -> Result<()> {
    jcode_storage::ensure_dir(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut temp, &event)?;
    temp.as_file().sync_all()?;
    // Publish the entire document at once. A retry must not replace a previous
    // event or move it back in the service's timestamp order.
    if let Err(error) = temp.persist_noclobber(path) {
        if error.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error.into());
        }
        let existing: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        event["created_us"] = existing["created_us"].clone();
        ensure!(
            event["created_us"].is_u64() && event == existing,
            "conflicting event for build ID"
        );
    }
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}
