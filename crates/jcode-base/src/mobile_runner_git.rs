//! Best-effort local Git presence. Only the allowlisted summary leaves this
//! module. Never wait on Git (or even its cache lock) to claim a message.
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, timeout};

#[cfg(test)]
#[path = "mobile_runner_git_tests.rs"]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Summary {
    branch: String,
    changed: u32,
    untracked: u32,
    ahead: u32,
    behind: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<String>,
    #[serde(flatten)]
    lines: Option<Lines>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
struct Lines {
    added: u32,
    removed: u32,
}

const REFRESH: Duration = Duration::from_secs(30);
const EXPIRE: Duration = Duration::from_secs(90);
const MAX_REPOS: usize = 128;
const MAX_BYTES: usize = 512 * 1024;

struct Entry {
    requested: Instant,
    sample: Option<(Instant, Summary)>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Default::default);
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(super) fn cached(root: &Path) -> Option<Summary> {
    let mut cache = CACHE.try_lock().ok()?;
    cache.retain(|_, e| e.requested.elapsed() < EXPIRE);
    let entry = cache.get(root);
    let sample = entry
        .and_then(|e| e.sample.as_ref())
        .filter(|(at, _)| at.elapsed() < EXPIRE);
    if entry.is_some_and(|e| e.requested.elapsed() < REFRESH)
        || (entry.is_none() && cache.len() >= MAX_REPOS)
    {
        return sample.map(|(_, summary)| summary.clone());
    }
    // Reserve the worktree before spawning, including on a cold miss. The
    // deadline includes waiting for a slot and is shorter than the cooldown.
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let requested = Instant::now();
    let root = root.to_owned();
    let sample = sample.cloned();
    cache.insert(
        root.clone(),
        Entry {
            requested,
            sample: sample.clone(),
        },
    );
    runtime.spawn(async move {
        let result = timeout(Duration::from_secs(4), async {
            let _permit = SLOTS.acquire().await.ok()?;
            probe(&root).await
        })
        .await
        .ok()
        .flatten();
        if let Ok(mut cache) = CACHE.lock()
            && let Some(entry) = cache.get_mut(&root)
            && entry.requested == requested
        {
            // Fail closed and throttle failures too.
            entry.sample = result.map(|summary| (Instant::now(), summary));
        }
    });
    sample.map(|(_, summary)| summary)
}

async fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    // Pin the checkout even if .git disappears. Don't inherit GIT_DIR, an
    // alternate index, user filters, credentials or trace destinations.
    let mut child = jcode_env::tokio_command("git")
        .current_dir(root)
        .env_clear()
        .env("PATH", jcode_env::var_os("PATH")?)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    (bytes.len() <= MAX_BYTES && child.wait().await.ok()?.success()).then_some(bytes)
}

async fn probe(root: &Path) -> Option<Summary> {
    // Status can run repository-defined clean/process filters even without a
    // diff. There is no general --no-filters for status, so skip those repos.
    let keys = git(root, &["config", "--name-only", "--null", "--list"]).await?;
    if keys.split(|b| *b == 0).any(|key| {
        key.starts_with(b"filter.") && (key.ends_with(b".clean") || key.ends_with(b".process"))
    }) {
        return None;
    }
    let status = git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--ahead-behind",
            "--untracked-files=all",
            "--ignore-submodules=all",
        ],
    )
    .await?;
    let (mut summary, oid) = parse_status(&status)?;
    if let Some(oid) = oid {
        // Compare staged + unstaged changes with the same HEAD as status.
        summary.lines = Some(if summary.changed == 0 {
            Lines::default()
        } else {
            let stats = git(
                root,
                &[
                    "diff",
                    "--shortstat",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--ignore-submodules=all",
                    oid,
                    "--",
                ],
            )
            .await?;
            parse_lines(std::str::from_utf8(&stats).ok()?)?
        });
    }
    Some(summary)
}

fn safe_branch(name: &str) -> bool {
    name.len() <= 128
        && !name.contains(['@', '\\', ':', '=', '?'])
        && !name.contains("..")
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
        && name.to_ascii_lowercase().split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !["sk-", "jck_", "ghp_", "github_pat_"]
                    .iter()
                    .any(|p| part.starts_with(p))
        })
}

fn parse_status(bytes: &[u8]) -> Option<(Summary, Option<&str>)> {
    let (mut branch, mut oid) = (None, None);
    let (mut changed, mut untracked, mut ahead, mut behind) = (0, 0, 0, 0);
    // NUL records keep arbitrary filenames (including newlines, non-UTF8 and
    // header lookalikes) out of the parser. Renames have a second path record.
    let mut records = bytes.strip_suffix(&[0])?.split(|b| *b == 0);
    while let Some(record) = records.next() {
        match record {
            [b'#', b' ', header @ ..] => {
                if let Some(value) = header.strip_prefix(b"branch.head ") {
                    let name = std::str::from_utf8(value).ok()?;
                    branch = Some(match name {
                        "(detached)" => "HEAD",
                        _ if safe_branch(name) => name,
                        _ => return None,
                    });
                } else if let Some(value) = header.strip_prefix(b"branch.oid ") {
                    oid = Some(std::str::from_utf8(value).ok()?);
                } else if let Some(value) = header.strip_prefix(b"branch.ab +") {
                    let (a, b) = std::str::from_utf8(value).ok()?.split_once(" -")?;
                    ahead = a.parse().ok()?;
                    behind = b.parse().ok()?;
                }
            }
            [b'1' | b'u', b' ', ..] => changed += 1,
            [b'2', b' ', ..] => {
                records.next()?;
                changed += 1;
            }
            [b'?', b' ', ..] => untracked += 1,
            _ => return None,
        }
    }
    let oid = match oid? {
        "(initial)" => None,
        s if matches!(s.len(), 40 | 64)
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) =>
        {
            Some(s)
        }
        _ => return None,
    };
    let summary = Summary {
        branch: branch?.to_owned(),
        changed,
        untracked,
        ahead,
        behind,
        head: oid.map(|s| s[..10].to_owned()),
        lines: None,
    };
    Some((summary, oid))
}

fn parse_lines(stats: &str) -> Option<Lines> {
    let mut lines = Lines::default();
    if !stats.is_empty() {
        for field in stats.trim().split(", ") {
            let (n, kind) = field.split_once(' ')?;
            let n = n.parse().ok()?;
            match kind {
                "file changed" | "files changed" => (),
                "insertion(+)" | "insertions(+)" => lines.added = n,
                "deletion(-)" | "deletions(-)" => lines.removed = n,
                _ => return None,
            }
        }
    }
    Some(lines)
}
