//! Purpose: Exercise independent process setters and migrations under observed OS lock contention.
//! Invariants: Child homes are isolated and barrier messages establish real lock contention before the first writer is released.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/role_transaction_tests.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_migrations.rs
//! ├── crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: toml [test]
use super::Config;
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command};
use std::time::Duration;

thread_local! {
    static BARRIER: RefCell<Option<(TcpStream, bool, bool)>> = const { RefCell::new(None) };
}

pub(super) fn loaded() {
    BARRIER.with(|barrier| {
        if let Some((stream, hold, notified)) = barrier.borrow_mut().as_mut()
            && *hold
            && !*notified
        {
            *notified = true;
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
    let Ok(address) = std::env::var("JCODE_ROLE_TEST_BARRIER") else {
        return;
    };
    let role = std::env::var("JCODE_ROLE_TEST_TARGET").unwrap();
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    BARRIER.with(|barrier| {
        *barrier.borrow_mut() = Some((
            stream,
            matches!(role.as_str(), "review" | "effort" | "migration"),
            false,
        ))
    });
    match role.as_str() {
        "effort" => Config::set_openai_reasoning_effort(Some("high")).unwrap(),
        "display" => Config::set_display_centered(true).unwrap(),
        "migration" => {
            assert!(Config::migrate_idle_animation_off_once());
        }
        _ => Config::set_agent_model_default(&role, Some(&format!("server-{role}"))).unwrap(),
    }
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
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "config::config_file::role_transaction_tests::role_update_process_worker",
            "--nocapture",
        ])
        .env("JCODE_HOME", home)
        .env("JCODE_GLOBAL_HOME", home)
        .env("JCODE_OPENAI_REASONING_EFFORT", "low")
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

#[test]
fn distinct_process_preferences_preserve_both_fields_without_env_overrides() {
    process_preferences(
        "effort",
        "[provider]\nopenai_reasoning_effort = 'low'\n[display]\ncentered = false\n",
    );
}

#[test]
fn migration_and_preference_processes_share_writer_lock() {
    process_preferences(
        "migration",
        "[display]\ncentered = false\nidle_animation = true # retain comment\n[future]\nkeep = 42\n",
    );
}

fn process_preferences(first_target: &str, original: &str) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, original).unwrap();
    let (mut first, mut first_barrier) = worker(home.path(), first_target);
    let mut signal = String::new();
    first_barrier.read_line(&mut signal).unwrap();
    assert_eq!(signal, "LOADED\n");
    let (mut second, mut second_barrier) = worker(home.path(), "display");
    signal.clear();
    second_barrier.read_line(&mut signal).unwrap();
    assert_eq!(signal, "BLOCKED\n");
    first_barrier.get_mut().write_all(b"RELEASE\n").unwrap();
    assert!(first.0.wait().unwrap().success());
    assert!(second.0.wait().unwrap().success());
    let content = std::fs::read_to_string(path).unwrap();
    let saved: Config = toml::from_str(&content).unwrap();
    assert!(saved.display.centered);
    if first_target == "effort" {
        assert_eq!(
            saved.provider.openai_reasoning_effort.as_deref(),
            Some("high")
        );
    } else {
        assert!(!saved.display.idle_animation);
        assert!(content.contains("# retain comment"));
        let raw: toml::Value = toml::from_str(&content).unwrap();
        assert_eq!(raw["future"]["keep"].as_integer(), Some(42));
    }
}

struct TestHome {
    directory: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}
impl TestHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", directory.path());
        Self {
            directory,
            previous,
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
        Config::invalidate_cache();
    }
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
