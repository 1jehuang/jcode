use super::{
    App, DisplayMessage, ProcessingStatus, handle_terminal_event_while_disconnected,
    process_remote_followups,
};
use crate::tool::selfdev::ReloadContext;
use crate::tui::app::PendingReloadReconnectStatus;
use crate::tui::backend::{RemoteConnection, RemoteDisconnectReason};
use crate::tui::terminal_events::EventStream;
use anyhow::Result;
use futures::StreamExt;
use ratatui::DefaultTerminal;
use std::time::{Duration, Instant};
use tokio::time::MissedTickBehavior;

const RELOAD_MARKER_MAX_AGE: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(in crate::tui::app) struct RemoteRunState {
    pub reconnect_attempts: u32,
    pub disconnect_msg_idx: Option<usize>,
    pub disconnect_start: Option<Instant>,
    pub initial_server_start: bool,
    pub last_disconnect_reason: Option<String>,
    pub server_reload_in_progress: bool,
    pub reload_recovery_attempted: bool,
    pub last_reload_pid: Option<u32>,
    /// When this client last tried to start a replacement for a server that
    /// vanished outside a reload. Throttles respawns (issue #1887).
    pub last_dead_server_respawn: Option<Instant>,
}

/// Failed attempts before a client concludes the server is gone, not restarting.
const DEAD_SERVER_RESPAWN_MIN_ATTEMPTS: u32 = 3;
/// Minimum spacing between replacement-server spawns from one client.
const DEAD_SERVER_RESPAWN_INTERVAL: Duration = Duration::from_secs(60);
/// After this long disconnected, redraw much less often. Nothing on screen
/// changes between attempts except spinners, and a large transcript makes each
/// full redraw expensive enough to hold a core when it runs forever (#1887).
const LONG_DISCONNECT_THRESHOLD: Duration = Duration::from_secs(30);
const LONG_DISCONNECT_REDRAW: Duration = Duration::from_secs(5);

pub(in crate::tui::app) fn should_respawn_dead_server(
    state: &RemoteRunState,
    ssh_remote: bool,
    now: Instant,
) -> bool {
    !ssh_remote
        && !state.initial_server_start
        && !state.server_reload_in_progress
        && state.reconnect_attempts >= DEAD_SERVER_RESPAWN_MIN_ATTEMPTS
        && state
            .last_dead_server_respawn
            .is_none_or(|at| now.duration_since(at) >= DEAD_SERVER_RESPAWN_INTERVAL)
}

#[expect(
    clippy::large_enum_variant,
    reason = "connected outcome carries a live RemoteConnection while the small control variants remain simple"
)]
pub(in crate::tui::app) enum ConnectOutcome {
    Connected(RemoteConnection),
    Retry,
    Quit,
}

pub(in crate::tui::app) enum PostConnectOutcome {
    Ready,
    Quit,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::tui::app) struct ReloadReconnectHints {
    pub reload_ctx_for_session: Option<ReloadContext>,
    pub has_client_reload_marker: bool,
}

pub(super) fn format_disconnect_reason(reason: &RemoteDisconnectReason) -> String {
    match reason {
        RemoteDisconnectReason::PeerClosed => "server closed the connection".to_string(),
        RemoteDisconnectReason::Io(err) => {
            let lowered = err.to_lowercase();
            if lowered.contains("connection reset") {
                "connection reset by server".to_string()
            } else if lowered.contains("broken pipe") {
                "broken pipe while talking to server".to_string()
            } else if lowered.contains("timed out") {
                "connection timed out".to_string()
            } else {
                err.clone()
            }
        }
        RemoteDisconnectReason::Protocol(err) => {
            format!("protocol error while reading server event: {}", err)
        }
    }
}

pub(in crate::tui::app) fn should_allow_reconnect_takeover(
    app: &App,
    state: &RemoteRunState,
    session_to_resume: Option<&str>,
) -> bool {
    if state.reconnect_attempts == 0 {
        return false;
    }

    let Some(session_to_resume) = session_to_resume else {
        return false;
    };

    app.remote_session_id
        .as_deref()
        .map(|remote_session_id| remote_session_id == session_to_resume)
        .unwrap_or(false)
}

pub(super) fn reconnect_status_message(app: &App, state: &RemoteRunState, detail: &str) -> String {
    let elapsed = state
        .disconnect_start
        .map(|start| start.elapsed())
        .unwrap_or_default();
    let elapsed_str = if elapsed.as_secs() < 60 {
        format!("{}s", elapsed.as_secs())
    } else {
        format!("{}m {}s", elapsed.as_secs() / 60, elapsed.as_secs() % 60)
    };

    let session_name = app
        .remote_session_id
        .as_ref()
        .and_then(|id| crate::id::extract_session_name(id))
        .or_else(|| {
            app.resume_session_id
                .as_ref()
                .and_then(|id| crate::id::extract_session_name(id))
        });
    let resume_hint = if let Some(host) = crate::tui::ssh_remote_host() {
        let id = app
            .remote_session_id
            .as_deref()
            .or(app.resume_session_id.as_deref())
            .unwrap_or("pending");
        format!(" · SSH {host} · remote session {id}")
    } else if let Some(name) = &session_name {
        format!(" · resume: jcode --resume {}", name)
    } else {
        String::new()
    };

    format!(
        "⚡ Connection lost - retrying (attempt {}, {}) - {}{}",
        state.reconnect_attempts.max(1),
        elapsed_str,
        detail,
        resume_hint,
    )
}

pub(super) fn reload_wait_status_message(
    app: &App,
    state: &RemoteRunState,
    detail: &str,
) -> String {
    let elapsed = state
        .disconnect_start
        .map(|start| start.elapsed())
        .unwrap_or_default();
    let elapsed_str = if elapsed.as_secs() < 60 {
        format!("{}s", elapsed.as_secs())
    } else {
        format!("{}m {}s", elapsed.as_secs() / 60, elapsed.as_secs() % 60)
    };

    let session_name = app
        .remote_session_id
        .as_ref()
        .and_then(|id| crate::id::extract_session_name(id))
        .or_else(|| {
            app.resume_session_id
                .as_ref()
                .and_then(|id| crate::id::extract_session_name(id))
        });
    let resume_hint = if let Some(host) = crate::tui::ssh_remote_host() {
        let id = app
            .remote_session_id
            .as_deref()
            .or(app.resume_session_id.as_deref())
            .unwrap_or("pending");
        format!(" · SSH {host} · remote session {id}")
    } else if let Some(name) = &session_name {
        format!(" · resume: jcode --resume {}", name)
    } else {
        String::new()
    };

    format!(
        "⚡ Server reload in progress - waiting for handoff ({}) - {}{}",
        elapsed_str, detail, resume_hint,
    )
}

fn set_disconnect_status_message(app: &mut App, state: &mut RemoteRunState, content: String) {
    if let Some(idx) = state.disconnect_msg_idx {
        let _ = app.replace_display_message_content(idx, content);
    } else {
        app.push_display_message(DisplayMessage {
            role: "system".to_string(),
            content,
            tool_calls: Vec::new(),
            duration_secs: None,
            title: None,
            tool_data: None,
        });
        state.disconnect_msg_idx = Some(app.display_messages.len() - 1);
    }
}

pub(in crate::tui::app) fn disconnected_redraw_period(
    initial_connect: bool,
    disconnected_for: Option<Duration>,
) -> Duration {
    if initial_connect {
        crate::tui::REDRAW_REMOTE_STARTUP
    } else if disconnected_for.is_some_and(|elapsed| elapsed >= LONG_DISCONNECT_THRESHOLD) {
        LONG_DISCONNECT_REDRAW
    } else {
        Duration::from_millis(1000)
    }
}

fn disconnected_redraw_interval(
    initial_connect: bool,
    state: &RemoteRunState,
) -> tokio::time::Interval {
    let period = disconnected_redraw_period(
        initial_connect,
        state.disconnect_start.map(|start| start.elapsed()),
    );
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

pub(in crate::tui::app) fn reload_handoff_active(state: &RemoteRunState) -> bool {
    !crate::tui::is_ssh_remote()
        && (state.server_reload_in_progress || super::session_persistence::reload_marker_active())
}

pub(in crate::tui::app) fn should_use_same_session_fast_path(
    reconnected_after_disconnect: bool,
    session_to_resume: Option<&str>,
    remote_session_id: Option<&str>,
    has_display_messages: bool,
    reload_reconnect_needs_server_history: bool,
) -> bool {
    reconnected_after_disconnect
        && !reload_reconnect_needs_server_history
        && session_to_resume
            .zip(remote_session_id)
            .map(|(resume_id, remote_id)| resume_id == remote_id)
            .unwrap_or(false)
        && has_display_messages
}

async fn wait_for_reload_handoff_before_reconnect(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    event_stream: &mut EventStream,
    state: &mut RemoteRunState,
) -> Result<Option<ConnectOutcome>> {
    if !reload_handoff_active(state) {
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
    app.set_remote_startup_phase(super::super::RemoteStartupPhase::WaitingForReload);
    app.set_status_notice("Waiting for reload handoff...");
    let detail = state
        .last_disconnect_reason
        .as_deref()
        .unwrap_or("server reload in progress");
    set_disconnect_status_message(app, state, reload_wait_status_message(app, state, detail));
    terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;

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
                    _ = redraw.tick() => {
                        terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;
                    }
                    event = event_stream.next() => {
                        if handle_terminal_event_while_disconnected(app, terminal, event)? {
                            return Ok(Some(ConnectOutcome::Quit));
                        }
                    }
                }
            }
            Ok(Some(ConnectOutcome::Retry))
        }
    }
}

async fn recover_reloading_server(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    state: &mut RemoteRunState,
    detail: &str,
) -> Result<bool> {
    if crate::tui::is_ssh_remote()
        || state.reload_recovery_attempted
        || crate::server_spawn::is_running().await
    {
        return Ok(false);
    }

    state.reload_recovery_attempted = true;
    state.last_disconnect_reason = Some(detail.to_string());

    let content = reconnect_status_message(app, state, detail);
    if let Some(idx) = state.disconnect_msg_idx {
        let _ = app.replace_display_message_content(idx, content);
    } else {
        app.push_display_message(DisplayMessage::system(content));
        state.disconnect_msg_idx = Some(app.display_messages.len() - 1);
    }
    terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;

    crate::logging::warn(&format!(
        "Reload reconnect failed definitively ({}); spawning a replacement shared server",
        detail
    ));

    match crate::server_spawn::spawn_default_server().await {
        Ok(()) => {
            state.initial_server_start = true;
            state.last_disconnect_reason =
                Some("replacement server started; reconnecting".to_string());
            crate::logging::info("Replacement shared server started after stalled reload");
            Ok(true)
        }
        Err(error) => {
            state.last_disconnect_reason = Some(format!(
                "reload recovery failed while starting server: {}",
                error
            ));
            crate::logging::error(&format!(
                "Failed to start replacement server after reload failure: {}",
                error
            ));
            Ok(false)
        }
    }
}

/// Start a replacement when the server disappeared outside a reload.
///
/// Without this, a client whose daemon crashed or idle-exited (or whose
/// registry/pipe state went stale on Windows) retried forever against nothing
/// (issue #1887). Only spawns when no listener answers on the socket, so a slow
/// but live server is never duplicated.
async fn respawn_dead_server(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    state: &mut RemoteRunState,
) -> Result<bool> {
    if crate::server_spawn::BACKGROUND_STARTUP.pending()?
        || !should_respawn_dead_server(state, crate::tui::is_ssh_remote(), Instant::now())
        || reload_handoff_active(state)
        || crate::server_spawn::is_running().await
    {
        return Ok(false);
    }
    state.last_dead_server_respawn = Some(Instant::now());

    let detail = "server is not running; starting a replacement server";
    set_disconnect_status_message(app, state, reconnect_status_message(app, state, detail));
    terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;
    crate::logging::warn(&format!(
        "Reconnect: no live server after {} attempts; spawning a replacement shared server",
        state.reconnect_attempts
    ));

    let socket_path = crate::server::socket_path();
    if crate::server::reap_stale_socket_if_dead(&socket_path).await {
        crate::logging::info("Reconnect: reaped stale socket before respawn");
    }

    match crate::server_spawn::spawn_default_server().await {
        Ok(()) => {
            state.initial_server_start = true;
            state.last_disconnect_reason =
                Some("replacement server started; reconnecting".to_string());
            crate::logging::info("Replacement shared server started after server loss");
            Ok(true)
        }
        Err(error) => {
            state.last_disconnect_reason =
                Some(format!("failed to start a replacement server: {error}"));
            crate::logging::error(&format!(
                "Failed to start replacement server after server loss: {error}"
            ));
            Ok(false)
        }
    }
}

pub(in crate::tui::app) async fn connect_with_retry(
    app: &mut App,
    terminal: &mut DefaultTerminal,
    event_stream: &mut EventStream,
    state: &mut RemoteRunState,
    session_to_resume: Option<&str>,
    remote_working_dir: Option<&str>,
) -> Result<ConnectOutcome> {
    crate::server_spawn::BACKGROUND_STARTUP.pending()?;
    if let Some(outcome) =
        wait_for_reload_handoff_before_reconnect(app, terminal, event_stream, state).await?
    {
        return Ok(outcome);
    }

    let client_has_local_history = !crate::tui::is_ssh_remote()
        && session_to_resume.is_some()
        && !app.display_messages().is_empty();
    let history_base =
        session_to_resume.and_then(|session_id| app.take_history_base_for_subscribe(session_id));
    let client_instance_id = app.remote_client_instance_id.clone();
    let allow_session_takeover = should_allow_reconnect_takeover(app, state, session_to_resume);
    let connect = RemoteConnection::connect_with_session(
        session_to_resume,
        Some(client_instance_id.as_str()),
        client_has_local_history,
        history_base,
        allow_session_takeover,
        remote_working_dir,
    );
    crate::logging::info(&format!(
        "Remote reconnect attempt: resume={:?}, reconnect_attempts={}, client_instance_id={}, local_history={}, allow_takeover={}",
        session_to_resume,
        state.reconnect_attempts,
        client_instance_id,
        client_has_local_history,
        allow_session_takeover,
    ));
    tokio::pin!(connect);
    let mut redraw = disconnected_redraw_interval(state.reconnect_attempts == 0, state);

    match loop {
        tokio::select! {
            result = &mut connect => break result,
            _ = redraw.tick() => {
                terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;
            }
            event = event_stream.next() => {
                if handle_terminal_event_while_disconnected(app, terminal, event)? {
                    return Ok(ConnectOutcome::Quit);
                }
            }
        }
    } {
        Ok(remote) => {
            // Request IDs are scoped to a connection. Old acknowledgements cannot
            // arrive on this new socket and must not swallow a new turn's Done.
            app.usage_reset.invalidate_requests.clear();
            crate::logging::info(&format!(
                "[TIMING] remote bootstrap: connected after {}ms (resume={:?}, reconnect_attempts={})",
                app.app_started.elapsed().as_millis(),
                session_to_resume,
                state.reconnect_attempts
            ));
            if let Some(idx) = state.disconnect_msg_idx.take() {
                let _ = app.remove_display_message(idx);
            }
            state.disconnect_start = None;
            state.last_disconnect_reason = None;
            state.reload_recovery_attempted = false;
            state.last_reload_pid = None;
            state.last_dead_server_respawn = None;
            Ok(ConnectOutcome::Connected(remote))
        }
        Err(e) => {
            if state.reconnect_attempts == 0 && !app.server_spawning {
                if let Some(host) = crate::tui::ssh_remote_host() {
                    return Err(anyhow::anyhow!(
                        "Failed to connect to the SSH adapter for {host}: {e}"
                    ));
                }
                return Err(anyhow::anyhow!(
                    "Failed to connect to server. Is `jcode serve` running? Error: {}",
                    e
                ));
            }

            let is_initial_server_start = app.server_spawning && state.reconnect_attempts == 0;
            if app.server_spawning && state.reconnect_attempts == 0 {
                state.initial_server_start = true;
                app.server_spawning = false;
            }
            state.reconnect_attempts += 1;
            state.disconnect_start.get_or_insert_with(Instant::now);

            let msg_content = if is_initial_server_start || state.initial_server_start {
                app.set_remote_startup_phase(super::super::RemoteStartupPhase::StartingServer);
                "⏳ Starting server...".to_string()
            } else {
                app.set_remote_startup_phase(super::super::RemoteStartupPhase::Reconnecting {
                    attempt: state.reconnect_attempts,
                });
                let fallback_reason = e.root_cause().to_string();
                reconnect_status_message(
                    app,
                    state,
                    state
                        .last_disconnect_reason
                        .as_deref()
                        .unwrap_or(fallback_reason.as_str()),
                )
            };

            set_disconnect_status_message(app, state, msg_content);
            terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;

            if reload_handoff_active(state) {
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
                            "Reconnect reload handoff: ready immediately (state={})",
                            crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
                        ));
                        return Ok(ConnectOutcome::Retry);
                    }
                    crate::server::ReloadWaitStatus::Failed(detail) => {
                        crate::logging::warn(&format!(
                            "Reconnect reload handoff: failed detail={:?} state={}",
                            detail,
                            crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
                        ));
                        let detail = detail.unwrap_or_else(|| {
                            "reload failed before the replacement server became ready; starting replacement server"
                                .to_string()
                        });
                        if recover_reloading_server(app, terminal, state, &detail).await? {
                            return Ok(ConnectOutcome::Retry);
                        }
                    }
                    crate::server::ReloadWaitStatus::Idle => {
                        crate::logging::warn(&format!(
                            "Reconnect reload handoff: idle without ready server state={}",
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
                            return Ok(ConnectOutcome::Retry);
                        }
                    }
                    crate::server::ReloadWaitStatus::Waiting { pid } => {
                        state.last_reload_pid = pid;
                        crate::logging::info(&format!(
                            "Reconnect wait: awaiting reload lifecycle event (pid={:?}, state={})",
                            pid,
                            crate::server::reload_state_summary(RELOAD_MARKER_MAX_AGE)
                        ));
                        let wait = crate::server::wait_for_reload_handoff_event(pid, &socket_path);
                        tokio::pin!(wait);
                        let mut redraw = disconnected_redraw_interval(false, state);
                        loop {
                            tokio::select! {
                                _ = &mut wait => break,
                                _ = redraw.tick() => {
                                    terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;
                                }
                                event = event_stream.next() => {
                                    if handle_terminal_event_while_disconnected(
                                        app,
                                        terminal,
                                        event,
                                    )? {
                                        return Ok(ConnectOutcome::Quit);
                                    }
                                }
                            }
                        }
                        return Ok(ConnectOutcome::Retry);
                    }
                }
            } else if respawn_dead_server(app, terminal, state).await? {
                return Ok(ConnectOutcome::Retry);
            }

            let startup_pending = crate::server_spawn::BACKGROUND_STARTUP.pending()?;
            let backoff = reconnect_backoff(
                state.initial_server_start,
                state.reconnect_attempts,
                startup_pending,
            );
            if !startup_pending && state.reconnect_attempts > 20 {
                state.initial_server_start = false;
            }
            let sleep = tokio::time::sleep(backoff);
            tokio::pin!(sleep);
            let mut redraw = disconnected_redraw_interval(false, state);
            let queued_before_wait = app.queued_messages.len();
            loop {
                tokio::select! {
                    _ = &mut sleep => break,
                    _ = redraw.tick() => {
                        terminal.draw(|frame| crate::tui::ui::draw(frame, app))?;
                    }
                    event = event_stream.next() => {
                        if handle_terminal_event_while_disconnected(
                            app,
                            terminal,
                            event,
                        )? {
                            return Ok(ConnectOutcome::Quit);
                        }
                        // Enter must wake the retry timer, while ordinary editing,
                        // empty submissions and local commands leave it alone.
                        if submitted_during_backoff(queued_before_wait, app.queued_messages.len()) {
                            break;
                        }
                    }
                }
            }

            Ok(ConnectOutcome::Retry)
        }
    }
}

// A slow but bounded cloud bootstrap is not a lost connection. Keep probing
// promptly until it completes instead of backing off for 30 seconds just as
// its socket becomes ready.
fn reconnect_backoff(initial_start: bool, attempts: u32, startup_pending: bool) -> Duration {
    if startup_pending || (initial_start && attempts <= 20) || attempts <= 2 {
        Duration::from_millis(100)
    } else {
        Duration::from_secs((1u64 << (attempts - 2).min(5)).min(30))
    }
}

#[cfg(test)]
mod startup_backoff_tests {
    use super::*;

    #[test]
    fn slow_cloud_bootstrap_never_enters_disconnect_backoff() {
        for attempts in [0, 2, 20, 21, 22, 100, u32::MAX] {
            assert_eq!(
                reconnect_backoff(true, attempts, true),
                Duration::from_millis(100)
            );
        }
    }

    #[test]
    fn ordinary_disconnects_keep_exponential_backoff() {
        assert_eq!(
            reconnect_backoff(false, 2, false),
            Duration::from_millis(100)
        );
        assert_eq!(reconnect_backoff(false, 3, false), Duration::from_secs(2));
        assert_eq!(
            reconnect_backoff(true, 20, false),
            Duration::from_millis(100)
        );
        assert_eq!(reconnect_backoff(true, 22, false), Duration::from_secs(30));
    }
}

pub(super) fn submitted_during_backoff(before: usize, after: usize) -> bool {
    after > before
}

pub(in crate::tui::app) async fn handle_post_connect<B: ratatui::backend::Backend>(
    app: &mut App,
    terminal: &mut ratatui::Terminal<B>,
    remote: &mut RemoteConnection,
    state: &mut RemoteRunState,
    session_to_resume: Option<&str>,
) -> Result<PostConnectOutcome> {
    crate::logging::info(&format!(
        "Reload check: session_to_resume={:?}, remote_session_id={:?}, reconnect_attempts={}",
        session_to_resume, app.remote_session_id, state.reconnect_attempts
    ));
    let hints = load_reload_reconnect_hints(app, session_to_resume);
    let has_reload_ctx_for_session = hints.reload_ctx_for_session.is_some();
    if state.reconnect_attempts > 0 {
        if let Some(disconnect_start) = state.disconnect_start {
            crate::logging::info(&format!(
                "Reload reconnect succeeded after {}ms (attempts={})",
                disconnect_start.elapsed().as_millis(),
                state.reconnect_attempts
            ));
        }
        if app.reload_info.is_empty()
            && let Some(ctx) = hints.reload_ctx_for_session.as_ref()
        {
            app.reload_info.push(ctx.reconnect_notice_line());
        }

        let must_reload_client = !crate::tui::is_ssh_remote()
            && (state.server_reload_in_progress || app.has_newer_binary());

        if must_reload_client {
            app.push_display_message(DisplayMessage::system(
                "Server reloaded. Reloading client binary...".to_string(),
            ));
            terminal
                .draw(|frame| crate::tui::ui::draw(frame, app))
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            // Resolve the real session id (see `reload_handoff_session_id`):
            // prefer the live id, then a deferred-history id, then the launch
            // resume target, and only fabricate as a last resort. Fabricating
            // eagerly here was the root cause of issue #328.
            let session_id = app.reload_handoff_session_id();
            if (has_reload_ctx_for_session || !app.reload_info.is_empty())
                && let Ok(jcode_dir) = crate::storage::jcode_dir()
            {
                let marker = jcode_dir.join(format!("client-reload-pending-{}", session_id));
                let info = if app.reload_info.is_empty() {
                    "reload".to_string()
                } else {
                    app.reload_info.join("\n")
                };
                let _ = std::fs::write(&marker, &info);
                crate::logging::info(&format!(
                    "Wrote client-reload-pending marker for {} before re-exec",
                    session_id
                ));
            }
            app.save_input_for_reload(&session_id);
            super::server_events::record_auto_reload_attempt();
            app.reload_requested = Some(session_id);
            app.should_quit = true;
            return Ok(PostConnectOutcome::Quit);
        }

        let reload_details = if !app.reload_info.is_empty() {
            format!(" {}", app.reload_info.join(" · "))
        } else if has_reload_ctx_for_session {
            " Reload context restored.".to_string()
        } else {
            String::new()
        };

        app.push_display_message(DisplayMessage::system(format!(
            "✓ Reconnected successfully.{}",
            reload_details
        )));
    }

    let reload_ctx_available = hints.reload_ctx_for_session.is_some();
    let history_already_loaded = remote.has_loaded_history();
    let reload_reconnect_needs_server_history = state.server_reload_in_progress
        && !reload_ctx_available
        && !hints.has_client_reload_marker
        && !history_already_loaded;
    let same_session_reload_fast_path = !crate::tui::is_ssh_remote()
        && should_use_same_session_fast_path(
            state.reconnect_attempts > 0,
            session_to_resume,
            app.remote_session_id.as_deref(),
            !app.display_messages.is_empty(),
            reload_reconnect_needs_server_history,
        );

    if reload_reconnect_needs_server_history {
        app.pending_reload_reconnect_status = Some(PendingReloadReconnectStatus::AwaitingHistory {
            session_id: session_to_resume.map(str::to_string),
        });
        app.push_display_message(DisplayMessage::system(
            "Reload complete - checking restored history to decide whether continuation is needed."
                .to_string(),
        ));
        ReloadContext::log_recovery_outcome(
            "tui_reconnect",
            session_to_resume.unwrap_or("unknown"),
            "deferred",
            "reload reconnect without local reload context; waiting for server history payload to determine continuation",
        );
    }

    if same_session_reload_fast_path
        || hints.has_client_reload_marker
        || (reload_ctx_available && history_already_loaded)
    {
        finalize_reload_reconnect(app, session_to_resume, hints, state.reconnect_attempts > 0);
    } else if reload_ctx_available {
        ReloadContext::log_recovery_outcome(
            "tui_reconnect",
            session_to_resume.unwrap_or("unknown"),
            "deferred",
            "waiting for server history payload to deliver reload recovery directive",
        );
        app.reload_info.clear();
    }

    state.reconnect_attempts = 0;
    state.initial_server_start = false;
    state.server_reload_in_progress = false;

    if same_session_reload_fast_path {
        crate::logging::info(
            "Same-session reload fast path: skipping blocking History wait and reusing local display state",
        );
        remote.mark_history_loaded();
        app.clear_remote_startup_phase();
        app.clear_remote_history_wait();
    } else if !remote.has_loaded_history() {
        app.set_remote_startup_phase(super::super::RemoteStartupPhase::LoadingSession);
        // Start a fresh history-recovery budget for this connection so the
        // watchdog can re-request the bootstrap History payload if it never
        // arrives (otherwise the session is stuck on "loading session…" until
        // the user runs /restart).
        app.begin_remote_history_wait();
    } else {
        app.clear_remote_startup_phase();
        app.clear_remote_history_wait();
    }

    // Hydrate route metadata as part of connection bootstrap, not when the
    // user opens `/model`. History intentionally carries names only, so without
    // this follow-up the public picker exposes generic `remote-catalog` rows.
    // Request ordering keeps the authoritative History snapshot ahead of this
    // expanded catalog response on a newly connected transport.
    //
    // The catalog is ~1MB. Requesting it alongside the bootstrap made every
    // reconnecting client compete with every other client's History during a
    // reload storm. Wait for History first; the tick sends it once loaded.
    if remote.has_loaded_history() {
        if let Err(error) = remote.request_model_catalog().await {
            crate::logging::warn(&format!(
                "Failed to hydrate model routes during remote bootstrap: {error}"
            ));
        }
    } else {
        app.model_catalog_after_history = true;
    }

    if let Some(model_spec) = app.take_pending_initial_model_spec() {
        crate::logging::info(&format!(
            "Applying CLI-requested initial model on remote session: {model_spec}"
        ));
        // persist_default=false: this is a startup override for the current
        // session, not a user-initiated switch. Persisting here would let a
        // single `jcode --model X` run rewrite the saved default for every
        // later session on a shared server. Cold launches pass the flag to
        // server startup without a save, so this also keeps warm and cold
        // starts behaving the same. Picker, cycle and `/model` actions keep
        // persist_default=true.
        if let Err(error) = remote.set_model(&model_spec, false).await {
            crate::logging::warn(&format!(
                "Failed to apply CLI-requested initial model '{model_spec}': {error}"
            ));
        }
    }

    // Dispatch restored work once the server history is in place. This must
    // also cover a pending startup submission (e.g. a headed swarm spawn whose
    // initial prompt was staged into `app.input` with `submit_input_on_startup`),
    // not just queued follow-ups. Without this, a freshly spawned visible agent
    // would show its prompt in the input box but never actually submit it,
    // because `process_remote_followups` (the only production dispatcher) was
    // never invoked post-connect. See issues #267/#268/#76.
    if !app.is_processing && (app.has_queued_followups() || app.has_pending_startup_submission()) {
        crate::logging::info(
            "Post-connect has queued followups or startup submission; dispatching immediately",
        );
        if app.pending_queued_dispatch {
            crate::logging::info(
                "Clearing deferred queued-dispatch flag during post-connect so restored followups continue immediately",
            );
            app.pending_queued_dispatch = false;
        }
        process_remote_followups(app, remote).await;
    }

    Ok(PostConnectOutcome::Ready)
}

pub(super) fn load_reload_reconnect_hints(
    app: &mut App,
    session_to_resume: Option<&str>,
) -> ReloadReconnectHints {
    if crate::tui::is_ssh_remote() {
        return ReloadReconnectHints::default();
    }
    let reload_ctx_for_session = session_to_resume.and_then(|sid| {
        let result = ReloadContext::peek_for_session(sid);
        crate::logging::info(&format!(
            "Reload peek_for_session({}) = {:?}",
            sid,
            result.as_ref().map(|r| r.is_some())
        ));
        result.ok().flatten()
    });

    let has_client_reload_marker = session_to_resume
        .and_then(|sid| {
            let jcode_dir = crate::storage::jcode_dir().ok()?;
            let marker = jcode_dir.join(format!("client-reload-pending-{}", sid));
            if marker.exists() {
                let info = std::fs::read_to_string(&marker).ok()?;
                let _ = std::fs::remove_file(&marker);
                crate::logging::info(&format!(
                    "Found client-reload-pending marker for {}, injecting reload info",
                    sid
                ));
                if app.reload_info.is_empty() {
                    for line in info.lines() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            app.reload_info.push(trimmed.to_string());
                        }
                    }
                }
                Some(())
            } else {
                None
            }
        })
        .is_some();

    ReloadReconnectHints {
        reload_ctx_for_session,
        has_client_reload_marker,
    }
}

/// Reconnect can dispatch before its bootstrap History arrives. Remember a
/// recovery after it leaves the queue, including while its turn is running or
/// finished, instead of treating an empty queue as permission to send it again.
pub(in crate::tui::app) fn queue_reload_continuation_once(
    app: &mut App,
    session_id: &str,
    directive: crate::tool::selfdev::ReloadRecoveryDirective,
    notice: &str,
) -> bool {
    // Initiator notices identify the build even if background-task notes were
    // regenerated between the local context and the server snapshot. Legacy
    // interrupted-peer recovery has no notice and uses its stable prompt.
    let identity = directive
        .reconnect_notice
        .as_ref()
        .unwrap_or(&directive.continuation_message)
        .clone();
    if !app
        .scheduled_reload_recoveries
        .insert((session_id.to_string(), identity))
    {
        crate::logging::info(&format!(
            "RECOVERY_BOOTSTRAP_SUPPRESSED source=tui_reconnect session_id={:?} request_id={:?} reason=already_scheduled scheduled_count={} queued_count={}",
            session_id,
            app.current_message_id,
            app.scheduled_reload_recoveries.len(),
            app.hidden_queued_system_messages.len(),
        ));
        return false;
    }
    let continuation = directive.continuation_message;
    let already_queued = app
        .hidden_queued_system_messages
        .iter()
        .any(|queued| queued == &continuation)
        || app
            .rate_limit_pending_message
            .as_ref()
            .and_then(|pending| pending.system_reminder.as_ref())
            .is_some_and(|queued| queued == &continuation);
    if already_queued {
        crate::logging::info(&format!(
            "RECOVERY_BOOTSTRAP_SUPPRESSED source=tui_reconnect session_id={:?} request_id={:?} reason=already_queued scheduled_count={} queued_count={}",
            session_id,
            app.current_message_id,
            app.scheduled_reload_recoveries.len(),
            app.hidden_queued_system_messages.len(),
        ));
        return false;
    }
    app.push_display_message(DisplayMessage::system(notice));
    app.hidden_queued_system_messages.push(continuation);
    app.reload_recovery_dispatch_pending = true;
    crate::logging::info(&format!(
        "RECOVERY_CONTINUATION_QUEUED source=tui_reconnect session_id={:?} request_id={:?} scheduled_count={} queued_count={}",
        session_id,
        app.current_message_id,
        app.scheduled_reload_recoveries.len(),
        app.hidden_queued_system_messages.len(),
    ));
    true
}

pub(in crate::tui::app) fn finalize_reload_reconnect(
    app: &mut App,
    session_to_resume: Option<&str>,
    hints: ReloadReconnectHints,
    reconnected_after_disconnect: bool,
) {
    let should_queue_reload_continuation = hints.reload_ctx_for_session.is_some();
    crate::logging::info(&format!(
        "Reload continuation check: should_queue={}, reload_info_empty={}, has_ctx={}, has_marker={}",
        should_queue_reload_continuation,
        app.reload_info.is_empty(),
        hints.reload_ctx_for_session.is_some(),
        hints.has_client_reload_marker
    ));
    if should_queue_reload_continuation {
        app.pending_reload_reconnect_status = None;
        // Another reconnect consumer can remove the context after our peek.
        // Keep that validated snapshot so recovery is not silently abandoned.
        let reload_ctx = session_to_resume
            .and_then(|sid| {
                let result = ReloadContext::load_for_session(sid);
                crate::logging::info(&format!(
                    "Reload load_for_session({}) = {:?}",
                    sid,
                    result.as_ref().map(|r| r.is_some())
                ));
                result.ok().flatten()
            })
            .or_else(|| {
                if hints.reload_ctx_for_session.is_some() {
                    crate::logging::info(&format!(
                        "RECOVERY_CONTEXT_FALLBACK source=tui_reconnect session_id={:?} request_id={:?} reason=load_unavailable fallback=peeked_context queued_count={}",
                        session_to_resume,
                        app.current_message_id,
                        app.hidden_queued_system_messages.len(),
                    ));
                }
                hints.reload_ctx_for_session
            });

        let background_task_note = session_to_resume
            .map(super::super::reload_persisted_background_tasks_note)
            .unwrap_or_default();
        let directive = ReloadContext::recovery_directive(
            reload_ctx.as_ref(),
            false,
            &background_task_note,
            None,
        );

        if let Some(directive) = directive {
            let session_id = session_to_resume.unwrap_or("unknown");
            let queued = queue_reload_continuation_once(
                app,
                session_id,
                directive,
                "Reload complete - continuing because reload recovery was pending.",
            );
            if queued
                && app.current_message_id.is_none()
                && (app.remote_resume_activity.is_some() || app.is_processing)
            {
                crate::logging::info(&format!(
                    "RECOVERY_PROCESSING_RESET source=tui_reconnect session_id={:?} request_id={:?} reason=stale_resumed_processing queued_count={}",
                    session_id,
                    app.current_message_id,
                    app.hidden_queued_system_messages.len(),
                ));
                crate::logging::info(
                    "Reload reconnect: clearing stale resumed-processing state before dispatching continuation",
                );
                app.remote_resume_activity = None;
                app.is_processing = false;
                app.status = ProcessingStatus::Idle;
                // Reload recovery continues the same visible turn. Only the
                // request-level processing state is stale, not its elapsed time.
                app.visible_turn_started = app.visible_turn_started.or(app.processing_started);
                app.processing_started = None;
                app.last_stream_activity = None;
                app.replay_processing_started_ms = None;
                app.replay_elapsed_override = None;
            }

            ReloadContext::log_recovery_outcome(
                "tui_reconnect",
                session_id,
                if queued { "resumed" } else { "skipped" },
                if queued {
                    "queued initiator continuation after reconnect"
                } else {
                    "initiator continuation already scheduled"
                },
            );
        } else {
            ReloadContext::log_recovery_outcome(
                "tui_reconnect",
                session_to_resume.unwrap_or("unknown"),
                "failed",
                "reload context missing for reconnecting initiator session",
            );
            crate::logging::warn(
                "Reload context missing for initiating session after reconnect; skipping selfdev continuation",
            );
        }
        app.reload_info.clear();
    } else if hints.has_client_reload_marker {
        app.pending_reload_reconnect_status = None;
        ReloadContext::log_recovery_outcome(
            "tui_reconnect",
            session_to_resume.unwrap_or("unknown"),
            "skipped",
            "client reload marker present without session reload context",
        );
        if !reconnected_after_disconnect && !app.reload_info.is_empty() {
            app.push_display_message(DisplayMessage::system(app.reload_info.join("\n")));
        }
        app.push_display_message(DisplayMessage::system(
            "Reload complete - no continuation queued because no recovery context was pending."
                .to_string(),
        ));
        app.reload_info.clear();
    }
}

#[cfg(test)]
mod reconnect_context_tests {
    use super::*;
    use crate::tui::app::tests::create_test_app;

    include!("startup_override_body_tests.rs");

    #[test]
    fn reconnect_preserves_peeked_context_after_file_is_consumed() {
        let _env_guard = crate::storage::lock_test_env();
        let mut app = create_test_app();
        let session_id = crate::id::new_id("reload_context_race");
        let ctx = ReloadContext {
            task_context: None,
            version_before: "before".to_string(),
            version_after: "after".to_string(),
            session_id: session_id.clone(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        };
        ctx.save().unwrap();
        let hints = load_reload_reconnect_hints(&mut app, Some(&session_id));
        assert!(hints.reload_ctx_for_session.is_some());
        ReloadContext::load_for_session(&session_id)
            .unwrap()
            .unwrap();

        finalize_reload_reconnect(&mut app, Some(&session_id), hints.clone(), true);
        assert_eq!(app.hidden_queued_system_messages.len(), 1);
        assert!(app.hidden_queued_system_messages[0].contains("before → after"));
        assert!(app.reload_recovery_dispatch_pending);

        // A delayed second bootstrap still must not duplicate the recovery.
        finalize_reload_reconnect(&mut app, Some(&session_id), hints, true);
        assert_eq!(app.hidden_queued_system_messages.len(), 1);
    }
}
