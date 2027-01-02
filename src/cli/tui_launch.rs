#![cfg_attr(test, allow(clippy::await_holding_lock))]

use anyhow::{Context, Result};

const MAX_INTERACTIVE_SWARM_REPLAY_PANES: usize = 16;
use std::io::{self, IsTerminal, Write};
use std::process::Command as ProcessCommand;

use crate::{
    build, id, logging, replay, server, session, setup_hints, startup_profile, tui, video_export,
};

use super::hot_exec::{execute_requested_action, has_requested_action};

use super::terminal::{
    init_tui_runtime, print_session_resume_hint, set_current_session, spawn_session_signal_watchers,
};

pub(crate) use crate::session_launch::resumed_window_title;

// Box::pin alone can still construct the future on the caller's stack. Keep
// these large temporaries out of every poll of the main dispatcher, including
// terminals and daemons that never run the command.
#[inline(never)]
pub(super) fn boxed_command<F: Future>(build: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(build())
}

pub async fn run_client() -> Result<()> {
    let mut client = server::Client::connect().await?;

    if !client.ping().await? {
        anyhow::bail!("Failed to ping server");
    }

    println!("Connected to J-Code server");
    println!("Type your message, or 'quit' to exit.\n");

    loop {
        print!("> ");
        io::stdout().flush()?;

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;

        let input = input.trim();
        if input.is_empty() {
            continue;
        }

        if input == "quit" || input == "exit" {
            break;
        }

        match client.send_message(input).await {
            Ok(msg_id) => {
                let mut turn = TerminalClientTurn::new(msg_id, io::stderr().is_terminal());
                loop {
                    match client.read_event().await {
                        Ok(event) => {
                            if turn.emit(event, &mut io::stdout(), &mut io::stderr())? {
                                break;
                            }
                        }
                        Err(e) => {
                            eprintln!("Event error: {}", e);
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("Error: {}", e);
            }
        }

        println!();
    }

    Ok(())
}

struct TerminalClientTurn {
    message_id: u64,
    stderr_is_terminal: bool,
    // A typed stop may be followed by an Error without its stop reason.
    // Remember only the diagnostic actually replaced on this turn's TTY.
    shown_block: Option<String>,
}

impl TerminalClientTurn {
    fn new(message_id: u64, stderr_is_terminal: bool) -> Self {
        Self {
            message_id,
            stderr_is_terminal,
            shown_block: None,
        }
    }

    fn emit(
        &mut self,
        event: crate::protocol::ServerEvent,
        output: &mut impl Write,
        errors: &mut impl Write,
    ) -> Result<bool> {
        use crate::output_style::terminal_provider_block;
        use crate::protocol::{ServerEvent, TurnStopReason};
        match super::commands::unwrap_turn_event(event) {
            ServerEvent::TextDelta { text } => {
                write!(output, "{}", crate::output_style::terminal_text(&text))?;
                output.flush()?;
            }
            ServerEvent::Done { id } if id == self.message_id => return Ok(true),
            ServerEvent::ProviderGuardrail {
                stop_reason,
                message,
            }
            | ServerEvent::TurnStopped {
                reason: TurnStopReason::ProviderGuardrail | TurnStopReason::Failure,
                provider_stop_reason: stop_reason,
                message,
            } => {
                if self.shown_block.as_ref() != Some(&message)
                    && let Some(notice) = terminal_provider_block(
                        stop_reason.as_deref(),
                        &message,
                        self.stderr_is_terminal,
                    )
                {
                    writeln!(errors, "\n{notice}")?;
                    self.shown_block = Some(message);
                }
            }
            ServerEvent::Error { message, .. } => {
                if self.shown_block.as_ref() == Some(&message) {
                    return Ok(true);
                }
                if let Some(notice) =
                    terminal_provider_block(None, &message, self.stderr_is_terminal)
                {
                    writeln!(errors, "\n{notice}")?;
                } else {
                    writeln!(errors, "Error: {message}")?;
                }
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
}

#[cfg(test)]
mod turn_envelope_tests {
    use super::*;
    use crate::protocol::{ServerEvent, TurnIdentity};

    fn envelope(event: ServerEvent) -> ServerEvent {
        ServerEvent::TurnEvent {
            identity: TurnIdentity {
                runtime_generation: "runtime-test".into(),
                turn_id: 7,
            },
            usage_recovery: None,
            event: Box::new(event),
        }
    }

    #[test]
    fn terminal_client_prints_wrapped_text_and_honors_wrapped_done() {
        let mut turn = TerminalClientTurn::new(42, true);
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let mut emit = |event| {
            turn.emit(envelope(event), &mut output, &mut errors)
                .unwrap()
        };
        assert!(!emit(ServerEvent::TextDelta {
            text: "hello".into()
        }));
        assert!(!emit(ServerEvent::Done { id: 41 }));
        assert!(emit(envelope(ServerEvent::Done { id: 42 })));
        assert_eq!(output, b"hello");
        assert!(errors.is_empty());
    }

    #[test]
    fn terminal_client_redacts_only_the_matching_provider_block_error_on_a_tty() {
        use crate::protocol::TurnStopReason;
        let raw = "opaque private diagnostic";
        for (tty, reason, error) in [
            (true, TurnStopReason::ProviderGuardrail, raw),
            (true, TurnStopReason::Failure, raw),
            (true, TurnStopReason::Failure, "connection refused"),
            (false, TurnStopReason::ProviderGuardrail, raw),
        ] {
            let mut turn = TerminalClientTurn::new(7, tty);
            let mut errors = Vec::new();
            let mut emit = |event| {
                turn.emit(envelope(event), &mut io::sink(), &mut errors)
                    .unwrap()
            };
            assert!(!emit(ServerEvent::TurnStopped {
                reason,
                provider_stop_reason: Some("refusal".into()),
                message: raw.into(),
            }));
            assert!(emit(ServerEvent::Error {
                id: 7,
                message: error.into(),
                retry_after_secs: None,
            }));
            let text = String::from_utf8(errors).unwrap();
            assert_eq!(
                text.matches("⊘ Provider content block").count(),
                usize::from(tty)
            );
            assert_eq!(text.contains(raw), !tty);
            assert_eq!(text.contains("connection refused"), error != raw);
        }
    }
}

#[derive(Default)]
pub struct TuiLaunchOptions {
    pub resume_session: Option<String>,
    pub initial_connection: Option<Box<tui::backend::RemoteConnection>>,
    pub local_resume_from: Option<u32>,
    pub startup_hints: Option<setup_hints::StartupHints>,
    pub server_spawning: bool,
    pub fresh_spawn: bool,
    pub remote_working_dir: Option<String>,
    pub onboarding_sim: bool,
    pub update_sim: bool,
    pub initial_model_spec: Option<String>,
}

pub async fn run_tui_client(options: TuiLaunchOptions) -> Result<()> {
    let TuiLaunchOptions {
        resume_session,
        initial_connection,
        local_resume_from,
        startup_hints,
        server_spawning,
        fresh_spawn,
        remote_working_dir,
        onboarding_sim,
        update_sim,
        initial_model_spec,
    } = options;
    startup_profile::mark("tui_client_enter");
    let (terminal, tui_runtime) = init_tui_runtime()?;
    startup_profile::mark("tui_terminal_init");
    startup_profile::mark("mermaid_picker");
    startup_profile::mark("config_load");
    startup_profile::mark("keyboard_enhancement");
    startup_profile::mark("terminal_modes");

    if let Some(ref session_id) = resume_session {
        set_current_session(session_id);
    }
    let native_ssh = jcode_env::var_os("JCODE_SSH_REMOTE").is_some();
    if !native_ssh {
        spawn_session_signal_watchers();
    }
    super::companion_autostart::spawn_if_needed(native_ssh);

    if native_ssh {
        let host = jcode_env::var("JCODE_SSH_REMOTE").unwrap_or_default();
        let label = resume_session.as_deref().unwrap_or("new session");
        crate::process_title::set_client_remote_display_title(
            &host,
            label,
            super::selfdev::client_selfdev_requested(),
        );
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::SetTitle(format!("jcode SSH {host} {label}"))
        );
    } else if let Some(ref session_id) = resume_session {
        let session_name = id::extract_session_name(session_id)
            .map(|s| s.to_string())
            .unwrap_or_else(|| session_id.clone());
        let is_selfdev = super::selfdev::client_selfdev_requested();
        if let Some(server_info) =
            crate::registry::find_server_by_socket_sync(&server::socket_path())
        {
            crate::process_title::set_client_remote_display_title(
                &server_info.name,
                &session_name,
                is_selfdev,
            );
        } else {
            crate::process_title::set_client_display_title(&session_name, is_selfdev);
        }
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::SetTitle(resumed_window_title(session_id))
        );
    } else {
        crate::process_title::set_client_generic_title(super::selfdev::client_selfdev_requested());
        let _ = crossterm::execute!(std::io::stdout(), crossterm::terminal::SetTitle("jcode"));
    }
    startup_profile::mark("terminal_title");

    // Keep a single App allocation across the listener check and the event
    // loop rather than reserving space for it in both futures.
    let mut app = Box::new(
        if let (Some(owner), Some(id)) = (local_resume_from, &resume_session) {
            tui::App::new_for_local_resume(id.clone(), owner)
        } else {
            tui::App::new_for_remote_with_options(resume_session.clone(), fresh_spawn)
        },
    );
    if let Some(model_spec) = initial_model_spec {
        app.set_initial_model_spec(model_spec);
    }
    if should_show_server_spawning(server_spawning).await {
        app.set_server_spawning();
    }
    if onboarding_sim {
        app.start_onboarding_simulator_on_launch();
    }
    if update_sim {
        app.start_update_simulator_on_launch();
    }
    startup_profile::mark("app_new_for_remote");
    if resume_session.is_none()
        && let Some(hints) = startup_hints
    {
        apply_startup_hints(&mut app, hints);
    }

    startup_profile::mark("pre_run_remote");
    startup_profile::report_to_log();

    // Do not carry the full event-loop future through every nested CLI
    // dispatcher, including commands that never create a terminal.
    let result =
        Box::pin(app.run_remote_boxed(terminal, remote_working_dir, initial_connection)).await;

    // On the error path, `?` returns here while `tui_runtime` is still alive, so
    // its `Drop` guarantees the terminal is restored (issue #214). On the happy
    // path we hand the run result to the guard so it can skip the restore when
    // we are about to exec a follow-up process.
    let run_result = result?;

    if native_ssh {
        // No local exec/reload may escape the SSH lifetime guard or inherit
        // remote session IDs as if they referred to laptop session files.
        tui_runtime.finish(true);
        if let Some(handoff) = run_result.cloud_handoff.clone() {
            // `/local` from a cloud attach: the SSH guard in `ssh.rs` must
            // close before we exec, so hand the target back to it.
            super::cloud_move::stash_handoff(handoff);
            return Ok(());
        }
        if let Some(session_id) = run_result.reload_session.as_deref() {
            // The owning SSH guard closes its transport before the re-exec.
            // Never hand a remote ID to hot_reload, which resumes locally.
            super::ssh::stash_client_reload(session_id.to_string());
            return Ok(());
        }
        if has_requested_action(&run_result) {
            anyhow::bail!(
                "local reload/update actions are unavailable during SSH attach; reconnect after updating explicitly"
            );
        }
        if run_result.exit_code.is_some_and(|code| code != 0) {
            anyhow::bail!(
                "SSH client exited with code {}",
                run_result.exit_code.unwrap()
            );
        }
        if let Some(ref session_id) = run_result.session_id {
            print_session_resume_hint(session_id);
        }
        crate::tui::herdr::release();
        return Ok(());
    }

    // A cloud handoff execs a fresh client that does not adopt the inherited
    // terminal (no JCODE_RESUMING) and prints SSH progress first. Restore fully
    // so it starts on a clean screen instead of drawing over the stale frame.
    tui_runtime.finish_for_run_result(&run_result, false);

    if let Some(code) = run_result.exit_code {
        std::process::exit(code);
    }

    if let Some(handoff) = run_result.cloud_handoff.clone() {
        return super::cloud_move::exec_handoff(handoff);
    }

    execute_requested_action(&run_result)?;

    if !has_requested_action(&run_result)
        && let Some(ref session_id) = run_result.session_id
    {
        print_session_resume_hint(session_id);
    }
    if !has_requested_action(&run_result) {
        // The user quit (reload/update exec back into jcode in this pane and
        // keep reporting, so they must not release it).
        crate::tui::herdr::release();
    }

    Ok(())
}

async fn should_show_server_spawning(server_spawning: bool) -> bool {
    if !server_spawning {
        return false;
    }

    let socket_path = server::socket_path();
    if server::has_live_listener(&socket_path).await {
        logging::info(&format!(
            "Skipping stale startup phase: server already listening at {}",
            socket_path.display()
        ));
        return false;
    }

    true
}

fn apply_startup_hints(app: &mut tui::App, hints: setup_hints::StartupHints) {
    if let Some(status_notice) = hints.status_notice {
        app.set_status_notice(status_notice);
    }
    if let Some((title, message)) = hints.display_message {
        // Stash the card so it survives the remote History bootstrap, which
        // clears the transcript for a brand-new session and would otherwise make
        // the hint flash for a moment and then disappear on the idle screen.
        app.set_pending_startup_notice(title, message);
    }
    if let Some(message) = hints.auto_send_message {
        app.queue_startup_message(message);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Replay command maps directly from CLI flags and transport options"
)]
pub async fn run_replay_command(
    session_id_or_path: &str,
    swarm: bool,
    export: bool,
    auto_edit: bool,
    speed: f64,
    timeline_path: Option<&str>,
    video_output: Option<&str>,
    cols: u16,
    rows: u16,
    fps: u32,
    centered_override: Option<bool>,
) -> Result<()> {
    if swarm {
        let swarm_sessions = replay::load_swarm_sessions(session_id_or_path, auto_edit)?;
        if export {
            let timelines: Vec<_> = swarm_sessions
                .iter()
                .map(|pane| {
                    serde_json::json!({
                        "session_id": pane.session.id,
                        "session_name": pane.session.short_name,
                        "timeline": pane.timeline,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&timelines)?);
            return Ok(());
        }

        if let Some(output) = video_output {
            let output_path = if output == "auto" {
                let date = chrono::Local::now().format("%Y%m%d_%H%M%S");
                let safe_name = session_id_or_path
                    .chars()
                    .map(|c| {
                        if c.is_alphanumeric() || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>();
                std::path::PathBuf::from(format!("jcode_swarm_replay_{}_{}.mp4", safe_name, date))
            } else {
                std::path::PathBuf::from(output)
            };
            let panes: Vec<_> = swarm_sessions
                .into_iter()
                .map(|pane| replay::PaneReplayInput {
                    session: pane.session,
                    timeline: pane.timeline,
                })
                .collect();
            eprintln!(
                "{}",
                crate::output_style::terminal_text(&format!(
                    "🐝 Exporting swarm replay from seed {} ({} panes)",
                    session_id_or_path,
                    panes.len()
                ))
            );
            video_export::export_swarm_video(
                &panes,
                speed,
                &output_path,
                cols,
                rows,
                fps,
                centered_override,
            )
            .await?;
            return Ok(());
        }

        let mut replayable_panes: Vec<_> = swarm_sessions
            .into_iter()
            .filter(|pane| !pane.timeline.is_empty())
            .map(|pane| replay::PaneReplayInput {
                session: pane.session,
                timeline: pane.timeline,
            })
            .collect();

        if replayable_panes.is_empty() {
            eprintln!("Swarm has no messages to replay.");
            return Ok(());
        }

        let total_panes = replayable_panes.len();
        if replayable_panes.len() > MAX_INTERACTIVE_SWARM_REPLAY_PANES {
            replayable_panes.truncate(MAX_INTERACTIVE_SWARM_REPLAY_PANES);
            eprintln!(
                "  Limiting interactive swarm replay to {} panes ({} discovered). Use --export/--video for the full set.",
                replayable_panes.len(),
                total_panes,
            );
        }

        let pane_count = replayable_panes.len();
        eprintln!(
            "{}",
            crate::output_style::terminal_text(&format!(
                "🐝 Replaying swarm: {} ({} panes, {:.1}x speed)",
                session_id_or_path, pane_count, speed
            ))
        );
        eprintln!("  Controls: Space=pause  +/-=speed  q=quit\n");

        let (terminal, tui_runtime) = init_tui_runtime()?;
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::SetTitle(
                crate::output_style::terminal_text(&format!(
                    "🐝 swarm replay: {}",
                    session_id_or_path
                ))
                .into_owned()
            )
        );

        let result =
            tui::App::run_swarm_replay(terminal, replayable_panes, speed, centered_override).await;

        tui_runtime.finish(true);
        result?;
        return Ok(());
    }

    let session = replay::load_session(session_id_or_path)?;

    let mut timeline = if let Some(path) = timeline_path {
        let data = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read timeline file: {}", path))?;
        serde_json::from_str::<Vec<replay::TimelineEvent>>(&data)
            .with_context(|| format!("Failed to parse timeline JSON: {}", path))?
    } else {
        replay::export_timeline(&session)
    };

    if auto_edit {
        timeline = replay::auto_edit_timeline(&timeline, &replay::AutoEditOpts::default());
    }

    if export {
        let json = serde_json::to_string_pretty(&timeline)?;
        println!("{}", json);
        return Ok(());
    }

    if timeline.is_empty() {
        eprintln!("Session has no messages to replay.");
        return Ok(());
    }

    let session_name = session.short_name.as_deref().unwrap_or(&session.id);
    let icon = id::session_icon(session_name);

    if let Some(output) = video_output {
        let output_path = if output == "auto" {
            let date = chrono::Local::now().format("%Y%m%d_%H%M%S");
            let safe_name = session_name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>();
            std::path::PathBuf::from(format!("jcode_replay_{}_{}.mp4", safe_name, date))
        } else {
            std::path::PathBuf::from(output)
        };
        eprintln!(
            "{} Exporting session: {} ({} events)",
            icon,
            session_name,
            timeline.len()
        );
        video_export::export_video(
            &session,
            &timeline,
            speed,
            &output_path,
            cols,
            rows,
            fps,
            centered_override,
        )
        .await?;
        return Ok(());
    }

    eprintln!(
        "{} Replaying session: {} ({} events, {:.1}x speed)",
        icon,
        session_name,
        timeline.len(),
        speed
    );
    eprintln!("  Controls: Space=pause  +/-=speed  q=quit\n");

    let (terminal, tui_runtime) = init_tui_runtime()?;

    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::terminal::SetTitle(format!("{} replay: {}", icon, session_name))
    );

    let mut app = tui::App::new_for_replay(session);
    if let Some(facts) = replay_facts_from_file(session_id_or_path) {
        app.set_replay_facts(facts);
    }
    if let Some(centered) = centered_override {
        app.set_centered(centered);
    }
    let result = app.run_replay(terminal, timeline, speed).await;

    tui_runtime.finish(true);

    result?;
    Ok(())
}

// Session-launching helpers live in the core `session_launch` module so that
// lower layers (server, restart_snapshot, tool) can relaunch sessions without
// depending on `cli`. Re-exported here for the CLI's own callers.
pub use crate::session_launch::{
    spawn_resume_in_new_terminal, spawn_resume_in_new_terminal_with_provider,
    spawn_selfdev_in_new_terminal, spawn_selfdev_in_new_terminal_with_provider,
};

fn resume_target_cloud_handoff(
    target: &jcode_tui_session_picker::ResumeTarget,
) -> Option<tui::CloudHandoff> {
    let jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } = target else {
        return None;
    };
    let lease = crate::storage::read_session_lease(session_id)?;
    Some(tui::CloudHandoff::RemoteResume {
        session_id: session_id.clone(),
        host: lease.away_host?,
        working_dir: lease.repo_root,
    })
}

fn cloud_resume_target_args(
    target: &jcode_tui_session_picker::ResumeTarget,
) -> Option<Vec<String>> {
    let tui::CloudHandoff::RemoteResume {
        session_id,
        host,
        working_dir,
    } = resume_target_cloud_handoff(target)?
    else {
        return None;
    };
    let mut args = vec!["--ssh".into(), host];
    if let Ok(binary) = jcode_env::var("JCODE_CLOUD_REMOTE_BINARY") {
        args.extend(["--ssh-binary".into(), binary]);
    }
    if let Some(dir) = working_dir {
        args.extend(["--remote-working-dir".into(), dir]);
    }
    args.extend(["--resume".into(), session_id]);
    Some(args)
}

/// Binary a session picker launches its selection with. A picker window can
/// sit open for hours while builds move on, and `current_exe()` is the frozen
/// versioned binary it started from. Resume onto the active channel instead,
/// the same candidate reload uses, so stale pickers do not revive old builds.
fn picker_resume_exe() -> Result<std::path::PathBuf> {
    match build::client_update_candidate(false) {
        Some((exe, _)) => Ok(exe),
        None => Ok(std::env::current_exe()?),
    }
}

pub fn list_sessions() -> Result<()> {
    fn build_resume_target_command(
        exe: &std::path::Path,
        target: &jcode_tui_session_picker::ResumeTarget,
    ) -> (std::path::PathBuf, Vec<String>) {
        if let Some(args) = cloud_resume_target_args(target) {
            return (exe.to_path_buf(), args);
        }
        match target {
            jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } => (
                exe.to_path_buf(),
                vec!["--resume".to_string(), session_id.clone()],
            ),
            jcode_tui_session_picker::ResumeTarget::ClaudeCodeSession { session_id, .. } => (
                exe.to_path_buf(),
                vec![
                    "--resume".to_string(),
                    crate::import::imported_claude_code_session_id(session_id),
                ],
            ),
            jcode_tui_session_picker::ResumeTarget::CodexSession { session_id, .. } => (
                exe.to_path_buf(),
                vec![
                    "--resume".to_string(),
                    crate::import::imported_codex_session_id(session_id),
                ],
            ),
            jcode_tui_session_picker::ResumeTarget::PiSession { session_path } => (
                exe.to_path_buf(),
                vec![
                    "--resume".to_string(),
                    crate::import::imported_pi_session_id(session_path),
                ],
            ),
            jcode_tui_session_picker::ResumeTarget::OpenCodeSession { session_id, .. } => (
                exe.to_path_buf(),
                vec![
                    "--resume".to_string(),
                    crate::import::imported_opencode_session_id(session_id),
                ],
            ),
            jcode_tui_session_picker::ResumeTarget::CursorSession { session_id, .. } => (
                exe.to_path_buf(),
                vec![
                    "--resume".to_string(),
                    crate::import::imported_cursor_session_id(session_id),
                ],
            ),
        }
    }

    fn command_display(program: &std::path::Path, args: &[String]) -> String {
        std::iter::once(program.to_string_lossy().to_string())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn spawn_target_in_new_terminal(
        target: &jcode_tui_session_picker::ResumeTarget,
        exe: &std::path::Path,
        cwd: &std::path::Path,
    ) -> Result<bool> {
        let (program, args) = build_resume_target_command(exe, target);
        let title = match target {
            jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } => {
                resumed_window_title(session_id)
            }
            jcode_tui_session_picker::ResumeTarget::ClaudeCodeSession { session_id, .. } => {
                format!("🧵 Claude Code {}", &session_id[..session_id.len().min(8)])
            }
            jcode_tui_session_picker::ResumeTarget::CodexSession { session_id, .. } => {
                format!("🧠 Codex {}", &session_id[..session_id.len().min(8)])
            }
            jcode_tui_session_picker::ResumeTarget::PiSession { session_path } => {
                format!(
                    "π Pi {}",
                    std::path::Path::new(session_path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("session")
                )
            }
            jcode_tui_session_picker::ResumeTarget::OpenCodeSession { session_id, .. } => {
                format!("◌ OpenCode {}", &session_id[..session_id.len().min(8)])
            }
            jcode_tui_session_picker::ResumeTarget::CursorSession { session_id, .. } => {
                format!("▮ Cursor {}", &session_id[..session_id.len().min(8)])
            }
        };
        let title = crate::output_style::terminal_text(&title).into_owned();
        let remote = args.iter().any(|arg| arg == "--ssh");
        let mut command = crate::terminal_launch::TerminalCommand::new(program, args).title(title);
        if remote {
            command = command
                .spawn_env("JCODE_CLOUD_CONTINUE_MESSAGE", "")
                .spawn_env("JCODE_CLOUD_HANDOFF_PREVIEW_SESSION", "");
        }
        crate::terminal_launch::spawn_command_in_new_terminal(&command, cwd)
    }

    /// Apply `display.resume_open_elsewhere`. True when the session's existing
    /// window was brought here, so no new client should attach.
    fn moved_existing_window(target: &jcode_tui_session_picker::ResumeTarget) -> bool {
        let jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } = target else {
            return false;
        };
        crate::session_window::apply_resume_open_elsewhere(session_id)
            == crate::session_window::OpenElsewhereOutcome::Moved
    }

    match tui::session_picker::pick_session()? {
        Some(tui::session_picker::PickerResult::TakeOverClaude(target)) => {
            let resolved_target = crate::import::take_over_live_claude_session(&target)?;
            if let Some(handoff) = resume_target_cloud_handoff(&resolved_target) {
                return super::cloud_move::exec_handoff(handoff);
            }
            let jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } =
                &resolved_target
            else {
                anyhow::bail!("Claude takeover did not produce a Jcode session");
            };
            let exe = picker_resume_exe()?;
            let mut session_cwd = std::env::current_dir()?;
            if let Ok(sess) = session::Session::load(session_id)
                && let Some(dir) = sess.working_dir.as_deref()
                && std::path::Path::new(dir).is_dir()
            {
                session_cwd = std::path::PathBuf::from(dir);
            }
            let (program, args) = build_resume_target_command(&exe, &resolved_target);
            let err = crate::platform::replace_process(
                ProcessCommand::new(&program)
                    .args(&args)
                    .current_dir(session_cwd),
            );
            Err(anyhow::anyhow!("Failed to exec {:?}: {}", program, err))
        }
        Some(
            tui::session_picker::PickerResult::Selected(targets)
            | tui::session_picker::PickerResult::SelectedInCurrentTerminal(targets),
        ) => {
            let exe = picker_resume_exe()?;
            let cwd = std::env::current_dir()?;

            if targets.len() == 1 {
                let target = &targets[0];
                let resolved_target = crate::import::resolve_resume_target_to_jcode(target)?;
                if let Some(handoff) = resume_target_cloud_handoff(&resolved_target) {
                    return super::cloud_move::exec_handoff(handoff);
                }
                let mut session_cwd = cwd.clone();
                if let jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } =
                    &resolved_target
                    && let Ok(sess) = session::Session::load(session_id)
                    && let Some(dir) = sess.working_dir.as_deref()
                    && std::path::Path::new(dir).is_dir()
                {
                    session_cwd = std::path::PathBuf::from(dir);
                }
                if moved_existing_window(&resolved_target) {
                    return Ok(());
                }
                let (program, args) = build_resume_target_command(&exe, &resolved_target);
                let err = crate::platform::replace_process(
                    ProcessCommand::new(&program)
                        .args(&args)
                        .current_dir(session_cwd),
                );

                Err(anyhow::anyhow!("Failed to exec {:?}: {}", program, err))
            } else {
                let mut spawned = 0usize;
                let mut warned_no_terminal = false;

                for target in targets {
                    let resolved_target =
                        match crate::import::resolve_resume_target_to_jcode(&target) {
                            Ok(target) => target,
                            Err(e) => {
                                eprintln!("Failed to import selected session: {}", e);
                                continue;
                            }
                        };
                    let mut session_cwd = cwd.clone();
                    if let jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } =
                        &resolved_target
                        && let Ok(sess) = session::Session::load(session_id)
                        && let Some(dir) = sess.working_dir.as_deref()
                        && std::path::Path::new(dir).is_dir()
                    {
                        session_cwd = std::path::PathBuf::from(dir);
                    }

                    if moved_existing_window(&resolved_target) {
                        spawned += 1;
                        continue;
                    }
                    match spawn_target_in_new_terminal(&resolved_target, &exe, &session_cwd) {
                        Ok(true) => spawned += 1,
                        Ok(false) => {
                            if !warned_no_terminal {
                                eprintln!(
                                    "No supported terminal emulator found. Run these commands manually:"
                                );
                                warned_no_terminal = true;
                            }
                            let (program, args) =
                                build_resume_target_command(&exe, &resolved_target);
                            eprintln!("  {}", command_display(&program, &args));
                        }
                        Err(e) => {
                            eprintln!("Failed to spawn selected session: {}", e);
                        }
                    }
                }

                if spawned == 0 && warned_no_terminal {
                    return Ok(());
                }

                if spawned == 0 {
                    anyhow::bail!("Failed to spawn any selected sessions");
                }

                Ok(())
            }
        }
        Some(tui::session_picker::PickerResult::SelectedInNewTerminal(targets)) => {
            let exe = picker_resume_exe()?;
            let cwd = std::env::current_dir()?;
            let mut spawned = 0usize;
            let mut warned_no_terminal = false;

            for target in targets {
                let resolved_target = match crate::import::resolve_resume_target_to_jcode(&target) {
                    Ok(target) => target,
                    Err(e) => {
                        eprintln!("Failed to import selected session: {}", e);
                        continue;
                    }
                };
                let mut session_cwd = cwd.clone();
                if let jcode_tui_session_picker::ResumeTarget::JcodeSession { session_id } =
                    &resolved_target
                    && let Ok(sess) = session::Session::load(session_id)
                    && let Some(dir) = sess.working_dir.as_deref()
                    && std::path::Path::new(dir).is_dir()
                {
                    session_cwd = std::path::PathBuf::from(dir);
                }

                if moved_existing_window(&resolved_target) {
                    spawned += 1;
                    continue;
                }
                match spawn_target_in_new_terminal(&resolved_target, &exe, &session_cwd) {
                    Ok(true) => spawned += 1,
                    Ok(false) => {
                        if !warned_no_terminal {
                            eprintln!(
                                "No supported terminal emulator found. Run these commands manually:"
                            );
                            warned_no_terminal = true;
                        }
                        let (program, args) = build_resume_target_command(&exe, &resolved_target);
                        eprintln!("  {}", command_display(&program, &args));
                    }
                    Err(e) => {
                        eprintln!("Failed to spawn selected session: {}", e);
                    }
                }
            }

            if spawned == 0 && warned_no_terminal {
                return Ok(());
            }

            if spawned == 0 {
                anyhow::bail!("Failed to spawn any selected sessions");
            }

            Ok(())
        }
        Some(tui::session_picker::PickerResult::RestoreCrashedGroup(session_ids)) => {
            let recovered = session::recover_crashed_sessions_by_ids(&session_ids)?;
            if recovered.is_empty() {
                eprintln!("No crashed sessions found in the selected restore group.");
                return Ok(());
            }

            eprintln!(
                "Recovered {} crashed session(s) from the selected restore group.",
                recovered.len()
            );

            let exe = picker_resume_exe()?;
            let cwd = std::env::current_dir()?;
            let mut spawned = 0usize;
            let mut warned_no_terminal = false;

            for session_id in recovered {
                let mut session_cwd = cwd.clone();
                if let Ok(sess) = session::Session::load(&session_id)
                    && let Some(dir) = sess.working_dir.as_deref()
                    && std::path::Path::new(dir).is_dir()
                {
                    session_cwd = std::path::PathBuf::from(dir);
                }

                match spawn_resume_in_new_terminal(&exe, &session_id, &session_cwd) {
                    Ok(true) => {
                        spawned += 1;
                    }
                    Ok(false) => {
                        if !warned_no_terminal {
                            eprintln!(
                                "No supported terminal emulator found. Run these commands manually:"
                            );
                            warned_no_terminal = true;
                        }
                        eprintln!("  jcode --resume {}", session_id);
                    }
                    Err(e) => {
                        eprintln!("Failed to spawn session {}: {}", session_id, e);
                    }
                }
            }

            if spawned == 0 && warned_no_terminal {
                return Ok(());
            }

            if spawned == 0 {
                anyhow::bail!("Failed to spawn any recovered sessions");
            }

            Ok(())
        }
        None
        | Some(tui::session_picker::PickerResult::StartNewSession)
        | Some(tui::session_picker::PickerResult::ReviewRecentProject) => {
            eprintln!("No session selected.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cloud_resume_tests {
    use super::*;

    #[test]
    fn standalone_cloud_resume_uses_passive_handoff_and_ssh_args() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    crate::env::set_var("JCODE_HOME", value);
                } else {
                    crate::env::remove_var("JCODE_HOME");
                }
            }
        }
        let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
        crate::env::set_var("JCODE_HOME", home.path());
        let target = jcode_tui_session_picker::ResumeTarget::JcodeSession {
            session_id: "cloud-picker-test".into(),
        };
        assert!(resume_target_cloud_handoff(&target).is_none());
        assert!(cloud_resume_target_args(&target).is_none());
        let mut lease = crate::storage::SessionLease {
            session_id: "cloud-picker-test".into(),
            epoch: 1,
            away_host: Some("cloud-box".into()),
            repo_root: Some("/workspace/project with spaces".into()),
            last_sync_snapshot: None,
            last_sync_head: None,
            updated_at: "2026-10-27T00:00:00Z".into(),
        };
        crate::storage::write_session_lease(&lease).unwrap();
        assert_eq!(
            resume_target_cloud_handoff(&target),
            Some(tui::CloudHandoff::RemoteResume {
                session_id: lease.session_id.clone(),
                host: "cloud-box".into(),
                working_dir: lease.repo_root.clone(),
            })
        );
        let args = cloud_resume_target_args(&target).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--ssh", "cloud-box"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--resume", "cloud-picker-test"])
        );
        assert!(
            args.windows(2)
                .any(|pair| { pair == ["--remote-working-dir", "/workspace/project with spaces"] })
        );
        assert!(!args.iter().any(|arg| arg == "--socket"));
        lease.away_host = None;
        crate::storage::write_session_lease(&lease).unwrap();
        assert!(resume_target_cloud_handoff(&target).is_none());
        assert!(cloud_resume_target_args(&target).is_none());
    }
}

/// Optional `replay_facts` object an exporter (e.g. the serverless dashboard)
/// stored next to the session in a replay file. Absent for normal sessions.
fn replay_facts_from_file(path: &str) -> Option<tui::ReplayFacts> {
    let path = std::path::Path::new(path);
    if !path.is_file() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    serde_json::from_value(value.get("replay_facts")?.clone()).ok()
}
