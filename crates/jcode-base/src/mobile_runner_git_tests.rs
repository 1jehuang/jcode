use super::*;
use serde_json::json;
use std::fs;

#[test]
fn unsafe_branches_and_malformed_records_fail_closed() {
    assert!(safe_branch("topic/小さな変更"));
    assert!(safe_branch(&"é".repeat(64)));
    for name in [
        "",
        "/root",
        ".dot",
        "a//b",
        "a..b",
        "a b",
        "a\u{a0}b",
        "a\u{7f}b",
        "a@b",
        "a\\b",
        "a:b",
        "a=b",
        "a?b",
        "SK-private",
        "feat/JCK_token",
        "ghP_token/branch",
        "feat/GitHub_PaT_token",
        &"é".repeat(65),
    ] {
        let status = format!("# branch.oid (initial)\0# branch.head {name}\0");
        assert!(parse_status(status.as_bytes()).is_none(), "{name:?}");
    }
    assert!(parse_status(b"# branch.oid not-a-hash\0# branch.head main\0").is_none());
    assert!(parse_status(b"# branch.oid (initial)\0# branch.head \xff\0").is_none());
    for counts in ["+x -1", "+1 -x", "+4294967296 -0"] {
        let status = format!("# branch.oid (initial)\0# branch.head main\0# branch.ab {counts}\0");
        assert!(parse_status(status.as_bytes()).is_none(), "{counts}");
    }
    assert!(parse_status(b"# branch.oid (initial)\0# branch.head main\x002 rename\0").is_none());
    assert!(parse_lines(b" 1 file changed, 4294967296 insertions(+)").is_none());
}

#[test]
fn filenames_cannot_impersonate_status_headers_or_escape_the_wire() {
    let (summary, _) = parse_status(
        b"# branch.oid abcdef0123456789abcdef0123456789abcdef01\0# branch.head (detached)\0\
          # branch.ab +3 -2\0\
          2 R. rename\0# branch.head forged\0u UU conflict\0? \xff\n# branch.ab +0 -0\0",
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(summary).unwrap(),
        json!({
            "branch":"HEAD", "changed":2, "untracked":1, "ahead":3, "behind":2, "head":"abcdef0123"
        })
    );
}

#[test]
fn commit_titles_are_checked_before_utf8_truncation() {
    assert_eq!(
        safe_subject("  feat: 小さな変更  ".as_bytes()),
        "feat: 小さな変更"
    );
    assert_eq!(safe_subject("é".repeat(61).as_bytes()), "é".repeat(60));
    let prefix = "x".repeat(119);
    assert_eq!(safe_subject(format!("{prefix}界").as_bytes()), prefix);
    assert_eq!(safe_subject(b"oops \xff"), "");
    for text in [
        "fix\tissue",
        "fix\nissue",
        "\x1b[31mred",
        "a\u{202e}b",
        "\u{2066}title",
        "a\u{200b}b",
        "a\u{2028}b",
        "name@example.invalid",
        "https://example.invalid",
        "www.example.invalid",
        "http://192.0.2.1",
        "access 192.0.2.1",
        "[2001:db8::1]",
        "edit /home/user/file",
        "edit ../private",
        "edit C:\\Users\\me",
        "open ~/private",
        "use sk-private",
        "use sk_live_private",
        "set --token confidential",
        "rotate 0123456789abcdef0123456789abcdef",
        "fix JCK_private",
        "Fix GhP_token",
        "github_PAT_private",
        "AKIAEXAMPLEKEY",
        "glpat-hidden",
        "xoxb-hidden",
        "Authorization: Basic secret",
        "Bearer xyz",
        "api_key: secret",
        "password=secret",
        "db_token:secret",
        "-----BEGIN PRIVATE KEY-----",
        &format!("{prefix}secret@example.invalid"),
    ] {
        assert_eq!(safe_subject(text.as_bytes()), "", "{text:?}");
    }
}

#[test]
fn log_parser_requires_pinned_complete_bounded_records() {
    let head = "a".repeat(40);
    let record = |hash: &str, time: &str| format!("\0{hash}\0{time}\0subject\0");
    for time in ["", "-1", "+1", "4102444801", "4294967296", "NaN"] {
        assert!(parse_commits(record(&head, time).as_bytes(), &head).is_none());
    }
    for hash in [
        "a".repeat(10),
        "b".repeat(40),
        "a".repeat(64),
        "A".repeat(40),
    ] {
        assert!(parse_commits(record(&hash, "1").as_bytes(), &head).is_none());
    }
    let first = record(&head, "8");
    assert!(parse_commits(first.trim_end_matches('\0').as_bytes(), &head).is_none());
    assert!(parse_commits(first.repeat(MAX_COMMITS + 1).as_bytes(), &head).is_none());
    // Invalid optional statistics do not invalidate an otherwise verified commit.
    let wire = [first.as_bytes(), b"\xff"].concat();
    let commits = parse_commits(&wire, &head).unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].lines, None);
    let sha256 = "b".repeat(64);
    let wire = format!(
        "\0{sha256}\x004102444800\0sk-private\0 1 file changed, 4294967296 insertions(+)\n"
    );
    let commits = parse_commits(wire.as_bytes(), &sha256).unwrap();
    assert_eq!(
        serde_json::to_value(commits).unwrap(),
        json!([
            {"hash":"bbbbbbbbbb", "subject":"", "timestamp":4102444800_u32}
        ])
    );

    // Duplicate abbreviations and ancestors with skewed clocks can't
    // displace HEAD or break descending order. Ties are valid.
    let wire = [
        first.clone(),
        first,
        record(&"b".repeat(40), "9"),
        record(&"c".repeat(40), "8"),
        record(&"d".repeat(40), "0"),
    ]
    .concat();
    let commits = parse_commits(wire.as_bytes(), &head).unwrap();
    assert_eq!(
        commits.iter().map(|c| c.timestamp).collect::<Vec<_>>(),
        [8, 8, 0]
    );
}

#[tokio::test]
async fn cache_reserves_once_keeps_fresh_results_and_expires_old_ones() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    // No yield: a cold heartbeat reserves the slot but never awaits Git.
    assert!(cached(path).is_none());
    let requested = CACHE.lock().unwrap()[path].requested;
    assert!(cached(path).is_none());
    assert_eq!(CACHE.lock().unwrap()[path].requested, requested);
    let (summary, _) = parse_status(b"# branch.oid (initial)\0# branch.head topic\0").unwrap();
    CACHE.lock().unwrap().get_mut(path).unwrap().sample = Some((requested, summary.clone()));
    assert_eq!(cached(path), Some(summary.clone()));
    CACHE.lock().unwrap().get_mut(path).unwrap().sample = Some((requested - EXPIRE, summary));
    assert!(cached(path).is_none());
}

fn fixture_repo(root: &Path) -> impl Fn(&[&str]) -> String + '_ {
    let run = move |args: &[&str]| {
        let output = jcode_env::command("git")
            .current_dir(root)
            .env_clear()
            .env("PATH", jcode_env::var_os("PATH").unwrap())
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["init", "-q", "-b", "topic/summary"]);
    run
}

#[tokio::test]
async fn real_repo_counts_tracked_paths_and_head_lines_without_side_effects() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let run = fixture_repo(root);
    let tracked = root.join("private.txt");
    fs::write(&tracked, "initial\nkept\n")?;
    run(&["add", "."]);
    run(&["commit", "-qm", "Seed files", "-m", "private body"]);
    let initial = run(&["rev-parse", "HEAD"]);
    run(&["branch", "upstream"]);
    run(&["branch", "--set-upstream-to=upstream"]);
    fs::write(&tracked, "old\nkept\n")?;
    run(&["commit", "-aqm", "Fix sk-private"]);
    let head = run(&["rev-parse", "HEAD"]);
    run(&["notes", "add", "-m", "private note"]);
    run(&["config", "log.showSignature", "true"]);
    fs::write(&tracked, "staged\nkept\n")?;
    run(&["add", "."]);
    fs::write(&tracked, "staged\nkept\nunstaged\n")?;
    fs::create_dir(root.join("nested"))?;
    fs::write(root.join("nested/a"), "not part of diff\n")?;
    fs::write(root.join("nested/b"), "nor this\n")?;
    fs::write(root.join(".git/info/attributes"), "*.txt diff=fixture\n")?;
    run(&["config", "diff.fixture.textconv", "touch ran-textconv"]);
    run(&["config", "diff.external", "touch ran-diff"]);
    let index = fs::read(root.join(".git/index"))?;
    let summary = probe(root).await.unwrap();
    assert_eq!(
        serde_json::to_value(&summary)?,
        json!({
            "branch":"topic/summary", "changed":1, "untracked":2, "ahead":1, "behind":0,
            "head": &head[..10], "added":2, "removed":1,
            "commits":[
                {"hash":&head[..10], "subject":"", "timestamp":1700000000, "added":1, "removed":1},
                {"hash":&initial[..10], "subject":"Seed files", "timestamp":1700000000, "added":2, "removed":0}
            ]
        })
    );
    let mut marked = summary.clone();
    marked.mark_session(|hash| hash == &head[..10]);
    let wire = serde_json::to_value(&marked)?;
    assert_eq!(wire["commits"][0]["session"], true);
    assert!(wire["commits"][1].get("session").is_none());
    marked.mark_session(|_| false);
    assert_eq!(marked, summary);
    assert_eq!(fs::read(root.join(".git/index"))?, index);
    assert!(!root.join("ran-diff").exists() && !root.join("ran-textconv").exists());
    run(&["config", "log.date", "invalid-date-format"]);
    let mut without_history = summary;
    without_history.commits.clear();
    assert_eq!(probe(root).await, Some(without_history));
    run(&["config", "filter.fixture.clean", "touch ran-filter"]);
    assert!(probe(root).await.is_none());
    fs::write(
        root.join(".git/config"),
        format!("[big]\nkey={}\n", "x".repeat(MAX_BYTES)),
    )?;
    assert!(git(root, &["config", "--get", "big.key"]).await.is_err());
    Ok(())
}

#[tokio::test]
async fn real_log_is_capped_and_pinned_even_if_head_moves() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let run = fixture_repo(root);
    let initial = serde_json::to_value(probe(root).await.unwrap())?;
    assert!(initial.get("head").is_none() && initial.get("commits").is_none());
    for i in 0..=MAX_COMMITS {
        run(&["commit", "--allow-empty", "-qm", &format!("Sample {i}")]);
    }
    let (_, oid) = probe_status(root).await.unwrap();
    let oid = oid.unwrap();
    run(&["commit", "--allow-empty", "-qm", "Subsequent change"]);
    let commits = recent_commits(root, &oid).await.unwrap();
    assert_eq!(commits.len(), 10);
    assert_eq!(commits[0].hash, &oid[..10]);
    assert_eq!(commits[0].subject, "Sample 10");
    assert_eq!(commits[0].lines, Some(Lines::default()));
    assert_eq!(commits[9].subject, "Sample 1");
    Ok(())
}
