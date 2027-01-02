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
    let err = runtime_dir::ensure_runtime_dir_unix_for_uid(
        &target,
        foreign_expected_uid,
        runtime_dir::ExistingModePolicy::TightenOwned,
    )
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
fn prepare_runtime_dir_creates_missing_explicit_0700_and_refuses_permissive_without_chmod() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = test_jcode_home_lock();
    let temp = tempfile::tempdir().expect("tempdir");

    // Non-existent explicit JCODE_RUNTIME_DIR is created with 0700.
    let fresh = temp.path().join("fresh-explicit-runtime");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &fresh);
        let prepared = prepare_runtime_dir().expect("create fresh explicit runtime dir");
        assert_eq!(prepared, fresh);
        let mode = std::fs::symlink_metadata(&fresh)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    // Existing group/world-writable explicit JCODE_RUNTIME_DIR (0775) is refused
    // WITHOUT mutating its permissions.
    let writable = temp.path().join("writable-explicit");
    std::fs::create_dir(&writable).expect("create writable dir");
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o775)).expect("set 0775");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &writable);
        let err = prepare_runtime_dir().expect_err("group-writable explicit dir must fail closed");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("0775"));
        assert_eq!(
            std::fs::symlink_metadata(&writable)
                .expect("metadata after refusal")
                .permissions()
                .mode()
                & 0o777,
            0o775,
            "explicit runtime dir permissions must not be silently mutated"
        );
    }

    // Same for explicit XDG_RUNTIME_DIR.
    {
        let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
        let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &writable);
        let err =
            prepare_runtime_dir().expect_err("group-writable XDG_RUNTIME_DIR must fail closed");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            std::fs::symlink_metadata(&writable)
                .expect("metadata after XDG refusal")
                .permissions()
                .mode()
                & 0o777,
            0o775,
            "XDG_RUNTIME_DIR permissions must not be silently mutated"
        );
    }

    // Existing group/other-accessible explicit dir (0755) is refused WITHOUT
    // silently chmodding it to 0700 (XDG Base Directory Spec requires 0700).
    let owned_0755 = temp.path().join("owned-0755");
    std::fs::create_dir(&owned_0755).expect("create 0755 dir");
    std::fs::set_permissions(&owned_0755, std::fs::Permissions::from_mode(0o755))
        .expect("set 0755");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &owned_0755);
        let err = prepare_runtime_dir()
            .expect_err("0755 explicit JCODE_RUNTIME_DIR must fail closed without chmod");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("0755"));
        assert!(err.to_string().contains("chmod 700"));
        assert_eq!(
            std::fs::symlink_metadata(&owned_0755)
                .expect("metadata after 0755 refusal")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "explicit runtime dir must not be silently fchmodded"
        );
    }
    {
        let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
        let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &owned_0755);
        let err = prepare_runtime_dir()
            .expect_err("0755 explicit XDG_RUNTIME_DIR must fail closed without chmod");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("0755"));
        assert_eq!(
            std::fs::symlink_metadata(&owned_0755)
                .expect("metadata after XDG 0755 refusal")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "XDG_RUNTIME_DIR must not be silently fchmodded"
        );
    }

    // Existing owned 0700 explicit dir is accepted unchanged.
    let owned_0700 = temp.path().join("owned-0700");
    std::fs::create_dir(&owned_0700).expect("create 0700 dir");
    std::fs::set_permissions(&owned_0700, std::fs::Permissions::from_mode(0o700))
        .expect("set 0700");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &owned_0700);
        assert_eq!(
            prepare_runtime_dir().expect("owned 0700 explicit dir is accepted"),
            owned_0700
        );
    }

    // Symlink explicit JCODE_RUNTIME_DIR is refused.
    let link = temp.path().join("symlink-runtime");
    std::os::unix::fs::symlink(&fresh, &link).expect("create symlink");
    {
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &link);
        assert!(
            prepare_runtime_dir().is_err(),
            "prepare_runtime_dir must fail closed on symlink JCODE_RUNTIME_DIR"
        );
    }
}

#[cfg(unix)]
#[test]
fn ensure_runtime_subdir_hardens_nested_dirs_and_rejects_symlink_intermediates() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = test_jcode_home_lock();
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = temp.path().join("rt");
    let outside = temp.path().join("outside");
    std::fs::create_dir(&outside).expect("create outside");
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755))
        .expect("outside 0755");

    let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &runtime);

    // Creates runtime root and nested subdirs with 0700.
    let nested = runtime.join("a").join("b");
    ensure_runtime_subdir(&nested).expect("create nested runtime subdirs");
    for dir in [&runtime, &runtime.join("a"), &nested] {
        let mode = std::fs::symlink_metadata(dir)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "dir {} must be 0700", dir.display());
    }

    // Rejects a symlinked intermediate directory under runtime_dir without
    // mutating the symlink target.
    let symlink_sub = runtime.join("evil-sub");
    std::os::unix::fs::symlink(&outside, &symlink_sub).expect("create subdir symlink");
    assert!(
        ensure_runtime_subdir(&symlink_sub.join("leaf")).is_err(),
        "symlink intermediate subdir must fail closed"
    );
    assert!(
        ensure_runtime_or_custom_dir(&symlink_sub.join("leaf")).is_err(),
        "ensure_runtime_or_custom_dir must fail closed on symlink subdir"
    );
    assert_eq!(
        std::fs::symlink_metadata(&outside)
            .expect("outside metadata")
            .permissions()
            .mode()
            & 0o777,
        0o755,
        "symlink target permissions must not be mutated"
    );
    assert!(!outside.join("leaf").exists());
}

#[cfg(unix)]
#[test]
fn validate_runtime_socket_path_rejects_unsafe_root_subdir_and_foreign_uid() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");

    // Non-existent runtime root returns Ok(()) without creating any directory.
    let missing_root = temp.path().join("missing-rt");
    validate_runtime_socket_path_for_root(&missing_root.join("jcode.sock"), &missing_root)
        .expect("missing runtime dir should allow normal ENOENT dial");
    assert!(!missing_root.exists());

    // Valid 0700 root and 0700 subdir pass.
    let good_root = temp.path().join("good-rt");
    let good_sub = good_root.join("sub");
    ensure_runtime_or_custom_dir_for_root(&good_sub, &good_root, true).expect("create good tree");
    validate_runtime_socket_path_for_root(&good_root.join("jcode.sock"), &good_root)
        .expect("valid 0700 root");
    validate_runtime_socket_path_for_root(&good_sub.join("named.sock"), &good_root)
        .expect("valid 0700 subdir");

    // Permissive (0755) runtime root is rejected on client connect.
    let perm_root = temp.path().join("perm-rt");
    std::fs::create_dir(&perm_root).expect("create perm root");
    std::fs::set_permissions(&perm_root, std::fs::Permissions::from_mode(0o755)).expect("0755");
    let err = validate_runtime_socket_path_for_root(&perm_root.join("jcode.sock"), &perm_root)
        .expect_err("permissive runtime root must fail closed on connect");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

    // Symlinked runtime root is rejected.
    let link_root = temp.path().join("link-rt");
    std::os::unix::fs::symlink(&good_root, &link_root).expect("symlink root");
    assert!(
        validate_runtime_socket_path_for_root(&link_root.join("jcode.sock"), &link_root).is_err()
    );

    // Symlinked intermediate subdirectory under valid runtime root is rejected.
    let link_sub = good_root.join("link-sub");
    std::os::unix::fs::symlink(&good_sub, &link_sub).expect("symlink sub");
    assert!(
        validate_runtime_socket_path_for_root(&link_sub.join("named.sock"), &good_root).is_err()
    );

    // Explicit JCODE_RUNTIME_DIR with mode 0755 is also rejected on client
    // connect without mutating permissions.
    {
        let _lock = test_jcode_home_lock();
        let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &perm_root);
        let err = validate_runtime_socket_path(&perm_root.join("jcode.sock"))
            .expect_err("explicit 0755 JCODE_RUNTIME_DIR must fail closed on connect");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("0755"));
        assert!(err.to_string().contains("chmod 700"));
        assert_eq!(
            std::fs::symlink_metadata(&perm_root)
                .expect("perm_root metadata")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "client validation must not mutate explicit runtime dir mode"
        );
    }

    // Foreign UID ownership on runtime root is rejected.
    let foreign_uid = jcode_sys::geteuid().wrapping_add(1);
    let err = runtime_dir::validate_existing_runtime_tree_unix_for_uid(
        &good_root,
        Path::new(""),
        foreign_uid,
    )
    .expect_err("foreign uid runtime root must fail closed on connect");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

    // Custom socket path outside runtime root is unaffected.
    validate_runtime_socket_path_for_root(&perm_root.join("custom.sock"), &good_root)
        .expect("custom socket outside runtime root is allowed");
}

#[cfg(unix)]
#[test]
fn check_unix_socket_path_len_enforces_platform_sun_path_limit() {
    let max_len = jcode_sys::max_unix_socket_path_len();
    let exact = PathBuf::from(format!("/{}", "a".repeat(max_len - 1)));
    assert_eq!(exact.as_os_str().len(), max_len);
    check_unix_socket_path_len(&exact).expect("exact limit should pass");

    let too_long = PathBuf::from(format!("/{}", "a".repeat(max_len)));
    assert_eq!(too_long.as_os_str().len(), max_len + 1);
    let err = check_unix_socket_path_len(&too_long).expect_err("over-limit path must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("JCODE_RUNTIME_DIR"));
}
