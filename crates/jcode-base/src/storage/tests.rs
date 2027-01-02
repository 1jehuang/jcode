use super::*;

#[cfg(unix)]
#[test]
fn harden_secret_file_permissions_sets_owner_only_modes() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().expect("create temp dir");
    let secret_dir = dir.path().join("jcode");
    std::fs::create_dir_all(&secret_dir).expect("create secret dir");

    let secret_file = secret_dir.join("openrouter.env");
    std::fs::write(&secret_file, "OPENROUTER_API_KEY=sk-or-v1-test\n").expect("write secret file");

    std::fs::set_permissions(&secret_dir, std::fs::Permissions::from_mode(0o755))
        .expect("set initial dir perms");
    std::fs::set_permissions(&secret_file, std::fs::Permissions::from_mode(0o644))
        .expect("set initial file perms");

    harden_secret_file_permissions(&secret_file);

    let dir_mode = std::fs::metadata(&secret_dir)
        .expect("stat dir")
        .permissions()
        .mode()
        & 0o777;
    let file_mode = std::fs::metadata(&secret_file)
        .expect("stat file")
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(dir_mode, 0o700);
    assert_eq!(file_mode, 0o600);
}

#[test]
fn user_home_path_uses_external_dir_under_jcode_home() {
    let _guard = lock_test_env();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let temp = tempfile::TempDir::new().expect("create temp dir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let resolved = user_home_path(".codex/auth.json").expect("resolve user home path");
    assert_eq!(
        resolved,
        temp.path()
            .join("external")
            .join(".codex")
            .join("auth.json")
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn shared_test_env_lock_timeout_defaults_and_parses_override() {
    assert_eq!(test_env_lock_timeout_from(None), Duration::from_secs(300));
    assert_eq!(
        test_env_lock_timeout_from(Some("45")),
        Duration::from_secs(45)
    );
    assert_eq!(
        test_env_lock_timeout_from(Some(" 7 ")),
        Duration::from_secs(7)
    );
    assert_eq!(
        test_env_lock_timeout_from(Some("0")),
        Duration::from_secs(0)
    );
    assert_eq!(
        test_env_lock_timeout_from(Some("not-a-number")),
        Duration::from_secs(300)
    );
}

#[test]
fn a_contended_env_lock_is_acquired_once_the_holder_releases() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let guard = lock_test_env();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let _guard = lock_test_env();
        done_tx.send(()).unwrap();
    });

    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("waiter started");
    assert!(
        done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "lock must remain held until the holder releases it"
    );
    drop(guard);
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("waiter acquires the lock after the holder releases it");
    waiter.join().expect("waiter thread joined");
}

#[test]
fn re_entering_the_env_lock_is_reported_instead_of_hanging() {
    let outer = lock_test_env();
    let started = Instant::now();
    let result = std::panic::catch_unwind(|| {
        let _inner = lock_test_env();
    });
    let elapsed = started.elapsed();
    drop(outer);

    let panic = result.expect_err("re-entrant acquisition must panic");
    let message = panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()))
        .expect("panic payload should be a string");
    assert!(message.contains("Re-entrant"), "{message}");
    assert!(
        elapsed < Duration::from_secs(2),
        "re-entrant detection took {elapsed:?}"
    );
}

#[test]
fn try_lock_test_env_records_the_current_holder() {
    let started = Instant::now();
    let guard = loop {
        if let Some(guard) = try_lock_test_env() {
            break guard;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "test-env lock did not become free"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(try_lock_test_env().is_none(), "lock is already held");
    let holder = test_env_lock_holder().expect("holder recorded");
    assert_eq!(holder.id, std::thread::current().id());
    drop(guard);
}

#[cfg(unix)]
#[test]
fn validate_external_auth_file_rejects_symlink() {
    use std::os::unix::fs as unix_fs;

    let dir = tempfile::TempDir::new().expect("create temp dir");
    let target = dir.path().join("auth.json");
    let link = dir.path().join("auth-link.json");
    std::fs::write(&target, "{}\n").expect("write target");
    unix_fs::symlink(&target, &link).expect("create symlink");

    let err = validate_external_auth_file(&link).expect_err("symlink should be rejected");
    assert!(err.to_string().contains("symlink"));
}

#[test]
fn app_config_dir_uses_jcode_home_when_set() {
    let _guard = lock_test_env();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let temp = tempfile::TempDir::new().expect("create temp dir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let resolved = app_config_dir().expect("resolve app config dir");
    assert_eq!(resolved, temp.path().join("config").join("jcode"));

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn upsert_env_file_value_writes_replaces_and_removes_entries() {
    let dir = tempfile::TempDir::new().expect("create temp dir");
    let file = dir.path().join("test.env");

    upsert_env_file_value(&file, "API_KEY", Some("one")).expect("write initial env value");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read env file"),
        "API_KEY=one\n"
    );

    upsert_env_file_value(&file, "OTHER", Some("two")).expect("append second value");
    upsert_env_file_value(&file, "API_KEY", Some("updated")).expect("replace existing value");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read env file after replace"),
        "API_KEY=updated\nOTHER=two\n"
    );

    upsert_env_file_value(&file, "API_KEY", None).expect("remove env value");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read env file after remove"),
        "OTHER=two\n"
    );
}

#[cfg(unix)]
#[test]
fn write_text_secret_sets_owner_only_modes() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().expect("create temp dir");
    let file = dir.path().join("secret.env");

    write_text_secret(&file, "SECRET=value\n").expect("write secret text");

    let dir_mode = std::fs::metadata(dir.path())
        .expect("stat dir")
        .permissions()
        .mode()
        & 0o777;
    let file_mode = std::fs::metadata(&file)
        .expect("stat file")
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(dir_mode, 0o700);
    assert_eq!(file_mode, 0o600);
}
