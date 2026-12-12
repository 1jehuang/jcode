//! Cross-process config.toml save lock (greptile 4817310838).
//!
//! `save()` used to serialize load-patch-save sequences only inside one
//! process, so the client app and the shared daemon could interleave their
//! read-modify-write cycles and silently lose whichever setting landed first.

use super::Config;

struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = jcode_env::var_os(key);
        crate::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => crate::env::set_var(self.key, value),
            None => crate::env::remove_var(self.key),
        }
        Config::invalidate_cache();
    }
}

#[cfg(unix)]
#[test]
fn cross_process_lock_sidecar_is_stable_and_blocks() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let path = home.path().join("config.toml");
    std::fs::write(&path, "[provider]\ndefault_model = \"m0\"\n").unwrap();

    // The cross-process lock is a sidecar file next to the config, never
    // replaced, so every flock (this process's and any other process's)
    // serializes on the same inode.
    Config::set_default_model_only(Some("m1")).unwrap();
    let lock_path = home.path().join(".config.toml.lock");
    assert!(lock_path.exists(), "save must create the lock sidecar");
    let identity = |p: &std::path::Path| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p)
            .map(|m| (m.ino(), m.dev()))
            .map_err(|e| e.to_string())
    };
    let inode_before = identity(&lock_path);

    Config::set_default_model_only(Some("m2")).unwrap();
    assert_eq!(
        identity(&lock_path),
        inode_before,
        "the lock sidecar must never be replaced by a save"
    );
    let saved: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.provider.default_model.as_deref(), Some("m2"));

    // A save run while another holder (here: another thread going through
    // the same sidecar flock) must observe the lock instead of racing.
    let holder = crate::auth::account_store::lock_store(home.path(), "config.toml").unwrap();
    let busy = std::thread::spawn(move || {
        Config::set_default_model_only(Some("m3")).unwrap();
    });
    drop(holder);
    assert!(
        busy.join().is_ok(),
        "save must block on the sidecar flock, not race the holder"
    );
    let saved: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.provider.default_model.as_deref(), Some("m3"));
}

#[test]
fn lock_spans_load_and_save_so_a_concurrent_writer_is_not_clobbered() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("JCODE_HOME", home.path());
    let path = home.path().join("config.toml");
    std::fs::write(&path, "[provider]\ndefault_model = \"m0\"\n").unwrap();

    // Simulate a second process holding the sidecar lock and rewriting the
    // file mid-transaction, exactly as the shared daemon would between its
    // own load and save. The setter must acquire the lock BEFORE loading, so
    // its load waits for the release and picks up the daemon's field; taking
    // the lock only inside save() would let the stale load win and silently
    // drop display.centered on the rename.
    let holder = crate::auth::account_store::lock_store(home.path(), "config.toml").unwrap();
    let writer = std::thread::spawn(move || {
        Config::set_default_model_only(Some("m1")).unwrap();
    });
    // Give the writer time to reach its blocking point (the lock in the fixed
    // shape, save's flock in the old one) before rewriting under our guard.
    std::thread::sleep(std::time::Duration::from_millis(200));
    std::fs::write(
        &path,
        "[display]\ncentered = true\n[provider]\ndefault_model = \"m0\"\n",
    )
    .unwrap();
    drop(holder);
    writer.join().unwrap();

    let saved: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.provider.default_model.as_deref(), Some("m1"));
    assert!(
        saved.display.centered,
        "the concurrent writer's unrelated field must survive the setter's save"
    );
}
