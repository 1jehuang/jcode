use super::*;

pub(super) fn handle_disconnected_local_command(app: &mut App, trimmed: &str) -> bool {
    if trimmed.split_whitespace().next() == Some("/tasks") && !app.pending_images.is_empty() {
        app.set_status_notice("Send or stash attached images before opening tasks");
        return true;
    }
    let handled = super::super::commands_dispatch::dispatch_local_command(app, trimmed);

    if handled {
        if trimmed.starts_with('/') {
            crate::telemetry::record_command_family(trimmed);
        }
        app.input.clear();
        app.cursor_pos = 0;
        app.reset_tab_completion();
        app.sync_model_picker_preview_from_input();
        app.clear_input_undo_history();
    }

    handled
}
