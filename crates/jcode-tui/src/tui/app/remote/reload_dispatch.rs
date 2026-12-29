use super::{
    App, DisplayMessage, MAX_AUTO_SERVER_RELOADS, RELOAD_MARKER_MAX_AGE, RemoteConnection,
};
use std::time::{Duration, Instant};

/// Older hosted daemons publish `Starting` before waiting for background
/// jobs. They still serve History, but reject messages with `Reloading` and
/// never disconnect while a job is active. Match their admission check, not
/// `recent_reload_state`, which can delete another daemon's stale marker.
pub(super) fn hosted_reload_delay(app: &App, remote: &RemoteConnection) -> Option<Duration> {
    if app.remote_provider_name.as_deref() != Some("serverless") || crate::tui::is_ssh_remote() {
        return None;
    }
    let marker = crate::server::ReloadState::load()?;
    if marker.phase != crate::server::ReloadPhase::Starting
        || marker.pid != remote.local_peer_pid()?
    {
        return None;
    }
    let modified = match std::fs::metadata(crate::server::reload_marker_path())
        .and_then(|metadata| metadata.modified())
    {
        Ok(modified) => modified,
        // The daemon can finish reloading between loading and checking the marker.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            crate::logging::warn(&format!("Cannot check hosted reload marker age: {err}"));
            return None;
        }
    };
    let age = modified.elapsed().unwrap_or_else(|err| {
        crate::logging::debug(&format!("Hosted reload marker is in the future: {err}"));
        Duration::ZERO
    });
    // The daemon rejects up to and including the age limit.
    Some(RELOAD_MARKER_MAX_AGE.checked_sub(age)? + Duration::from_millis(100))
}

/// Fire a pending server reload (newer binary on disk, or a server/client
/// runtime-identity mismatch that the History handler intentionally deferred).
///
/// Extracted so it can run BEFORE the `has_loaded_history` gate in
/// `process_remote_followups`: the runtime-identity defer path never marks
/// history as loaded, so the reload must be allowed to fire while history is
/// still pending, otherwise the connection stalls indefinitely on
/// "Loading session...".
/// Returns true only when follow-ups must wait for a reload or admission.
pub(super) async fn dispatch_pending_server_reload(
    app: &mut App,
    remote: &mut RemoteConnection,
) -> bool {
    app.pending_server_reload = false;
    let mut requested = false;
    if app.auto_server_reload {
        // Defense-in-depth for issue #277: a correct reload only needs to
        // happen once. If we keep being told a newer binary is available
        // after several auto-reloads, treat it as a false-positive loop and
        // stop hammering the server (which would otherwise flicker the UI).
        if app.server_auto_reload_attempts >= MAX_AUTO_SERVER_RELOADS {
            crate::logging::warn(&format!(
                "Suppressing server auto-reload after {} attempts; server keeps reporting an update (possible reload loop, issue #277)",
                app.server_auto_reload_attempts
            ));
            app.push_display_message(DisplayMessage::system(
                "ℹ Server keeps reporting a newer binary after repeated reloads; auto-reload paused to avoid a loop. Use `/reload` manually if needed.".to_string(),
            ));
            app.set_status_notice("Server auto-reload paused (possible loop)");
        } else {
            app.server_auto_reload_attempts += 1;
            requested = true;
            app.append_reload_message("Reloading server with newer binary...");
            if let Err(err) = remote.reload().await {
                app.push_display_message(DisplayMessage::error(format!(
                    "Failed to auto-reload server: {}. Use `/reload` to retry.",
                    err
                )));
                app.set_status_notice("Server update available - auto reload failed");
            }
        }
    } else {
        app.push_display_message(DisplayMessage::system(
            "ℹ Newer server binary detected. Auto-reload is disabled by `display.auto_server_reload = false`. Use `/reload` manually when you're ready.".to_string(),
        ));
        app.set_status_notice("Server update available - manual /reload recommended");
    }
    if remote.has_loaded_history()
        && let Some(delay) = hosted_reload_delay(app, remote)
    {
        app.remote_queue_retry_not_before = Some(Instant::now() + delay);
        app.set_status_notice("Waiting for server reload before sending");
        return true;
    }
    requested
}
