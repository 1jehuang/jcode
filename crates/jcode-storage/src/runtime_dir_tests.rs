//! The runtime dir places the daemon socket, so every process of one user must
//! resolve the same one. `TMPDIR` is per process (tools, scripts and users set
//! it freely), so it must never decide where the socket lives: a client with a
//! different `TMPDIR` would miss the running server and start a second one.

use super::*;
use jcode_env::EnvVarGuard;

fn clear_overrides() -> [EnvVarGuard; 2] {
    [
        EnvVarGuard::remove("JCODE_RUNTIME_DIR"),
        EnvVarGuard::remove("XDG_RUNTIME_DIR"),
    ]
}

#[test]
fn runtime_dir_ignores_tmpdir() {
    let _lock = test_jcode_home_lock();
    let _clear = clear_overrides();
    let elsewhere = tempfile::tempdir().unwrap();
    let _tmp = EnvVarGuard::set("TMPDIR", elsewhere.path());
    assert!(
        !runtime_dir().starts_with(elsewhere.path()),
        "runtime dir {} follows TMPDIR",
        runtime_dir().display()
    );
}

#[test]
fn runtime_dir_is_the_same_whatever_tmpdir_says() {
    let _lock = test_jcode_home_lock();
    let _clear = clear_overrides();
    let unset = {
        let _tmp = EnvVarGuard::remove("TMPDIR");
        runtime_dir()
    };
    for value in ["/tmp", "/var/tmp/somewhere-else"] {
        let _tmp = EnvVarGuard::set("TMPDIR", value);
        assert_eq!(runtime_dir(), unset, "TMPDIR={value}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_runtime_dir_is_the_per_user_temp_dir() {
    let _lock = test_jcode_home_lock();
    let _clear = clear_overrides();
    let _tmp = EnvVarGuard::set("TMPDIR", "/tmp");
    let expected = jcode_sys::darwin_user_temp_dir().unwrap().join("jcode");
    assert_eq!(runtime_dir(), expected);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn unix_fallback_is_a_literal_tmp_path_per_euid() {
    let _lock = test_jcode_home_lock();
    let _clear = clear_overrides();
    let _tmp = EnvVarGuard::set("TMPDIR", "/var/tmp/somewhere-else");
    assert_eq!(
        runtime_dir(),
        PathBuf::from(format!("/tmp/jcode-{}", jcode_sys::geteuid()))
    );
}

#[test]
fn explicit_overrides_still_win_in_order() {
    let _lock = test_jcode_home_lock();
    let _clear = clear_overrides();
    let _xdg = EnvVarGuard::set("XDG_RUNTIME_DIR", "/run/user/test-xdg");
    assert_eq!(runtime_dir(), PathBuf::from("/run/user/test-xdg"));
    let _explicit = EnvVarGuard::set("JCODE_RUNTIME_DIR", "/run/user/test-explicit");
    assert_eq!(runtime_dir(), PathBuf::from("/run/user/test-explicit"));
}

#[test]
fn runtime_dir_source_reads_no_tmpdir() {
    let source = include_str!("lib.rs");
    let body = source
        .split("pub fn runtime_dir()")
        .nth(1)
        .and_then(|rest| rest.split("\npub fn jcode_dir()").next())
        .expect("runtime_dir is defined in jcode-storage");
    assert!(!body.contains("\"TMPDIR\""), "runtime_dir reads TMPDIR");
    // `std::env::temp_dir()` reads TMPDIR on Unix. Only Windows may use it.
    let unix = body.split("#[cfg(not(unix))]").next().unwrap();
    assert!(
        !unix.contains("env::temp_dir()"),
        "runtime_dir reads std::env::temp_dir on unix"
    );
}
