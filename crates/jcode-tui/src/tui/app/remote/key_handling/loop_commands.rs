use super::*;
use app_mod::commands::{self, ImproveCommand, RefactorCommand};

struct LoopPrompt {
    mode: Option<app_mod::ImproveMode>,
    prompt: String,
    notice: String,
    label: &'static str,
    interrupt_reason: &'static str,
}

fn resume_notice(mode: app_mod::ImproveMode, busy: bool) -> String {
    let action = if busy {
        "Interrupting and resuming"
    } else {
        "Resuming"
    };
    format!("♻️ {action} {}...", mode.status_label())
}

/// Only a failed write is returned to the caller, which still owns the
/// original slash draft. Status and usage responses need no connection.
pub(super) async fn handle_loop_command(
    app: &mut App,
    remote: &mut RemoteConnection,
    input: &str,
) -> Result<bool> {
    let busy = app.is_processing;
    let active = app
        .improve_mode
        .or_else(|| app.session.improve_mode.map(commands::restore_improve_mode));
    let request = if let Some(command) = commands::parse_improve_command(input) {
        match command {
            Err(error) => {
                app.push_display_message(DisplayMessage::error(error));
                return Ok(true);
            }
            Ok(ImproveCommand::Status) => {
                app.push_display_message(DisplayMessage::system(commands::format_improve_status(
                    app,
                )));
                return Ok(true);
            }
            Ok(ImproveCommand::Resume) => {
                let Some(mode) = active.filter(|mode| mode.is_improve()) else {
                    app.push_display_message(DisplayMessage::system(
                        "No saved improve run found for this session. Use /improve or /improve plan to start one.",
                    ));
                    return Ok(true);
                };
                let todos = commands::incomplete_poke_todos(app);
                let incomplete: Vec<_> = todos.iter().collect();
                LoopPrompt {
                    mode: Some(mode),
                    prompt: commands::build_improve_resume_prompt(mode, &incomplete),
                    notice: resume_notice(mode, busy),
                    label: "/improve resume",
                    interrupt_reason: "slash_improve_resume",
                }
            }
            Ok(ImproveCommand::Stop) => {
                if !busy
                    && !active.is_some_and(app_mod::ImproveMode::is_improve)
                    && commands::incomplete_poke_todos(app).is_empty()
                {
                    app.push_display_message(DisplayMessage::system(
                        "No active improve loop to stop. Use /improve to start one.",
                    ));
                    return Ok(true);
                }
                LoopPrompt {
                    mode: None,
                    prompt: commands::improve_stop_prompt(),
                    notice: commands::improve_stop_notice(busy),
                    label: "/improve stop",
                    interrupt_reason: "slash_improve_stop",
                }
            }
            Ok(ImproveCommand::Run { plan_only, focus }) => LoopPrompt {
                mode: Some(commands::improve_mode_for(plan_only)),
                prompt: commands::build_improve_prompt(plan_only, focus.as_deref()),
                notice: commands::improve_launch_notice(plan_only, focus.as_deref(), busy),
                label: if plan_only {
                    "/improve plan"
                } else {
                    "/improve"
                },
                interrupt_reason: "slash_improve_run",
            },
        }
    } else if let Some(command) = commands::parse_refactor_command(input) {
        match command {
            Err(error) => {
                app.push_display_message(DisplayMessage::error(error));
                return Ok(true);
            }
            Ok(RefactorCommand::Status) => {
                app.push_display_message(DisplayMessage::system(commands::format_refactor_status(
                    app,
                )));
                return Ok(true);
            }
            Ok(RefactorCommand::Resume) => {
                let Some(mode) = active.filter(|mode| mode.is_refactor()) else {
                    app.push_display_message(DisplayMessage::system(
                        "No saved refactor run found for this session. Use /refactor or /refactor plan to start one.",
                    ));
                    return Ok(true);
                };
                let todos = commands::incomplete_poke_todos(app);
                let incomplete: Vec<_> = todos.iter().collect();
                LoopPrompt {
                    mode: Some(mode),
                    prompt: commands::build_refactor_resume_prompt(mode, &incomplete),
                    notice: resume_notice(mode, busy),
                    label: "/refactor resume",
                    interrupt_reason: "slash_refactor_resume",
                }
            }
            Ok(RefactorCommand::Stop) => {
                if !busy
                    && !active.is_some_and(app_mod::ImproveMode::is_refactor)
                    && commands::incomplete_poke_todos(app).is_empty()
                {
                    app.push_display_message(DisplayMessage::system(
                        "No active refactor loop to stop. Use /refactor to start one.",
                    ));
                    return Ok(true);
                }
                LoopPrompt {
                    mode: None,
                    prompt: commands::refactor_stop_prompt(),
                    notice: commands::refactor_stop_notice(busy),
                    label: "/refactor stop",
                    interrupt_reason: "slash_refactor_stop",
                }
            }
            Ok(RefactorCommand::Run { plan_only, focus }) => LoopPrompt {
                mode: Some(commands::refactor_mode_for(plan_only)),
                prompt: commands::build_refactor_prompt(plan_only, focus.as_deref()),
                notice: commands::refactor_launch_notice(plan_only, focus.as_deref(), busy),
                label: if plan_only {
                    "/refactor plan"
                } else {
                    "/refactor"
                },
                interrupt_reason: "slash_refactor_run",
            },
        }
    } else {
        return Ok(false);
    };

    // Don't replace a running turn, mark the loop active or announce a
    // launch until the corresponding socket write has succeeded.
    if busy {
        remote.cancel_with_reason(request.interrupt_reason).await?;
        app.set_status_notice(format!("Interrupting for {}...", request.label));
        app.queued_messages.push(request.prompt);
    } else {
        begin_remote_send(app, remote, request.prompt, vec![], true, None, true, 0).await?;
    }
    set_remote_improve_mode(app, request.mode);
    app.push_display_message(DisplayMessage::system(request.notice));
    Ok(true)
}
