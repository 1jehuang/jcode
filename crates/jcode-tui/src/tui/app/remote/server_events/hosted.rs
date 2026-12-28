use super::{App, DisplayMessage, RemoteConnection, RemoteEventState, ServerEvent};

// A scoped terminal still owns the active turn until dispatch returns. It
// needs the same session checks as an idle viewer, not the idle checks.
pub(super) fn synced_hosted_session<'a>(
    app: &App,
    remote: &'a impl RemoteEventState,
) -> Option<&'a str> {
    let session = remote.connected_session_id()?;
    (app.is_remote
        && !app.is_replay
        && !crate::tui::is_ssh_remote()
        && app.is_serverless_session()
        && !app.remote_session_facts_provisional
        && remote.has_loaded_history()
        && app.remote_session_id.as_deref() == Some(session))
    .then_some(session)
}

pub(in crate::tui::app::remote) fn hosted_viewer(
    app: &App,
    remote: &impl RemoteEventState,
    session: &str,
) -> bool {
    synced_hosted_session(app, remote) == Some(session)
        && !app.is_processing
        && app.current_message_id.is_none()
        && app.remote_turn_fence.active.is_none()
        && !app.pending_turn
}

// An idle History only describes the daemon's stream. A receipt watcher can
// still own the previous request. Guard both automatic drains before either
// can echo a local prompt, and never disturb a real, currently running turn.
pub(in crate::tui::app::remote) fn hold_for_hosted_receipt(
    app: &mut App,
    remote: &impl RemoteEventState,
) -> bool {
    if !app.has_automatic_input()
        || !remote
            .connected_session_id()
            .is_some_and(|id| hosted_viewer(app, remote, id))
    {
        return false;
    }
    // A local reload directive can predate the provider identity. Neither
    // drain may deliver it, even if the watcher already cleared pending.
    if app.reload_recovery_blocks_queue() {
        app.hold_hosted_reload_input();
        return true;
    }
    let Some(notice) = app.hosted_input_block() else {
        return false;
    };
    app.push_display_message(DisplayMessage::system(notice));
    app.hold_hosted_followups();
    true
}

pub(in crate::tui::app::remote) fn take_hosted_refresh(
    app: &mut App,
    remote: &RemoteConnection,
) -> bool {
    let Some((session, witness)) = app.idle_hibernation.hosted_refresh.take() else {
        return false;
    };
    if !hosted_viewer(app, remote, &session)
        || !crate::serverless_client::verified_history_refresh(&session, &witness)
    {
        return false;
    }
    app.idle_hibernation.last_hosted_refresh = Some(witness);
    true
}

pub(super) fn show_unknown_turn(app: &mut App, session: &str) -> bool {
    // Read the current local receipt, never a code in an event or saved chat.
    let Some(warning) = crate::serverless_client::unknown_turn_warning(session) else {
        return false;
    };
    app.expire_local_resume_offer();
    const TITLE: &str = "Hosted turn";
    if !app.display_messages().last().is_some_and(|row| {
        row.role == "system" && row.title.as_deref() == Some(TITLE) && row.content == warning
    }) {
        app.push_display_message(DisplayMessage::system(warning).with_title(TITLE));
    }
    true
}

// A daemon admission error can be unscoped while another window owns the
// active stream. In either case, an unknown result is not a busy rejection.
pub(super) fn hold_unknown_hosted_send(
    app: &mut App,
    stop: Option<crate::network_retry::HostedTurnStop>,
) -> bool {
    if !matches!(stop, Some(crate::network_retry::HostedTurnStop::Unknown))
        || !app.hosted_input_guard()
    {
        return false;
    }
    app.hold_hosted_followups();
    true
}

pub(super) fn hosted_notice(
    app: &mut App,
    remote: &impl RemoteEventState,
    event: &ServerEvent,
) -> Option<bool> {
    let ServerEvent::Notification {
        from_session,
        from_name,
        message,
        notification_type:
            crate::protocol::NotificationType::Message {
                scope,
                channel: Some(channel),
                ..
            },
    } = event
    else {
        return None;
    };
    let (kind, target) = channel.split_once('/')?;
    if !matches!(kind, "hosted-history" | "hosted-status") {
        return None;
    }
    if from_session != "jcode"
        || from_name.as_deref() != Some("Serverless")
        || scope.as_deref() != Some("background_activity")
    {
        return Some(false);
    }
    if kind == "hosted-status" {
        if !hosted_viewer(app, remote, target) {
            return Some(false);
        }
        let Some(status) = crate::serverless_client::known_reopen_status(message) else {
            return Some(false);
        };
        app.set_status_notice(status);
        return Some(true);
    }
    let Some((session, witness)) = target.split_once('/') else {
        return Some(false);
    };
    if !hosted_viewer(app, remote, session)
        || app.idle_hibernation.last_hosted_refresh.as_deref() == Some(witness)
        || !crate::serverless_client::verified_history_refresh(session, witness)
    {
        return Some(false);
    }
    app.idle_hibernation.hosted_refresh = Some((session.to_owned(), witness.to_owned()));
    Some(true)
}
