use jcode_build_support::{SelfDevRelease, current_source_state, linux_prerelease_candidate};
use jcode_env::EnvVarGuard;
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Mutex};

const ORIGIN: &str = "https://github.com/1jehuang/jcode.git";
const BUILD: &str = "selfdev-build-0123456789abcdef0123456789abcdef";
const EVENT: &str = "selfdev-0123456789abcdef0123456789abcdef";

fn git(repo: &Path, args: &[&str]) {
    let out = jcode_env::command("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn with_repo(test: impl FnOnce(&Path, &Path)) {
    static ENV: Mutex<()> = Mutex::new(());
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let _home = EnvVarGuard::set("JCODE_HOME", home);
    let _test = EnvVarGuard::remove("JCODE_TEST_SESSION");
    let _global = EnvVarGuard::set("GIT_CONFIG_GLOBAL", home.join("global.gitconfig"));
    let _system = EnvVarGuard::set("GIT_CONFIG_NOSYSTEM", "1");
    let _offline = EnvVarGuard::set("GIT_ALLOW_PROTOCOL", "");
    let repo = home.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-b", "master"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.org"]);
    git(
        &repo,
        &["commit", "--allow-empty", "-m", "private commit message"],
    );
    git(&repo, &["remote", "add", "origin", ORIGIN]);
    test(&repo, home);
}

#[test]
fn patch_requires_local_opt_in_and_exact_canonical_origin_and_takes_precedence() {
    with_repo(|repo, home| {
        let source = current_source_state(repo).unwrap();
        let candidate = || SelfDevRelease::candidate(repo, &source);
        fs::write(
            home.join("global.gitconfig"),
            "[jcode]\n autoPatchRelease = true\n",
        )
        .unwrap();
        assert!(candidate().is_none());
        git(repo, &["config", "jcode.linuxPrerelease", "true"]);
        assert!(linux_prerelease_candidate(repo, &source));
        git(repo, &["config", "jcode.autoPatchRelease", "true"]);
        for origin in [
            ORIGIN,
            "git@github.com:1jehuang/jcode",
            "ssh://git@github.com/1jehuang/jcode.git",
        ] {
            git(repo, &["remote", "set-url", "origin", origin]);
            assert!(candidate().is_some());
            assert!(!linux_prerelease_candidate(repo, &source));
        }
        for fork in [
            "https://github.com/fork/jcode.git",
            "https://example.org/1jehuang/jcode.git",
            "git@github.com:1jehuang/jcode-dev.git",
            "https://github.com/1jehuang/jcode.git ",
        ] {
            git(repo, &["remote", "set-url", "origin", fork]);
            assert!(candidate().is_none(), "{fork:?}");
        }
        git(repo, &["remote", "set-url", "origin", ORIGIN]);
        git(
            repo,
            &[
                "config",
                "url.https://example.org/.insteadOf",
                "https://github.com/",
            ],
        );
        assert!(candidate().is_none());
        git(repo, &["remote", "remove", "origin"]);
        assert!(candidate().is_none());
        assert!(!home.join("patch-releases").exists());
    });
}

#[test]
fn only_successful_master_builds_remain_eligible_at_dispatch() {
    with_repo(|repo, home| {
        git(repo, &["config", "jcode.autoPatchRelease", "true"]);
        let source = current_source_state(repo).unwrap();
        let candidate = || SelfDevRelease::candidate(repo, &source);
        {
            let _test = EnvVarGuard::set("JCODE_TEST_SESSION", "1");
            assert!(candidate().is_none());
        }
        let before_switch = candidate().unwrap();
        git(repo, &["checkout", "-b", "feature"]);
        assert!(candidate().is_none());
        assert!(
            before_switch
                .dispatch_success(BUILD, None)
                .contains("skipped")
        );
        git(repo, &["checkout", "--detach", "HEAD"]);
        assert!(candidate().is_none());
        git(repo, &["checkout", "master"]);
        let before_commit = candidate().unwrap();
        git(repo, &["commit", "--allow-empty", "-m", "new revision"]);
        assert!(candidate().is_none());
        assert!(
            before_commit
                .dispatch_success(BUILD, None)
                .contains("skipped")
        );
        assert!(!home.join("patch-releases").exists());
    });
}

#[test]
fn queues_only_the_commit_and_public_notes_once_per_real_build_even_when_ahead() {
    with_repo(|repo, home| {
        git(repo, &["config", "jcode.autoPatchRelease", "true"]);
        git(repo, &["update-ref", "refs/remotes/origin/master", "HEAD"]);
        git(repo, &["commit", "--allow-empty", "-m", "ahead of origin"]);
        fs::write(repo.join("private.txt"), "private local edit").unwrap();
        let source = current_source_state(repo).unwrap();
        assert!(source.dirty);
        let candidate = || SelfDevRelease::candidate(repo, &source).unwrap();
        let release = candidate();
        let events = home.join("patch-releases/events");
        assert!(!events.exists(), "starting a build is not a success event");
        let notes = "Explicit public notes\n$(not a command)";
        let start = chrono::Utc::now().timestamp_micros();
        let receipt = release.dispatch_success(BUILD, Some(notes));
        assert!(
            receipt.contains(EVENT)
                && receipt.contains("Push")
                && receipt.contains("asynchronously")
        );
        let path = events.join(format!("{EVENT}.json"));
        let original = fs::read(&path).unwrap();
        let event: Value = serde_json::from_slice(&original).unwrap();
        let created = event["created_us"].as_i64().unwrap();
        assert!((start..=chrono::Utc::now().timestamp_micros()).contains(&created));
        assert_eq!(
            event,
            json!({
                "id": EVENT, "kind": "selfdev", "revision": source.full_hash,
                "created_us": created, "notes": notes,
            })
        );
        assert_eq!(candidate().dispatch_success(BUILD, Some(notes)), receipt);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(&events).unwrap().count(), 1);

        // An independent CLI build at the same SHA is a new event even if the
        // remote tracking ref changes while the build is running.
        let cli = candidate();
        git(repo, &["update-ref", "refs/remotes/origin/master", "HEAD"]);
        let uuid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(cli.dispatch_success(uuid, None).contains(uuid));
        let second: Value =
            serde_json::from_slice(&fs::read(events.join(format!("selfdev-{uuid}.json"))).unwrap())
                .unwrap();
        assert_eq!(second["notes"], "");
        assert_eq!(second["revision"], source.full_hash);
        assert_eq!(fs::read_dir(&events).unwrap().count(), 2);
        assert!(!home.join("logs").exists(), "no snapshot dispatch");
    });
}

#[test]
fn concurrent_dispatch_for_one_request_publishes_only_one_document() {
    with_repo(|repo, home| {
        git(repo, &["config", "jcode.autoPatchRelease", "true"]);
        let source = current_source_state(repo).unwrap();
        let dispatch = || {
            SelfDevRelease::candidate(repo, &source)
                .unwrap()
                .dispatch_success(BUILD, None)
        };
        std::thread::scope(|scope| {
            let retry = scope.spawn(dispatch);
            let receipt = dispatch();
            assert!(receipt.contains("Queued patch release"));
            assert_eq!(retry.join().unwrap(), receipt);
        });
        let events = home.join("patch-releases/events");
        let bytes = fs::read(events.join(format!("{EVENT}.json"))).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["id"],
            EVENT
        );
        assert_eq!(fs::read_dir(&events).unwrap().count(), 1);
    });
}

#[test]
fn queue_errors_are_visible_and_conflicting_files_are_never_overwritten() {
    with_repo(|repo, home| {
        git(repo, &["config", "jcode.autoPatchRelease", "true"]);
        let source = current_source_state(repo).unwrap();
        let dispatch = |id| {
            SelfDevRelease::candidate(repo, &source)
                .unwrap()
                .dispatch_success(id, None)
        };
        assert!(dispatch("../escape").contains("invalid selfdev build ID"));
        let events = home.join("patch-releases/events");
        fs::create_dir(events.parent().unwrap()).unwrap();
        fs::write(&events, b"blocked").unwrap();
        assert!(dispatch(BUILD).contains("Could not queue patch release"));
        fs::remove_file(&events).unwrap();
        fs::create_dir(&events).unwrap();
        let path = events.join(format!("{EVENT}.json"));
        fs::write(&path, b"{}").unwrap();
        assert!(dispatch(BUILD).contains("conflicting event"));
        assert_eq!(fs::read(path).unwrap(), b"{}");
        assert_eq!(fs::read_dir(&events).unwrap().count(), 1);
    });
}
