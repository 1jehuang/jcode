//! Purpose: Route the TUI /feedback command through the typed maintainer-feedback report service and show its truthful outcome.
//! Invariants: Only a report that left the machine is shown as queued; telemetry-off and sanitized-empty input say not sent.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/commands_feedback.rs
//! ├── crates/jcode-app-core/src/tool/feedback/report.rs
//! ├── crates/jcode-base/src/lib.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! └── crates/jcode-tui/src/tui/app/commands_feedback_tests.rs
use super::{App, DisplayMessage};
use crate::tool::feedback::report::{ReportRequest, ReportSender, TelemetryQueueSender, submit};

pub(in crate::tui::app) fn handle_feedback_command(app: &mut App, trimmed: &str) -> bool {
    submit_feedback(
        app,
        trimmed,
        crate::telemetry::is_enabled(),
        &TelemetryQueueSender,
    )
}

fn submit_feedback(
    app: &mut App,
    trimmed: &str,
    telemetry_enabled: bool,
    sender: &dyn ReportSender,
) -> bool {
    let Some(rest) = trimmed.strip_prefix("/feedback") else {
        return false;
    };

    let feedback = rest.trim();
    if feedback.is_empty() {
        app.push_display_message(DisplayMessage::error(
            "Usage: /feedback <your feedback>".to_string(),
        ));
        return true;
    }

    let request = ReportRequest {
        raw: feedback,
        draft_dir: None,
        send: true,
        telemetry_enabled,
    };
    match submit(request, sender) {
        Ok(outcome) if outcome.left_machine() => {
            app.push_display_message(DisplayMessage::system(outcome.message()));
            app.set_status_notice("Feedback queued");
        }
        Ok(outcome) => app.push_display_message(DisplayMessage::error(outcome.message())),
        Err(error) => app.push_display_message(DisplayMessage::error(format!(
            "Feedback was not sent: {error}."
        ))),
    }
    true
}

#[cfg(test)]
#[path = "commands_feedback_tests.rs"]
mod tests;
