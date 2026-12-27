use super::*;

#[test]
fn jcode_runtime_dir_overrides_xdg_and_platform_default() {
    let _lock = test_jcode_home_lock();
    let temp = tempfile::tempdir().expect("tempdir");
    let explicit = temp.path().join("explicit");
    let xdg = temp.path().join("xdg");

    let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &explicit);
    let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &xdg);
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp");

    assert_eq!(resolve_runtime_dir(), explicit);
    assert_eq!(runtime_dir(), explicit);
}

#[test]
fn xdg_runtime_dir_used_when_jcode_runtime_dir_unset_or_empty() {
    let _lock = test_jcode_home_lock();
    let temp = tempfile::tempdir().expect("tempdir");
    let xdg = temp.path().join("xdg");

    let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &xdg);
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp");

    {
        let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
        assert_eq!(resolve_runtime_dir(), xdg);
        assert_eq!(runtime_dir(), xdg);
    }

    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", "");
        assert_eq!(resolve_runtime_dir(), xdg);
        assert_eq!(runtime_dir(), xdg);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_runtime_dir_ignores_tmpdir_override() {
    let _lock = test_jcode_home_lock();
    let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
    let _xdg = jcode_env::EnvVarGuard::remove("XDG_RUNTIME_DIR");

    let darwin_base = jcode_sys::darwin_user_temp_dir().expect("darwin user temp dir");
    let expected = darwin_base.join("jcode");

    let first = {
        let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp");
        resolve_runtime_dir()
    };
    let second = {
        let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/var/tmp");
        resolve_runtime_dir()
    };

    assert_eq!(
        first,
        second,
        "macOS runtime_dir must not depend on TMPDIR (got {} vs {})",
        first.display(),
        second.display()
    );
    assert_eq!(first, expected);
    assert_ne!(first, PathBuf::from("/tmp"));
    assert_ne!(first, PathBuf::from("/var/tmp"));

    // Empty JCODE_RUNTIME_DIR and XDG_RUNTIME_DIR must also fall through to the
    // macOS confstr path rather than reading TMPDIR.
    let _empty_rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", "");
    let _empty_xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", "");
    let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp");
    assert_eq!(resolve_runtime_dir(), expected);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_macos_unix_runtime_dir_ignores_tmpdir_and_uses_euid() {
    let _lock = test_jcode_home_lock();
    let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
    let _xdg = jcode_env::EnvVarGuard::remove("XDG_RUNTIME_DIR");

    let expected = PathBuf::from(format!("/tmp/jcode-{}", jcode_sys::geteuid()));
    let first = {
        let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp/custom-a");
        resolve_runtime_dir()
    };
    let second = {
        let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp/custom-b");
        resolve_runtime_dir()
    };
    assert_eq!(first, expected);
    assert_eq!(second, expected);
}

#[cfg(unix)]
#[test]
fn ensure_private_runtime_dir_creates_0700_and_tightens_permissive_owned_dir() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let nested = temp.path().join("a").join("runtime");

    ensure_private_runtime_dir(&nested).expect("create private runtime dir");
    let mode = std::fs::symlink_metadata(&nested)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "newly created runtime dir must be 0700");

    std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o755))
        .expect("widen permissions");
    ensure_private_runtime_dir(&nested).expect("tighten owned runtime dir");
    let tightened = std::fs::symlink_metadata(&nested)
        .expect("metadata after tighten")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        tightened, 0o700,
        "permissive owned dir must be tightened to 0700"
    );
}

#[cfg(unix)]
#[test]
fn ensure_private_runtime_dir_rejects_symlinks_files_and_foreign_uid() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("real-dir");
    std::fs::create_dir(&target).expect("create target dir");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
        .expect("set target mode");

    // Reject symlink to directory (both with and without trailing slash) without
    // modifying the symlink target's permissions.
    let link = temp.path().join("runtime-link");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
    assert!(ensure_private_runtime_dir(&link).is_err());
    let link_trailing = PathBuf::from(format!("{}/", link.display()));
    assert!(ensure_private_runtime_dir(&link_trailing).is_err());
    assert_eq!(
        std::fs::symlink_metadata(&target)
            .expect("target metadata")
            .permissions()
            .mode()
            & 0o777,
        0o755,
        "symlink target permissions must not be mutated"
    );

    // Reject regular file.
    let file = temp.path().join("not-a-dir");
    std::fs::write(&file, b"hello").expect("write file");
    assert!(ensure_private_runtime_dir(&file).is_err());

    // Reject empty path.
    assert!(ensure_private_runtime_dir(Path::new("")).is_err());

    // Reject foreign UID ownership without mutating directory mode.
    let foreign_expected_uid = jcode_sys::geteuid().wrapping_add(1);
    let err = ensure_private_runtime_dir_unix_for_uid(&target, foreign_expected_uid)
        .expect_err("foreign uid must fail closed");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        std::fs::symlink_metadata(&target)
            .expect("target metadata after foreign uid rejection")
            .permissions()
            .mode()
            & 0o777,
        0o755,
        "foreign-owned dir permissions must not be mutated"
    );

    // When not running as root, the canonical /tmp directory (e.g. /private/tmp
    // on macOS, /tmp on Linux) is owned by root (uid 0) and must fail closed.
    if jcode_sys::geteuid() != 0 {
        let canonical_tmp = std::fs::canonicalize("/tmp").expect("canonicalize /tmp");
        let err = ensure_private_runtime_dir(&canonical_tmp)
            .expect_err("canonical /tmp owned by root must fail closed");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

#[cfg(unix)]
#[test]
fn prepare_runtime_dir_enforces_0700_and_rejects_symlink_override() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = test_jcode_home_lock();
    let temp = tempfile::tempdir().expect("tempdir");

    let real = temp.path().join("prepared-runtime");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &real);
        let prepared = prepare_runtime_dir().expect("prepare real runtime dir");
        assert_eq!(prepared, real);
        let mode = std::fs::symlink_metadata(&real)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    let link = temp.path().join("symlink-runtime");
    std::os::unix::fs::symlink(&real, &link).expect("create symlink");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &link);
        assert!(
            prepare_runtime_dir().is_err(),
            "prepare_runtime_dir must fail closed on symlink JCODE_RUNTIME_DIR"
        );
    }
}
