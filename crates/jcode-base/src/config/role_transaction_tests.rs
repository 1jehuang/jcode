//! Real OS-process regression tests for the public role update API.
use super::Config;
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Child;
use std::time::Duration;

thread_local! {
    static BARRIER: RefCell<Option<(TcpStream, bool, bool)>> = const { RefCell::new(None) };
}

pub(super) fn loaded() {
    BARRIER.with(|barrier| {
        if let Some((stream, hold, _)) = barrier.borrow_mut().as_mut()
            && *hold
        {
            stream.write_all(b"LOADED\n").unwrap();
            let mut release = String::new();
            BufReader::new(stream).read_line(&mut release).unwrap();
            assert_eq!(release, "RELEASE\n");
        }
    });
}

pub(super) fn contended() {
    BARRIER.with(|barrier| {
        if let Some((stream, hold, notified)) = barrier.borrow_mut().as_mut()
            && !*hold
            && !*notified
        {
            stream.write_all(b"BLOCKED\n").unwrap();
            *notified = true;
        }
    });
}

#[test]
fn role_update_process_worker() {
    let Ok(address) = jcode_env::var("JCODE_ROLE_TEST_BARRIER") else {
        return;
    };
    let role = jcode_env::var("JCODE_ROLE_TEST_TARGET").unwrap();
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    BARRIER.with(|barrier| *barrier.borrow_mut() = Some((stream, role == "review", false)));
    Config::set_agent_model_default(&role, Some(&format!("server-{role}"))).unwrap();
}

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn worker(home: &std::path::Path, target: &str) -> (Worker, BufReader<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let child = jcode_env::command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "config::config_file::role_transaction_tests::role_update_process_worker",
            "--nocapture",
        ])
        .env("JCODE_HOME", home)
        .env_remove("JCODE_GLOBAL_HOME")
        .env("JCODE_ROLE_TEST_BARRIER", address.to_string())
        .env("JCODE_ROLE_TEST_TARGET", target)
        .spawn()
        .unwrap();
    let child = Worker(child);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(listener.accept());
    });
    let (stream, _) = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker must connect")
        .unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    (child, BufReader::new(stream))
}

#[test]
fn distinct_process_role_updates_preserve_both_roles() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "[display]\ncentered = false\n",
    )
    .unwrap();
    let (mut first, mut first_barrier) = worker(home.path(), "review");
    let mut signal = String::new();
    first_barrier.read_line(&mut signal).unwrap();
    assert_eq!(
        signal, "LOADED\n",
        "first process holds the lock after reading"
    );
    let (mut second, mut second_barrier) = worker(home.path(), "judge");
    signal.clear();
    second_barrier.read_line(&mut signal).unwrap();
    assert_eq!(
        signal, "BLOCKED\n",
        "second process must contest the transaction lock"
    );
    // Release only after observing real OS lock contention, not elapsed time.
    first_barrier.get_mut().write_all(b"RELEASE\n").unwrap();
    assert!(first.0.wait().unwrap().success());
    assert!(second.0.wait().unwrap().success());
    let saved: Config =
        toml::from_str(&std::fs::read_to_string(home.path().join("config.toml")).unwrap()).unwrap();
    assert_eq!(
        (
            saved.autoreview.model.as_deref(),
            saved.autojudge.model.as_deref()
        ),
        (Some("server-review"), Some("server-judge"))
    );
    assert!(!saved.display.centered);
    assert!(home.path().join("config.toml.lock").exists());
}

struct TestHome {
    directory: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
    previous_global: Option<std::ffi::OsString>,
}
impl TestHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = jcode_env::var_os("JCODE_HOME");
        let previous_global = jcode_env::var_os("JCODE_GLOBAL_HOME");
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::remove_var("JCODE_GLOBAL_HOME");
        Self {
            directory,
            previous,
            previous_global,
        }
    }
    fn path(&self) -> std::path::PathBuf {
        self.directory.path().join("config.toml")
    }
}
impl Drop for TestHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        match &self.previous_global {
            Some(value) => crate::env::set_var("JCODE_GLOBAL_HOME", value),
            None => crate::env::remove_var("JCODE_GLOBAL_HOME"),
        }
        Config::invalidate_cache();
    }
}

#[test]
fn role_test_home_preserves_inherited_global_config() {
    let _guard = crate::storage::lock_test_env();
    let caller = TestHome::new();
    let original = "[autoreview]\nmodel = 'caller'\n";
    std::fs::write(caller.path(), original).unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", caller.directory.path());
    {
        let _isolated = TestHome::new();
        Config::set_agent_model_default("review", Some("isolated")).unwrap();
    }
    assert_eq!(std::fs::read_to_string(caller.path()).unwrap(), original);
    assert_eq!(
        jcode_env::var_os("JCODE_GLOBAL_HOME").as_deref(),
        Some(caller.directory.path().as_os_str())
    );
}

fn assert_shared_role_read_error(shared_home: &std::path::Path) {
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    let original = "[agents]\nswarm_model = 'private-swarm'\nmemory_model = 'private-memory'\n[autoreview]\nmodel = 'private-review'\n[autojudge]\nmodel = 'private-judge'\n[ambient]\nmodel = 'private-ambient'\n[display]\ncentered = true\n";
    std::fs::write(home.path(), original).unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", shared_home);

    let loaded = Config::load();
    assert_eq!(
        [
            loaded.agents.swarm_model.as_deref(),
            loaded.agents.memory_model.as_deref(),
            loaded.autoreview.model.as_deref(),
            loaded.autojudge.model.as_deref(),
            loaded.ambient.model.as_deref(),
        ],
        [
            Some("private-swarm"),
            Some("private-memory"),
            Some("private-review"),
            Some("private-judge"),
            Some("private-ambient"),
        ],
        "read errors must retain every private role choice"
    );
    assert!(Config::load_strict().is_err());
    assert!(loaded.display.centered);
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);

    let empty = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", empty.path());
    assert!(
        Config::load_from_path(&empty.path().join("config.toml"))
            .unwrap()
            .is_none()
    );
    let absent = Config::load_strict().unwrap();
    assert_eq!(
        [
            absent.agents.swarm_model,
            absent.agents.memory_model,
            absent.autoreview.model,
            absent.autojudge.model,
            absent.ambient.model,
        ],
        [None, None, None, None, None],
        "a genuinely absent shared config still clears shared role overrides"
    );
    assert!(absent.display.centered);
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);
}

#[test]
fn shared_role_read_error_rejects_non_directory_home() {
    let directory = tempfile::tempdir().unwrap();
    let shared_home = directory.path().join("not-a-directory");
    std::fs::write(&shared_home, "keep this file").unwrap();
    assert_shared_role_read_error(&shared_home);
    assert_eq!(
        std::fs::read_to_string(shared_home).unwrap(),
        "keep this file"
    );
}

#[cfg(unix)]
#[test]
fn shared_role_read_error_rejects_unreadable_parent() {
    let directory = tempfile::tempdir().unwrap();
    let shared_home = directory.path().join("loop");
    std::os::unix::fs::symlink(&shared_home, &shared_home).unwrap();
    assert_shared_role_read_error(&shared_home);
}

#[test]
fn role_update_refuses_malformed_config_without_replacement() {
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    let original = "[autoreview\nmodel = 'keep-me'\n";
    std::fs::write(home.path(), original).unwrap();
    assert!(Config::set_agent_model_default("review", Some("new")).is_err());
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);
}

#[test]
fn role_update_rejects_unknown_target_without_replacement() {
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    let original = "[autoreview]\nmodel = 'keep-me'\n";
    std::fs::write(home.path(), original).unwrap();
    assert!(Config::set_agent_model_default("unknown", Some("new")).is_err());
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);
}

#[test]
fn role_update_trim_clear_and_inherit_preserve_distinct_roles() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    for role in ["swarm", "review", "judge", "memory", "ambient"] {
        Config::set_agent_model_default(role, Some("  inherit  ")).unwrap();
    }
    Config::set_agent_model_default("review", Some("   ")).unwrap();
    let saved = Config::load_strict().unwrap();
    assert_eq!(saved.autoreview.model, None);
    assert_eq!(
        (
            saved.agents.swarm_model.as_deref(),
            saved.autojudge.model.as_deref(),
            saved.agents.memory_model.as_deref(),
            saved.ambient.model.as_deref()
        ),
        (
            Some("inherit"),
            Some("inherit"),
            Some("inherit"),
            Some("inherit")
        )
    );
}

#[cfg(unix)]
#[test]
fn role_update_atomic_replacement_preserves_existing_permissions() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    std::fs::write(home.path(), "[autoreview]\nmodel = 'old'\n").unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o640)).unwrap();
    let old_file = std::fs::File::open(home.path()).unwrap();
    Config::set_agent_model_default("review", Some("new")).unwrap();
    let current = std::fs::metadata(home.path()).unwrap();
    assert_eq!(current.permissions().mode() & 0o777, 0o640);
    assert_ne!(current.ino(), old_file.metadata().unwrap().ino());
}

#[cfg(unix)]
#[test]
fn role_update_preserves_symlink_and_updates_managed_target() {
    use std::os::unix::fs::symlink;
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    let managed = tempfile::tempdir().unwrap();
    let target = managed.path().join("managed.toml");
    std::fs::write(&target, "[autoreview]\nmodel = 'old'\n").unwrap();
    symlink(&target, home.path()).unwrap();
    Config::set_agent_model_default("review", Some("new")).unwrap();
    assert!(home.path().is_symlink());
    let saved: Config = toml::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
    assert_eq!(saved.autoreview.model.as_deref(), Some("new"));
    assert!(managed.path().join("config.toml.lock").exists());
}

#[cfg(unix)]
#[test]
fn role_update_refuses_dangling_symlink_without_replacing_it() {
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    std::os::unix::fs::symlink(home.directory.path().join("missing.toml"), home.path()).unwrap();
    assert!(Config::set_agent_model_default("review", Some("new")).is_err());
    assert!(home.path().is_symlink());
}

#[test]
fn shared_agent_defaults_strict_load_reports_parse_errors() {
    let _guard = crate::storage::lock_test_env();
    let shared = tempfile::tempdir().unwrap();
    let home = TestHome::new();
    let original = "[agents]\nswarm_model = 'private'\n";
    std::fs::write(home.path(), original).unwrap();
    let shared_path = shared.path().join("config.toml");
    std::fs::write(&shared_path, "[agents\n").unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", shared.path());

    let error = Config::load_strict().expect_err("malformed shared defaults must be reported");
    assert!(error.to_string().contains("Failed to parse config file"));
    assert!(
        error
            .to_string()
            .contains(shared_path.to_string_lossy().as_ref())
    );
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);
    assert_eq!(std::fs::read_to_string(shared_path).unwrap(), "[agents\n");
}

#[test]
fn shared_agent_defaults_strict_load_reports_read_errors() {
    let _guard = crate::storage::lock_test_env();
    let shared = tempfile::tempdir().unwrap();
    let home = TestHome::new();
    let original = "[autoreview]\nmodel = 'private'\n";
    std::fs::write(home.path(), original).unwrap();
    let shared_path = shared.path().join("config.toml");
    std::fs::create_dir(&shared_path).unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", shared.path());

    let error = Config::load_strict().expect_err("unreadable shared defaults must be reported");
    assert!(error.to_string().contains("Failed to read config file"));
    assert!(
        error
            .to_string()
            .contains(shared_path.to_string_lossy().as_ref())
    );
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);
}

#[test]
fn shared_agent_defaults_ordinary_load_logs_error() {
    const CHILD: &str = "JCODE_SHARED_DEFAULTS_LOG_CHILD";
    if jcode_env::var_os(CHILD).is_some() {
        crate::logging::init();
        let config = Config::load();
        assert_eq!(config.agents.swarm_model.as_deref(), Some("private"));
        assert!(!config.display.centered);
        return;
    }
    let _guard = crate::storage::lock_test_env();
    let shared = tempfile::tempdir().unwrap();
    let home = TestHome::new();
    let original = "[agents]\nswarm_model = 'private'\n[display]\ncentered = false\n";
    std::fs::write(home.path(), original).unwrap();
    let shared_path = shared.path().join("config.toml");
    std::fs::write(&shared_path, "[agents\n").unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", shared.path());

    let status = jcode_env::command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "config::config_file::role_transaction_tests::shared_agent_defaults_ordinary_load_logs_error",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success());
    let log = std::fs::read_to_string(crate::logging::log_path().unwrap()).unwrap();
    assert!(
        log.contains("Failed to load shared agent defaults"),
        "{log}"
    );
    assert!(
        log.contains(shared_path.to_string_lossy().as_ref()),
        "{log}"
    );
    assert_eq!(std::fs::read_to_string(home.path()).unwrap(), original);
}
