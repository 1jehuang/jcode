use super::*;
use crate::session::SessionCounts;

#[test]
fn cached_title_skips_unchanged_refreshes_and_applies_changes() {
    let previous = std::cell::RefCell::new(None);
    let mut applied = Vec::new();
    for title in ["0/0", "0/0", "0/2", "0/2", "1/2", "0/2"] {
        update_title_if_changed(&previous, title.to_owned(), |title| {
            applied.push(title.to_owned());
        });
    }
    assert_eq!(applied, ["0/0", "0/2", "1/2", "0/2"]);
}

#[test]
fn cached_titles_are_independent() {
    let title = std::cell::RefCell::new(None);
    let summary = std::cell::RefCell::new(None);
    let mut updates = 0;
    update_title_if_changed(&title, "idle".to_owned(), |_| updates += 1);
    update_title_if_changed(&summary, "idle".to_owned(), |_| updates += 1);
    assert_eq!(updates, 2);
}

#[test]
fn title_no_sessions_remains_visible_without_an_icon() {
    let title = format_menubar_title(SessionCounts {
        total: 0,
        streaming: 0,
    });
    assert_eq!(title, "0/0");
}

#[test]
fn title_idle_shows_zero_streaming_and_total() {
    let title = format_menubar_title(SessionCounts {
        total: 5,
        streaming: 0,
    });
    assert_eq!(title, "0/5");
}

#[test]
fn title_streaming_shows_compact_ratio() {
    let title = format_menubar_title(SessionCounts {
        total: 7,
        streaming: 2,
    });
    assert_eq!(title, "2/7");
}

#[test]
fn summary_pluralizes_sessions() {
    assert_eq!(
        format_menubar_summary(SessionCounts {
            total: 1,
            streaming: 0,
        }),
        "0 streaming · 1 session running"
    );
    assert_eq!(
        format_menubar_summary(SessionCounts {
            total: 3,
            streaming: 1,
        }),
        "1 streaming · 3 sessions running"
    );
}

#[test]
fn session_menu_item_title_uses_meaningful_title_instead_of_animal_name() {
    let session_id = "session_buffalo_1781229104969_6d487ff77287de4f";
    assert_eq!(
        format_session_menu_item_title_with_display(session_id, Some("Improve menu labels"), false),
        "🐃 Improve menu labels"
    );
    assert_eq!(
        format_session_menu_item_title_with_display(session_id, Some("Improve menu labels"), true),
        "🐃 Improve menu labels · streaming"
    );
}

#[test]
fn session_menu_item_title_is_icon_only_without_meaningful_title() {
    let session_id = "session_buffalo_1781229104969_6d487ff77287de4f";
    assert_eq!(
        format_session_menu_item_title_with_display(session_id, None, false),
        "🐃"
    );
    assert_eq!(
        format_session_menu_item_title_with_display("weird-id", None, false),
        "💫"
    );
}

#[test]
fn session_menu_item_title_loads_persisted_todo_title() {
    let _guard = crate::storage::lock_test_env();
    let previous_home = jcode_env::var_os("JCODE_HOME");
    let temp = tempfile::tempdir().expect("create temporary JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let session_id = "session_buffalo_1781229104969_6d487ff77287de4f";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("Generated session title".to_string()),
    );
    session.save().expect("save session");
    crate::todo::save_todos(
        session_id,
        &[crate::todo::TodoItem {
            content: "Use todo context in the menu bar".to_string(),
            status: "in_progress".to_string(),
            priority: "high".to_string(),
            id: "menubar-label".to_string(),
            group: Some("Meaningful menu labels".to_string()),
            lane_after: None,
            lane_owner: None,
            confidence: Some(crate::todo::ConfidenceState::Plausible),
            completion_confidence: None,
            confidence_history: Vec::new(),
            blocked_by: Vec::new(),
            requires_user_auth: None,
            waiting_reason: None,
            waiting_on: Vec::new(),
            assigned_to: None,
            stage: None,
            details: None,
        }],
    )
    .expect("save todos");

    assert_eq!(
        format_session_menu_item_title(session_id, false),
        "🐃 Meaningful menu labels"
    );

    if let Some(previous_home) = previous_home {
        crate::env::set_var("JCODE_HOME", previous_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn menu_presence_includes_only_user_root_sessions() {
    let _guard = crate::storage::lock_test_env();
    let previous_home = jcode_env::var_os("JCODE_HOME");
    let temp = tempfile::tempdir().expect("create temporary JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let mut root = crate::session::Session::create_with_id(
        "session_fox_root".to_string(),
        None,
        Some("Root work".to_string()),
    );
    root.mark_active();
    root.save().expect("save root session");

    let mut debug = crate::session::Session::create_with_id(
        "session_owl_debug".to_string(),
        None,
        Some("Internal worker".to_string()),
    );
    debug.set_debug(true);
    debug.mark_active();
    debug.save().expect("save debug session");

    let mut child = crate::session::Session::create_with_id(
        "session_bear_child".to_string(),
        Some(root.id.clone()),
        Some("Child work".to_string()),
    );
    child.mark_active();
    child.save().expect("save child session");

    let visible = user_root_session_presence();
    assert_eq!(
        visible
            .iter()
            .map(|presence| presence.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["session_fox_root"]
    );
    assert_eq!(counts_for_presence(&visible).total, 1);

    root.mark_closed();
    debug.mark_closed();
    child.mark_closed();
    if let Some(previous_home) = previous_home {
        crate::env::set_var("JCODE_HOME", previous_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn counts_report_serializes_to_json() {
    let report = CountsReport::from(SessionCounts {
        total: 4,
        streaming: 2,
    });
    let json = serde_json::to_string(&report).unwrap();
    assert_eq!(json, r#"{"total":4,"streaming":2}"#);
}

#[cfg(unix)]
#[test]
fn menubar_sandbox_detection() {
    use std::ffi::OsStr;
    use std::path::Path;

    let real = Path::new("/Users/me");
    let home = Some(OsStr::new("/Users/me"));

    // Real user, no override: not a sandbox -> owns the menu bar.
    assert!(!is_menubar_sandbox(false, false, None, home, Some(real)));
    assert!(!is_menubar_sandbox(false, false, None, None, Some(real)));
    // Override equal to the real home is still the real user.
    assert!(!is_menubar_sandbox(
        false,
        false,
        Some(OsStr::new("/Users/me/.jcode")),
        home,
        Some(real),
    ));

    // Explicit test/temp markers force sandbox regardless of home.
    assert!(is_menubar_sandbox(true, false, None, home, Some(real)));
    assert!(is_menubar_sandbox(false, true, None, home, Some(real)));

    // A throwaway sandbox home (e2e / self-dev / onboarding) is a sandbox.
    assert!(is_menubar_sandbox(
        false,
        false,
        Some(OsStr::new("/private/tmp/jcode-e2e-home-xyz")),
        home,
        Some(real),
    ));

    // No discoverable real home: any explicit override is treated as sandbox.
    assert!(is_menubar_sandbox(
        false,
        false,
        Some(OsStr::new("/private/tmp/jcode-e2e-home-xyz")),
        home,
        None,
    ));
}

#[cfg(unix)]
#[test]
fn menubar_sandbox_detects_consistent_home_override() {
    use std::path::Path;

    // HOME and JCODE_HOME both overridden consistently (the harness case
    // that produced duplicate status items) must be a sandbox.
    let tmp = tempfile::tempdir().unwrap();
    let fake_home = tmp.path().join("home");
    std::fs::create_dir_all(fake_home.join(".jcode")).unwrap();
    let real = Path::new("/Users/me");
    assert!(is_menubar_sandbox(
        false,
        false,
        Some(fake_home.join(".jcode").as_os_str()),
        Some(fake_home.as_os_str()),
        Some(real),
    ));
    // Foreign HOME with no JCODE_HOME override is also a sandbox.
    assert!(is_menubar_sandbox(
        false,
        false,
        None,
        Some(fake_home.as_os_str()),
        Some(real),
    ));
}

#[cfg(unix)]
#[test]
fn menubar_sandbox_accepts_symlinked_real_home() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(real.join(".jcode")).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(!is_menubar_sandbox(
        false,
        false,
        Some(link.join(".jcode").as_os_str()),
        Some(link.as_os_str()),
        Some(&real),
    ));
}

#[cfg(unix)]
#[test]
fn menubar_sandbox_fails_closed_without_passwd_home() {
    use std::ffi::OsStr;
    // passwd lookup failed (real_home == None): always a sandbox, with or
    // without HOME / JCODE_HOME overrides, so no helper and no lock split.
    assert!(is_menubar_sandbox(false, false, None, None, None));
    assert!(is_menubar_sandbox(
        false,
        false,
        None,
        Some(OsStr::new("/tmp/x")),
        None
    ));
    assert!(is_menubar_sandbox(
        false,
        false,
        Some(OsStr::new("/tmp/x/.jcode")),
        Some(OsStr::new("/tmp/x")),
        None,
    ));
}

#[test]
fn menubar_helper_pids_matches_only_exact_menubar_argv() {
    let ps = "  100 /Users/me/.local/bin/jcode menubar\n\
              101 /Users/me/.jcode/builds/versions/1.2/jcode menubar\n\
              102 /Users/me/.local/bin/jcode serve\n\
              103 /Users/me/.local/bin/jcode menubar --x\n\
              104 /usr/bin/vim menubar\n\
              105 /Users/me/.local/bin/jcode menubar\n\
              106 /Applications/Jcode.app/Contents/MacOS/jcode menubar\n\
              107 /Applications/Jcode.app/Contents/MacOS/jcode menubar --ensure\n\
              junk\n";
    assert_eq!(menubar_helper_pids(ps, 105), vec![100, 101, 106]);
}

#[cfg(unix)]
const PASSWD_PROBE_ENV: &str = "JCODE_MENUBAR_PASSWD_PROBE";

#[cfg(unix)]
#[test]
fn passwd_home_probe_child() {
    use std::os::unix::ffi::OsStrExt;
    let Some(output) = jcode_env::var_os(PASSWD_PROBE_ENV) else {
        return;
    };
    let home = if jcode_env::var_os("HOME").is_none() {
        // Without HOME, the standard library independently looks up the user's home.
        std::env::home_dir().expect("system home")
    } else {
        passwd_home_dir().expect("passwd home")
    };
    std::fs::write(output, home.as_os_str().as_bytes()).unwrap();
}

#[cfg(unix)]
#[test]
fn passwd_home_matches_getpwuid_and_ignores_home_env() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let probe = |name: &str, home: Option<&std::path::Path>| {
        let result = tmp.path().join(name);
        let mut cmd = jcode_env::command(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "cli::commands::menubar::tests::passwd_home_probe_child",
        ])
        .env(PASSWD_PROBE_ENV, &result);
        if let Some(home) = home {
            cmd.env("HOME", home);
        } else {
            cmd.env_remove("HOME");
        }
        let output = cmd.output().expect("spawn probe");
        assert!(output.status.success(), "probe failed: {output:?}");
        let bytes = std::fs::read(result).expect("probe wrote home");
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&bytes))
    };
    let expected = probe("oracle", None);
    assert_eq!(
        passwd_home_dir_for_uid(jcode_sys::getuid()).expect("passwd home"),
        expected
    );
    assert_ne!(tmp.path(), expected);
    assert_eq!(probe("actual", Some(tmp.path())), expected);
}
