//! Best-effort local Git presence. Only the allowlisted summary leaves this
//! module. Never wait on Git (or even its cache lock) to claim a message.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, timeout_at};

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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    commits: Vec<Commit>,
}

impl Summary {
    /// Annotate the caller's copy, never the worktree-wide cached sample.
    pub(super) fn mark_session(&mut self, matches: impl Fn(&str) -> bool) {
        for commit in &mut self.commits {
            commit.session = matches(&commit.hash);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Commit {
    hash: String,
    subject: String,
    timestamp: u32,
    #[serde(flatten)]
    lines: Option<Lines>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    session: bool,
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
const MAX_COMMITS: usize = 10;
const MAX_SUBJECT_BYTES: usize = 120;

struct Entry {
    requested: Instant,
    sample: Option<(Instant, Summary)>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Default::default);
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(super) fn cached(root: &Path) -> Option<Summary> {
    let Ok(mut cache) = CACHE.try_lock() else {
        return None;
    };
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
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return None;
    };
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
        let result = probe(&root).await;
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

async fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    // Pin the checkout even if .git disappears. Don't inherit GIT_DIR, an
    // alternate index, user filters, credentials or trace destinations.
    let mut child = jcode_env::tokio_command("git")
        .current_dir(root)
        .env_clear()
        .env("PATH", jcode_env::var_os("PATH").context("missing PATH")?)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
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
        .spawn()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .context("missing Git stdout")?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(bytes.len() <= MAX_BYTES, "Git output exceeds probe limit");
    ensure!(child.wait().await?.success(), "Git probe command failed");
    Ok(bytes)
}

async fn probe(root: &Path) -> Option<Summary> {
    // Share the same four-second budget, including the queue. A slow log
    // must not discard an already successful status/diff sample.
    let deadline = Instant::now() + Duration::from_secs(4);
    let Ok(Ok(_permit)) = timeout_at(deadline, SLOTS.acquire()).await else {
        return None;
    };
    let Ok(Ok((mut summary, oid))) = timeout_at(deadline, probe_status(root)).await else {
        return None;
    };
    if let Some(oid) = oid {
        let until = deadline.min(Instant::now() + Duration::from_secs(1));
        if let Ok(Ok(commits)) = timeout_at(until, recent_commits(root, &oid)).await {
            summary.commits = commits;
        }
    }
    Some(summary)
}

async fn probe_status(root: &Path) -> Result<(Summary, Option<String>)> {
    // Status can run repository-defined clean/process filters even without a
    // diff. There is no general --no-filters for status, so skip those repos.
    let keys = git(root, &["config", "--name-only", "--null", "--list"]).await?;
    ensure!(
        !keys.split(|b| *b == 0).any(|key| {
            key.starts_with(b"filter.") && (key.ends_with(b".clean") || key.ends_with(b".process"))
        }),
        "Git status disabled for repositories with clean or process filters"
    );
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
    let (mut summary, oid) = parse_status(&status).context("invalid Git status")?;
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
            parse_lines(&stats).context("invalid Git diff statistics")?
        });
    }
    Ok((summary, oid.map(str::to_owned)))
}

async fn recent_commits(root: &Path, oid: &str) -> Result<Vec<Commit>> {
    // One walk from the exact object status reported. No author, message
    // body, filenames or notes. Count merges against their first parent.
    let log = git(
        root,
        &[
            "log",
            &format!("--max-count={MAX_COMMITS}"),
            "--format=tformat:%x00%H%x00%ct%x00%s",
            "-z",
            "--encoding=UTF-8",
            "--shortstat",
            "--root",
            "--diff-merges=first-parent",
            "--no-renames",
            "--no-show-signature",
            "--no-mailmap",
            "--no-notes",
            "--no-decorate",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            oid,
            "--",
        ],
    )
    .await?;
    parse_commits(&log, oid).context("invalid Git history")
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn parse_commits(bytes: &[u8], head: &str) -> Option<Vec<Commit>> {
    // Each record is NUL oid NUL seconds NUL subject NUL shortstat.
    // A shortstat can be empty. Never interpret a subject as a line of stats.
    let mut fields = bytes.strip_prefix(&[0])?.split(|&b| b == 0);
    let mut commits = Vec::<Commit>::new();
    for index in 0..MAX_COMMITS {
        let Some(hash) = fields.next() else { break };
        let (Ok(hash), Ok(timestamp)) = (
            std::str::from_utf8(hash),
            std::str::from_utf8(fields.next()?),
        ) else {
            return None;
        };
        if !valid_oid(hash) || hash.len() != head.len() || (index == 0 && hash != head) {
            return None;
        }
        let Ok(seconds) = timestamp.parse::<u32>() else {
            return None;
        };
        if !timestamp.bytes().all(|b| b.is_ascii_digit()) || seconds > 4_102_444_800 {
            return None;
        }
        let subject = fields.next()?;
        let stats = fields.next()?;
        let hash = &hash[..10];
        // Clock skew can put an ancestor after its child. Keep HEAD first
        // and avoid ambiguous short hashes in session attribution.
        if commits.last().is_some_and(|last| last.timestamp < seconds)
            || commits.iter().any(|c| c.hash == hash)
        {
            continue;
        }
        commits.push(Commit {
            hash: hash.to_owned(),
            timestamp: seconds,
            subject: safe_subject(subject),
            lines: parse_lines(stats),
            session: false,
        });
    }
    fields.next().is_none().then_some(commits)
}

fn safe_subject(bytes: &[u8]) -> String {
    // Check the entire title before truncation. A partial credential or path
    // must not leak just because its identifying suffix fell past the cap.
    static SUSPICIOUS: LazyLock<Result<regex::Regex, regex::Error>> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u{fffd}@/\\=]",
            r"|\b(?:https?:|www\.|mailto:|file:|localhost\b|[a-z0-9-]+\.[a-z]{2,}\b)",
            r"|(?:[0-9]{1,3}\.){3}[0-9]{1,3}|(?:[a-f0-9]{1,4}:){2}|::[a-f0-9]{1,4}\b",
            r"|\b(?:sk-|[srp]k_(?:live|test)_|jck_|gh[pousr]_|github_pat_|glpat-|npm_|xox[baprs]-|AKIA|ASIA[A-Z0-9]{8}|AIza|eyJ|ya29\.)",
            r"|(?:authorization|bearer|api[ _-]?key|token|secret|passw(?:or)?d|pwd|credentials?|cookie)\s*:",
            r"|(?:\bbearer|--(?:password|token|secret|api-key))\s+|-----BEGIN ",
        ))
    });
    // Never publish a title when the privacy filter is unavailable.
    let (Ok(title), Ok(filter)) = (std::str::from_utf8(bytes), SUSPICIOUS.as_ref()) else {
        return String::new();
    };
    let opaque_key = title
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '+'))
        .any(|word| word.len() >= 24 && word.bytes().any(|b| b.is_ascii_digit()));
    if opaque_key || filter.is_match(title) {
        return String::new();
    }
    let title = title.trim();
    title[..title.floor_char_boundary(MAX_SUBJECT_BYTES)]
        .trim_end()
        .to_owned()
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
                    branch = Some(match std::str::from_utf8(value) {
                        Ok("(detached)") => "HEAD",
                        Ok(name) if safe_branch(name) => name,
                        _ => return None,
                    });
                } else if let Some(value) = header.strip_prefix(b"branch.oid ") {
                    let Ok(value) = std::str::from_utf8(value) else {
                        return None;
                    };
                    oid = Some(value);
                } else if let Some(value) = header.strip_prefix(b"branch.ab +") {
                    let Ok(value) = std::str::from_utf8(value) else {
                        return None;
                    };
                    let (a, b) = value.split_once(" -")?;
                    let (Ok(a), Ok(b)) = (a.parse(), b.parse()) else {
                        return None;
                    };
                    (ahead, behind) = (a, b);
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
        s if valid_oid(s) => Some(s),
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
        commits: Vec::new(),
    };
    Some((summary, oid))
}

fn parse_lines(stats: &[u8]) -> Option<Lines> {
    let Ok(stats) = std::str::from_utf8(stats) else {
        return None;
    };
    let mut lines = Lines::default();
    if !stats.is_empty() {
        for field in stats.trim().split(", ") {
            let (n, kind) = field.split_once(' ')?;
            let Ok(n) = n.parse() else { return None };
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
