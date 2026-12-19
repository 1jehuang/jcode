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
    let saved = mode.map(session_improve_mode_for);
    app.improve_mode = mode;
    app.session.improve_mode = saved;
    app.pending_improve_mode_session = None;
    let Err(error) = persist_remote_session_metadata(app, |session| session.improve_mode = saved)
    else {
        return;
    };

    // Untouched sessions have no file. The command itself will start the
    // first turn, so don't block it or write the client's shadow transcript.
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        if mode.is_some() {
            app.pending_improve_mode_session = app.reconnect_target_session_id();
        }
        return;
    }
    app.push_display_message(DisplayMessage::error(format!(
        "Could not save the loop mode. Resume may not work after reopening this session: {error}"
    )));
}

pub(super) fn flush_pending_improve_mode(app: &mut App) {
    if let Some(id) = app.pending_improve_mode_session.take()
        && app.remote_session_id.as_ref() == Some(&id)
    {
        set_remote_improve_mode(app, app.improve_mode);
    }
}

pub(super) fn reload_marker_active() -> bool {
    crate::server::reload_marker_active(RELOAD_MARKER_MAX_AGE)
}
