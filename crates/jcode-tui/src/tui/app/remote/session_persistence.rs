use super::*;
use crate::tui::app::{ImproveMode, commands::session_improve_mode_for};

pub(super) fn persist_replay_display_message(
    app: &mut App,
    role: &str,
    title: Option<String>,
    content: &str,
) {
    if app.is_remote {
        // In remote mode, the server owns authoritative session history. Persisting the
        // client's stale shadow copy can roll back newer turns after reconnect/reload.
        return;
    }
    app.session
        .record_replay_display_message(role.to_string(), title, content.to_string());
    let _ = app.session.save();
}

pub(super) fn persist_swarm_status_snapshot(app: &mut App) {
    if app.is_remote {
        // Avoid clobbering the server-owned session file from a remote client's shadow copy.
        return;
    }
    app.session
        .record_swarm_status_event(app.remote_swarm_members.clone());
    let _ = app.session.save();
}

pub(super) fn persist_swarm_plan_snapshot(
    app: &mut App,
    swarm_id: String,
    version: u64,
    items: Vec<crate::plan::PlanItem>,
    participants: Vec<String>,
    reason: Option<String>,
) {
    if app.is_remote {
        // Avoid clobbering the server-owned session file from a remote client's shadow copy.
        return;
    }
    app.session
        .record_swarm_plan_event(swarm_id, version, items, participants, reason);
    let _ = app.session.save();
}

pub(super) fn persist_remote_session_metadata<F>(app: &mut App, update: F) -> Result<()>
where
    F: FnOnce(&mut crate::session::Session),
{
    if crate::tui::is_ssh_remote() {
        anyhow::bail!("Session metadata belongs to the SSH server; local persistence is disabled");
    }
    let session_id = app
        .remote_session_id
        .as_deref()
        .or(app.resume_session_id.as_deref())
        .unwrap_or(app.session.id.as_str());
    let mut session = crate::session::Session::load(session_id)?;
    update(&mut session);
    session.save()?;
    app.session = session;
    Ok(())
}

pub(super) fn set_remote_improve_mode(app: &mut App, mode: Option<ImproveMode>) {
    app.improve_mode = mode;
    app.session.improve_mode = mode.map(session_improve_mode_for);
    // The daemon may have just started writing the prompt. Even an existing
    // transcript can be checkpointed by a metadata change, so wait for the
    // turn boundary rather than racing that write. A draft that has not yet
    // attached gets its actual server ID in bind_remote_session.
    app.pending_improve_mode_session = Some(
        app.reconnect_target_session_id()
            .unwrap_or_else(|| app.session.id.clone()),
    );
}

pub(super) fn flush_pending_improve_mode(app: &mut App) {
    let Some(id) = app.pending_improve_mode_session.take() else {
        return;
    };
    if app.remote_session_id.as_ref() != Some(&id) {
        return;
    }
    let saved = app.improve_mode.map(session_improve_mode_for);
    let Err(error) = persist_remote_session_metadata(app, |session| session.improve_mode = saved)
    else {
        return;
    };

    // Interruption can precede the daemon's first save. Never create a
    // transcript from the client's shadow copy.
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        if saved.is_some() {
            app.pending_improve_mode_session = Some(id);
        }
        return;
    }
    app.push_display_message(DisplayMessage::error(format!(
        "Could not save the loop mode. Resume may not work after reopening this session: {error}"
    )));
}

pub(super) fn reload_marker_active() -> bool {
    crate::server::reload_marker_active(RELOAD_MARKER_MAX_AGE)
}
