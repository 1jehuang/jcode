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

#[cfg(unix)]
mod ensure {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn creates_the_dir_owner_only_under_any_umask() {
        let _lock = test_jcode_home_lock();
        for mask in [0o000, 0o022] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("r");
            let _dir = EnvVarGuard::set("JCODE_RUNTIME_DIR", &dir);
            let previous = jcode_sys::umask(mask);
            let result = ensure_runtime_dir();
            jcode_sys::umask(previous);
            assert_eq!(result.unwrap(), dir);
            assert_eq!(mode(&dir), 0o700, "umask {mask:o}");
            let meta = std::fs::symlink_metadata(&dir).unwrap();
            assert_eq!(meta.uid(), jcode_sys::geteuid());
            // A second call accepts the dir it made.
            assert_eq!(ensure_runtime_dir().unwrap(), dir);
        }
    }

    #[test]
    fn refuses_a_dir_open_to_others_and_leaves_it_alone() {
        let _lock = test_jcode_home_lock();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("r");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _dir = EnvVarGuard::set("JCODE_RUNTIME_DIR", &dir);
        let error = ensure_runtime_dir().unwrap_err();
        assert!(error.to_string().contains(&dir.display().to_string()));
        assert_eq!(mode(&dir), 0o755, "an existing dir is never repaired");
    }

    #[test]
    fn refuses_a_symlink_even_to_a_private_dir() {
        let _lock = test_jcode_home_lock();
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = root.path().join("r");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let _dir = EnvVarGuard::set("JCODE_RUNTIME_DIR", &link);
        assert!(ensure_runtime_dir().is_err());
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn refuses_a_regular_file() {
        let _lock = test_jcode_home_lock();
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("r");
        std::fs::write(&file, b"x").unwrap();
        let _dir = EnvVarGuard::set("JCODE_RUNTIME_DIR", &file);
        assert!(ensure_runtime_dir().is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
    }

    #[test]
    fn storage_dirs_under_the_runtime_dir_go_through_the_check() {
        let _lock = test_jcode_home_lock();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("r");
        let _dir = EnvVarGuard::set("JCODE_RUNTIME_DIR", &dir);
        let previous = jcode_sys::umask(0o022);
        let result = ensure_dir(&dir.join("sub"));
        jcode_sys::umask(previous);
        result.unwrap();
        assert_eq!(
            mode(&dir),
            0o700,
            "a nested create made the runtime dir with the umask"
        );
    }
}

#[test]
fn a_test_cannot_create_the_real_runtime_dir() {
    let _lock = test_jcode_home_lock();
    let _clear = clear_overrides();
    let result = std::panic::catch_unwind(ensure_runtime_dir);
    assert!(
        result.is_err(),
        "ensure_runtime_dir() without JCODE_RUNTIME_DIR must panic under test"
    );
}
