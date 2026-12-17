use super::*;

pub fn selfdev_status_output() -> Result<ToolOutput> {
    let manifest = build::BuildManifest::load()?;

    let mut status = String::new();

    status.push_str("## Current Version\n\n");
    status.push_str(&format!(
        "**Running:** jcode {}\n",
        jcode_build_meta::version()
    ));

    if let Some(repo_dir) = build::get_repo_dir() {
        let output = jcode_env::command("git")
            .args(["status", "--porcelain"])
            .current_dir(&repo_dir)
            .output()
            .ok();

        if let Some(output) = output {
            let changes: Vec<&str> = std::str::from_utf8(&output.stdout)
                .unwrap_or("")
                .lines()
                .collect();
            if changes.is_empty() {
                status.push_str("**Working tree:** clean\n");
            } else {
                status.push_str(&format!(
                    "**Working tree:** {} uncommitted change{}\n",
                    changes.len(),
                    if changes.len() == 1 { "" } else { "s" }
                ));
            }
        }
    }

    status.push_str("\n## Build Channels\n\n");

    if let Ok(Some(current)) = build::read_current_version() {
        status.push_str(&format!("**Current:** {}\n", current));
    } else {
        status.push_str("**Current:** none\n");
    }

    if let Ok(Some(shared_server)) = build::read_shared_server_version() {
        status.push_str(&format!("**Shared server:** {}\n", shared_server));
    } else {
        status.push_str("**Shared server:** none\n");
    }

    if let Some(ref stable) = manifest.stable {
        status.push_str(&format!("**Stable:** {}\n", stable));
    } else {
        status.push_str("**Stable:** none\n");
    }

    if let Some(ref canary) = manifest.canary {
        let status_str = match &manifest.canary_status {
            Some(build::CanaryStatus::Testing) => "testing",
            Some(build::CanaryStatus::Passed) => "passed",
            Some(build::CanaryStatus::Failed) => "failed",
            None => "unknown",
        };
        status.push_str(&format!("**Canary:** {} ({})\n", canary, status_str));
    } else {
        status.push_str("**Canary:** none\n");
    }

    if let Some(pending) = manifest.pending_activation.as_ref() {
        status.push_str(&format!(
            "**Pending activation:** {} for session `{}`\n",
            pending.new_version, pending.session_id
        ));
        if let Some(previous) = pending.previous_current_version.as_deref() {
            status.push_str(&format!("**Rollback target:** {}\n", previous));
        }
        if let Some(previous) = pending.previous_shared_server_version.as_deref() {
            status.push_str(&format!(
                "**Shared server rollback target:** {}\n",
                previous
            ));
        }
        if let Some(fingerprint) = pending.source_fingerprint.as_deref() {
            status.push_str(&format!(
                "**Pending source fingerprint:** `{}`\n",
                fingerprint
            ));
        }
    }

    status.push_str("\n## Debug Socket\n\n");
    status.push_str(&format!(
        "**Path:** {}\n",
        server::debug_socket_path().display()
    ));

    if let Some(release_status) = build::read_linux_release_status() {
        status.push_str("\n## Linux Release Publish\n\n");
        let failed = release_status.state == "failed"
            || release_status.macos_status.as_deref() == Some("failed")
            || release_status.discord_status.as_deref() == Some("failed");
        if failed {
            status.push_str("**WARNING:** Last self-dev release publish, macOS build, or Discord announcement failed!\n");
        }
        status.push_str(&format!(
            "**State:** {} (step: `{}`)\n",
            release_status.state, release_status.step
        ));
        let short_sha = &release_status.sha[..release_status.sha.len().min(9)];
        if let Some(tag) = release_status.tag.as_deref() {
            status.push_str(&format!("**Target:** {} (`{}`)\n", tag, short_sha));
        } else {
            status.push_str(&format!("**Commit:** `{}`\n", short_sha));
        }
        if let Some(macos) = release_status.macos_status.as_deref() {
            status.push_str(&format!("**macOS:** {}\n", macos));
        }
        if let Some(discord) = release_status.discord_status.as_deref() {
            status.push_str(&format!("**Discord:** {}\n", discord));
        }
        if let Some(detail) = release_status.detail.as_deref() {
            status.push_str(&format!("**Detail:** {}\n", detail));
        }
        if let Some(updated_at) = release_status.updated_at.as_deref() {
            status.push_str(&format!("**Updated:** {}\n", updated_at));
        }
        if let Some(log_file) = release_status.log_file.as_deref() {
            status.push_str(&format!("**Log:** `{}`\n", log_file));
        }
    }

    if let Some(path) = build::linux_release_status_path()
        && let Some(watch) = build::read_linux_release_status_from(
            &path.with_file_name("release-watch").join("latest.json"),
        )
    {
        status.push_str(&format!(
            "\n## Background release monitor\n\n**{}** (`{}`): {}\n",
            watch.state,
            watch.sha.chars().take(9).collect::<String>(),
            watch.detail.as_deref().unwrap_or(""),
        ));
    }

    if let Some(reload_state) = server::ReloadState::load() {
        status.push_str("\n## Reload State\n\n");
        status.push_str(&format!(
            "**Phase:** {:?}\n**Request:** {}\n**Hash:** {}\n**PID:** {}\n**Timestamp:** {}\n",
            reload_state.phase,
            reload_state.request_id,
            reload_state.hash,
            reload_state.pid,
            reload_state.timestamp,
        ));
        if let Some(detail) = reload_state.detail {
            status.push_str(&format!("**Detail:** {}\n", detail));
        }
    }

    let pending_requests = BuildRequest::pending_requests()?;
    if !pending_requests.is_empty() {
        status.push_str("\n## Build Queue\n\n");
        for (index, request) in pending_requests.iter().enumerate() {
            let watchers = BuildRequest::attached_watchers(&request.request_id)?;
            let state = match request.state {
                BuildRequestState::Queued => "queued",
                BuildRequestState::Building => "building",
                BuildRequestState::Attached => "attached",
                BuildRequestState::Completed => "completed",
                BuildRequestState::Superseded => "superseded",
                BuildRequestState::Failed => "failed",
                BuildRequestState::Cancelled => "cancelled",
            };
            status.push_str(&format!(
                "{}. **{}** — {}\n   Reason: {}\n   Requested: {}\n",
                index + 1,
                state,
                request.display_owner(),
                request.reason,
                request.requested_at,
            ));
            if let Some(version) = request.version.as_deref() {
                status.push_str(&format!("   Target version: `{}`\n", version));
            }
            if let Some(source) = request.requested_source.as_ref() {
                status.push_str(&format!(
                    "   Source fingerprint: `{}` (dirty={}, changed_paths={})\n",
                    source.fingerprint, source.dirty, source.changed_paths
                ));
            }
            if let Some(progress) = request.last_progress.as_deref() {
                status.push_str(&format!("   Progress: {}\n", progress));
            }
            if let Some(task_id) = request.background_task_id.as_deref() {
                status.push_str(&format!("   Task: `{}`\n", task_id));
            }
            if let Some(started_at) = request.started_at.as_deref() {
                status.push_str(&format!("   Started: {}\n", started_at));
            }
            if let Some(published) = request.published_version.as_deref() {
                status.push_str(&format!("   Published version: `{}`\n", published));
            }
            status.push_str(&format!("   Validated: {}\n", request.validated));
            if !watchers.is_empty() {
                let watcher_names = watchers
                    .iter()
                    .map(BuildRequest::display_owner)
                    .collect::<Vec<_>>()
                    .join(", ");
                status.push_str(&format!(
                    "   Attached watchers: {} ({})\n",
                    watchers.len(),
                    watcher_names
                ));
            }
        }
    }

    if let Some(ref crash) = manifest.last_crash {
        status.push_str(&format!(
            "\n## Last Crash\n\n\
             Build: {}\n\
             Exit code: {}\n\
             Time: {}\n",
            crash.build_hash,
            crash.exit_code,
            crash.crashed_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));

        if !crash.stderr.is_empty() {
            let stderr_preview = if crash.stderr.len() > 500 {
                format!("{}...", crate::util::truncate_str(&crash.stderr, 500))
            } else {
                crash.stderr.clone()
            };
            status.push_str(&format!("\nStderr:\n```\n{}\n```\n", stderr_preview));
        }
    }

    if !manifest.history.is_empty() {
        status.push_str("\n## Recent Builds\n\n");
        for (i, info) in manifest.history.iter().take(5).enumerate() {
            let dirty_marker = if info.dirty { " (dirty)" } else { "" };
            let msg = info
                .commit_message
                .as_deref()
                .unwrap_or("No commit message");
            status.push_str(&format!(
                "{}. `{}`{} - {}\n   Built: {}\n",
                i + 1,
                info.hash,
                dirty_marker,
                msg,
                info.built_at.format("%Y-%m-%d %H:%M:%S UTC")
            ));
        }
    }

    Ok(ToolOutput::new(status))
}

impl SelfDevTool {
    pub(super) async fn do_status(&self) -> Result<ToolOutput> {
        selfdev_status_output()
    }
}
