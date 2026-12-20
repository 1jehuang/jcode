pub use jcode_build_support::{
    BinaryChoice, BinaryVersionReport, BuildInfo, BuildManifest, CanaryStatus, CrashInfo,
    DevBinarySourceMetadata, MigrationContext, PendingActivation, PublishedBuild,
    SELFDEV_CARGO_PROFILE, SelfDevBuildCommand, SelfDevBuildTarget, SharedServerRepair,
    SourceState, advance_shared_server_if_tracking_stable, binary_name, binary_stem,
    build_log_path, build_progress_path, builds_dir, canary_binary_path, clear_build_progress,
    clear_migration_context, client_update_candidate, complete_pending_activation_for_session,
    current_binary_build_time_string, current_binary_built_at, current_binary_path,
    current_build_info, current_git_diff, current_git_hash, current_git_hash_full,
    current_source_state, current_version_file, ensure_source_state_matches, find_dev_binary,
    find_repo_in_ancestors, get_commit_message, get_repo_dir, install_binary_at_version,
    install_local_release, install_version, is_dynamic_loader_path, is_jcode_repo,
    is_working_tree_dirty, launcher_binary_path, launcher_dir, load_migration_context,
    manifest_path, migration_context_path, preferred_reload_candidate,
    promote_version_to_shared_server, prune_old_versions, publish_local_current_build,
    publish_local_current_build_for_source, read_build_progress, read_current_version,
    read_shared_server_version, read_stable_version, release_binary_path,
    repair_stale_shared_server_channel, repo_build_version, repo_scope_key, resolve_binary_payload,
    rollback_pending_activation_for_session, run_selfdev_build, save_migration_context,
    selfdev_binary_path, selfdev_build_command, selfdev_build_command_for_target,
    shared_server_binary_path, shared_server_tracks_stable, shared_server_update_candidate,
    shared_server_version_file, smoke_test_binary, smoke_test_server_binary, stable_binary_path,
    stable_version_file, update_canary_symlink, update_current_symlink,
    update_launcher_symlink_to_current, update_launcher_symlink_to_stable,
    update_shared_server_symlink, update_stable_symlink, version_binary_path,
    version_matches_installed_channel, worktree_scope_key, write_build_progress,
    write_current_dev_binary_source_metadata, write_dev_binary_source_metadata,
};
pub use jcode_build_support::{
    LinuxReleaseStatus, SelfDevRelease, dispatch_linux_prerelease, is_selfdev_test_session,
    linux_prerelease_candidate, linux_release_status_path, read_linux_release_status,
    read_linux_release_status_from,
};

pub fn selfdev_release_candidate<'a>(
    repo: &'a std::path::Path,
    source: &'a SourceState,
    session_id: &str,
) -> Option<SelfDevRelease<'a>> {
    // A resumed debug session can outlive the process that set JCODE_TEST_SESSION.
    SelfDevRelease::candidate(repo, source).filter(|_| {
        !crate::session::Session::load_startup_stub(session_id).is_ok_and(|s| s.is_debug)
    })
}
