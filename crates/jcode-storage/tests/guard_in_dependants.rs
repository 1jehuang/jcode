//! The real-runtime-dir guard must hold for a crate that depends on
//! jcode-storage, where `cfg!(test)` is false inside the library.

use jcode_storage::{ensure_dir, ensure_runtime_dir, runtime_dir, write_bytes};

fn clear_env() {
    // SAFETY: this file's tests run serially behind LOCK.
    unsafe {
        std::env::remove_var("JCODE_RUNTIME_DIR");
        std::env::remove_var("JCODE_TEST_SESSION");
    }
}

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn ensure_runtime_dir_panics_without_override() {
    let _l = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    clear_env();
    assert!(std::panic::catch_unwind(ensure_runtime_dir).is_err());
}

#[test]
fn generic_writes_under_the_runtime_dir_panic_without_override() {
    let _l = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    clear_env();
    let sub = runtime_dir().join("guard-probe-never-created");
    assert!(std::panic::catch_unwind(|| ensure_dir(&sub)).is_err());
    let file = runtime_dir().join("guard-probe-file");
    assert!(std::panic::catch_unwind(|| write_bytes(&file, b"x")).is_err());
    assert!(!sub.exists() && !file.exists());
}
