// Purpose: Build the standalone resume session picker with project scope defaults.
use super::*;

pub(super) fn standalone_resume_picker(current_dir: Option<String>) -> SessionPicker {
    let mut picker = SessionPicker::loading();
    picker.activate_search();
    picker.set_current_dir(current_dir);
    picker.apply_resume_project_scope_default();
    picker
}
