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
    // The daemon owns this session's files; a full save here could delete
    // journal entries it appended after our load.
    session.save_metadata_append_only()?;
    // The write above needs the complete authoritative session. Do not undo
    // the startup stub by retaining a second transcript on /save or mode changes.
    session.strip_transcript_for_remote_client();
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

pub(super) fn flush_pending_improve_mode(app: &mut App, remote: &mut impl RemoteEventState) {
    let Some(id) = app.pending_improve_mode_session.take() else {
        return;
    };
    if app.remote_session_id.as_ref() != Some(&id) {
        return;
    }
    let saved = app.improve_mode.map(session_improve_mode_for);
    // The daemon's in-memory session owns later writes. Without this it
    // would persist its old mode on its next save and undo the write below.
    remote.set_improve_mode(saved);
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

#[test]
fn remote_metadata_changes_keep_history_on_disk_but_not_in_the_stub() {
    let _lock = crate::storage::lock_test_env();
    let dir = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", dir.path());
    let id = "session_metadata_stub";
    let mut session = crate::session::Session::create_with_id(id.into(), None, None);
    session.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "preserve this history".repeat(1024),
            cache_control: None,
        }],
    );
    session.save().unwrap();
    let expected = serde_json::to_value(&session.messages).unwrap();
    let mut app = App::new_for_remote(Some(id.to_owned()));
    let displayed = app.display_messages()[0].content.clone();
    for save in [true, false] {
        persist_remote_session_metadata(&mut app, |full| {
            assert_eq!(full.messages.len(), 1);
            if save {
                full.mark_saved(Some("bookmark".into()));
            } else {
                full.unmark_saved();
            }
        })
        .unwrap();
        assert_eq!(app.session.saved, save);
        assert_eq!(app.display_messages()[0].content, displayed);
        assert_eq!(app.session.messages.capacity(), 0);
        let on_disk = crate::session::Session::load(id).unwrap();
        assert_eq!(on_disk.saved, save);
        assert_eq!(serde_json::to_value(&on_disk.messages).unwrap(), expected);
    }
}

pub(super) fn reload_marker_active() -> bool {
    crate::server::reload_marker_active(RELOAD_MARKER_MAX_AGE)
}
