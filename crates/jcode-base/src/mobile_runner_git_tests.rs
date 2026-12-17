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
    assert!(parse_status(b"# branch.oid (initial)\0# branch.head main\x002 rename\0").is_none());
    assert!(parse_lines(" 1 file changed, 4294967296 insertions(+)").is_none());
}

#[test]
fn filenames_cannot_impersonate_status_headers_or_escape_the_wire() {
    let (summary, _) = parse_status(
        b"# branch.oid abcdef0123456789abcdef0123456789abcdef01\0# branch.head (detached)\0\
          # branch.ab +3 -2\0\
          2 R. rename\0# branch.head unsafe\0u UU conflict\0? \xff\n# branch.ab +0 -0\0",
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(summary).unwrap(),
        json!({
            "branch":"HEAD", "changed":2, "untracked":1, "ahead":3, "behind":2, "head":"abcdef0123"
        })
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

#[tokio::test]
async fn real_repo_counts_tracked_paths_and_head_lines_without_side_effects() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let run = |args: &[&str]| {
        let output = jcode_env::command("git")
            .current_dir(root)
            .env_clear()
            .env("PATH", jcode_env::var_os("PATH").unwrap())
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
    let tracked = root.join("private.txt");
    fs::write(&tracked, "old\nkept\n")?;
    run(&["add", "."]);
    run(&["commit", "-qm", "private subject"]);
    run(&["branch", "upstream"]);
    run(&["branch", "--set-upstream-to=upstream"]);
    run(&["commit", "--allow-empty", "-qm", "private second subject"]);
    let head = run(&["rev-parse", "HEAD"]);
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
    assert_eq!(
        serde_json::to_value(probe(root).await)?,
        json!({
            "branch":"topic/summary", "changed":1, "untracked":2, "ahead":1, "behind":0,
            "head": &head[..10], "added":2, "removed":1
        })
    );
    assert_eq!(fs::read(root.join(".git/index"))?, index);
    assert!(!root.join("ran-diff").exists() && !root.join("ran-textconv").exists());
    run(&["config", "filter.fixture.clean", "touch ran-filter"]);
    assert!(probe(root).await.is_none());
    fs::write(
        root.join(".git/config"),
        format!("[big]\nkey={}\n", "x".repeat(MAX_BYTES)),
    )?;
    assert!(git(root, &["config", "--get", "big.key"]).await.is_none());
    Ok(())
}
