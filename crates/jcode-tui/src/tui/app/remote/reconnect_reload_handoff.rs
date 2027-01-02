use super::{
    App, ConnectOutcome, RELOAD_MARKER_MAX_AGE, RemoteRunState, disconnected_input,
    disconnected_redraw_interval, recover_reloading_server, reload_handoff_active,
    reload_wait_status_message, set_disconnect_status_message,
};
use crate::bus::BusReceiver;
use crate::tui::app::RemoteStartupPhase;
use crate::tui::terminal_events::EventStream;
use anyhow::Result;
use ratatui::DefaultTerminal;
use std::time::Instant;

pub(super) async fn wait_for_reload_handoff_before_reconnect(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    event_stream: &mut EventStream,
    bus: &mut BusReceiver,
    state: &mut RemoteRunState,
) -> Result<Option<ConnectOutcome>> {
    if app.awaiting_local_history() || !reload_handoff_active(state) {
        return Ok(None);
    }

    // The marker stays `SocketReady` for up to RELOAD_MARKER_MAX_AGE after a
    // reload completes. Any client launched in that window would otherwise
    // flash "Waiting for reload handoff..." (an extra notice row that shoved
    // the layout) even though the replacement server is already serving.
    if !state.server_reload_in_progress
        && crate::server::recent_reload_state(RELOAD_MARKER_MAX_AGE)
            .is_some_and(|marker| marker.phase == crate::server::ReloadPhase::SocketReady)
    {
        return Ok(None);
    }

    state.disconnect_start.get_or_insert_with(Instant::now);
    app.set_remote_startup_phase(RemoteStartupPhase::WaitingForReload);
    app.set_status_notice("Waiting for reload handoff...");
    let detail = state
        .last_disconnect_reason
        .as_deref()
        .unwrap_or("server reload in progress");
    set_disconnect_status_message(app, state, reload_wait_status_message(app, state, detail));
    app.draw_connecting(terminal)?;

    let socket_path = crate::server::socket_path();
    match crate::server::inspect_reload_wait_status(
        &socket_path,
        RELOAD_MARKER_MAX_AGE,
        state.last_reload_pid,
    )
    .await
    {
        crate::server::ReloadWaitStatus::Ready => {
            crate::logging::info(&format!(
                "Reconnect reload handoff: ready before next connect attempt (state={})",
                crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
            ));
            Ok(None)
        }
        crate::server::ReloadWaitStatus::Failed(detail) => {
            crate::logging::warn(&format!(
                "Reconnect reload handoff pre-check: failed detail={:?} state={}",
                detail,
                crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
            ));
            let detail = detail.unwrap_or_else(|| {
                "reload failed before the replacement server became ready; starting replacement server"
                    .to_string()
            });
            if recover_reloading_server(app, terminal, state, &detail).await? {
                Ok(Some(ConnectOutcome::Retry))
            } else {
                Ok(None)
            }
        }
        crate::server::ReloadWaitStatus::Idle => {
            crate::logging::warn(&format!(
                "Reconnect reload handoff pre-check: idle without ready server state={}",
                crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
            ));
            if recover_reloading_server(
                app,
                terminal,
                state,
                "reload ended without a ready replacement server; starting replacement server",
            )
            .await?
            {
                Ok(Some(ConnectOutcome::Retry))
            } else {
                Ok(None)
            }
        }
        crate::server::ReloadWaitStatus::Waiting { pid } => {
            state.last_reload_pid = pid;
            crate::logging::info(&format!(
                "Reconnect wait: pausing reconnect attempts for reload lifecycle event (pid={:?}, state={})",
                pid,
                crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
            ));
            let wait = crate::server::wait_for_reload_handoff_event(pid, &socket_path);
            tokio::pin!(wait);
            let mut redraw = disconnected_redraw_interval(false, state);
            loop {
                tokio::select! {
                    _ = &mut wait => break,
                    quit = disconnected_input(app, terminal, event_stream, bus, &mut redraw) => {
                        if quit? {
                            return Ok(Some(ConnectOutcome::Quit));
                        }
                    }
                }
            }
            Ok(Some(ConnectOutcome::Retry))
        }
    }
}
