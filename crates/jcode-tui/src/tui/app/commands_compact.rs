//! Purpose: Route TUI /compact [instructions] and /compact mode commands: locally through the typed compaction service with its outcome rendered as the TUI always has, and from an attached client to the daemon only when it applies instructions.
//! Invariants: Only the standalone local process reaches this route and it owns the session, registry and provider it compacts; mode, threshold and focus share the service grammar; refusals keep the service's concrete reason.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/commands_compact.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-base/src/id.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! ├── crates/jcode-tui/src/tui/app/commands_compact_tests.rs
//! ├── crates/jcode-tui/src/tui/backend.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
use super::{App, DisplayMessage};
use crate::protocol::command::{AuthorityId, CommandOutcome};
use crate::session_commands::{
    COMPACT_CAPABILITY, CompactIntent, MetadataAuthorityContext, compact_invocation,
    compact_notice, compact_status_lines, execute_compact, parse_compact_text,
};
use crate::tui::backend::RemoteConnection;
use std::sync::LazyLock;

/// This standalone process: it loaded the session and holds its registry and
/// provider, with no daemon in between. Ephemeral, never a replay key.
static LOCAL_AUTHORITY: LazyLock<AuthorityId> =
    LazyLock::new(|| AuthorityId(crate::id::new_id("local")));
const LOCAL_CALLER: &str = "local-tui";

/// Text after `/compact`, or None for other commands such as `/compact-notifications`.
pub(in crate::tui::app) fn compact_args(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("/compact")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

fn compact_mode_status_text(mode: &str) -> String {
    format!(
        "Compaction mode: {mode}\nAvailable: reactive, proactive, semantic\nUse /compact mode <mode> to change it for this session."
    )
}

/// Attached client: the daemon runs the service for a run; mode stays on its
/// existing control request. Instructions go only to servers that apply them.
pub(in crate::tui::app) async fn handle_remote_compact_command(
    app: &mut App,
    remote: &mut RemoteConnection,
    rest: &str,
) -> anyhow::Result<()> {
    match parse_compact_text(rest) {
        Ok(CompactIntent::Run { focus }) => {
            if focus.is_some() && !remote.server_accepts_compact_focus {
                app.push_display_message(DisplayMessage::error(
                    "This jcode server cannot apply /compact instructions yet. Reload it with /server-reload, or run /compact without instructions. Nothing was compacted.",
                ));
                return Ok(());
            }
            app.push_display_message(DisplayMessage::system("Requesting compaction..."));
            remote.compact(focus).await?;
        }
        Ok(CompactIntent::ModeStatus) => {
            let mode = app.remote_compaction_mode.clone().unwrap_or_default();
            app.push_display_message(DisplayMessage::system(compact_mode_status_text(
                mode.as_str(),
            )));
        }
        Ok(CompactIntent::SetMode(mode)) => remote.set_compaction_mode(mode).await?,
        // No server stores a per-session threshold; say so without a round trip.
        Ok(CompactIntent::SetThreshold(_)) => app.push_display_message(DisplayMessage::system(
            compact_notice("command.session.compact.threshold_unwired"),
        )),
        Err(key) => app.push_display_message(DisplayMessage::error(compact_notice(key))),
    }
    Ok(())
}

pub(in crate::tui::app) fn handle_compact_command(app: &mut App, trimmed: &str) -> bool {
    let Some(rest) = compact_args(trimmed) else {
        return false;
    };
    let intent = match parse_compact_text(rest) {
        Ok(intent) => intent,
        Err(key) => {
            app.push_display_message(DisplayMessage::error(compact_notice(key)));
            return true;
        }
    };
    let capabilities = [COMPACT_CAPABILITY.to_owned()];
    let trusted = MetadataAuthorityContext {
        owning_authority: &LOCAL_AUTHORITY,
        caller_identity: LOCAL_CALLER,
        capabilities: &capabilities,
        request_scope: LOCAL_CALLER,
    };
    let session_id = app.session.id.clone();
    let invocation = compact_invocation(&session_id, &intent, &trusted);
    let outcome = execute_compact(
        &session_id,
        &app.registry.compaction(),
        app.provider.clone(),
        &app.materialized_provider_messages(),
        &invocation,
        &trusted,
    );
    show_outcome(app, outcome);
    true
}

fn show_outcome(app: &mut App, outcome: CommandOutcome) {
    let status =
        |budget: &serde_json::Value| format!("Context Status:\n{}", compact_status_lines(budget));
    match outcome {
        CommandOutcome::Completed {
            data, display_key, ..
        } => {
            let mode = data["mode"].as_str().unwrap_or_default();
            match display_key.as_str() {
                "command.session.compact.mode" => {
                    app.push_display_message(DisplayMessage::system(compact_mode_status_text(
                        mode,
                    )));
                }
                "command.session.compact.mode_set" => {
                    app.push_display_message(DisplayMessage::system(format!(
                        "✓ Compaction mode → {mode}"
                    )));
                    app.set_status_notice(format!("Compaction: {mode}"));
                }
                _ => {
                    app.set_status_notice(App::format_compaction_progress_notice(
                        std::time::Duration::ZERO,
                    ));
                    app.push_display_message(DisplayMessage::system(format!(
                        "{}\n\n{}\nThe summary will be applied automatically when ready.\nUse /help compact for details.",
                        status(&data["budget"]),
                        App::format_compaction_started_message("manual")
                    )));
                }
            }
        }
        CommandOutcome::Unsupported { error }
        | CommandOutcome::Rejected { error }
        | CommandOutcome::Conflict { error }
        | CommandOutcome::Failed { error } => match &error.detail {
            Some(detail) => app.push_display_message(DisplayMessage::system(format!(
                "{}\n\n⚠ Cannot compact: {}\nTry /fix for emergency recovery.",
                status(&detail["budget"]),
                detail["reason"].as_str().unwrap_or_default()
            ))),
            None if error.message_key.ends_with(".provider_unsupported")
                || error.message_key.ends_with(".threshold_unwired")
                || error.message_key.ends_with(".busy") =>
            {
                app.push_display_message(DisplayMessage::system(compact_notice(&error.message_key)))
            }
            None => {
                app.push_display_message(DisplayMessage::error(compact_notice(&error.message_key)))
            }
        },
        other => app.push_display_message(DisplayMessage::error(format!(
            "Compaction was not started: {other:?}"
        ))),
    }
}

#[cfg(test)]
#[path = "commands_compact_tests.rs"]
mod tests;
