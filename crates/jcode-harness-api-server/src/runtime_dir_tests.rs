#[test]
fn runtime_dir_parent_fails_closed_on_symlink_and_symlink_subdir() {
    let base = std::env::temp_dir().join(format!("jcode-bridge-symlink-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let real = base.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = base.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let socket = link.join("jcode-api.sock");
    assert!(
        super::ensure_socket_parent_dir_with_runtime(&socket, &link, "API socket").is_err(),
        "bridge must refuse a symlinked runtime directory"
    );

    // Symlinked subdirectory under a valid 0700 runtime directory must also fail closed.
    jcode_harness_api::ensure_private_runtime_dir(&real).unwrap();
    let sub_target = base.join("outside");
    std::fs::create_dir_all(&sub_target).unwrap();
    let sub_link = real.join("sub");
    std::os::unix::fs::symlink(&sub_target, &sub_link).unwrap();
    let sub_socket = sub_link.join("jcode-api.sock");
    assert!(
        super::ensure_socket_parent_dir_with_runtime(&sub_socket, &real, "API socket").is_err(),
        "bridge must refuse a symlinked subdirectory under runtime dir"
    );
    let _ = std::fs::remove_dir_all(&base);
}
