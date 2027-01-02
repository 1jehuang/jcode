use super::{App, ToolCall};
use crate::bus::{BatchProgress, BatchSubcallState};
use crate::todo::TodoItem;

impl App {
    // Human input can change the scope without starting a new turn.
    pub(super) fn reset_request_progress(&mut self) {
        if let Some(progress) = &mut self.request_progress {
            *progress = Default::default();
        }
    }

    pub(super) fn receive_batch_progress(&mut self, batch: BatchProgress) {
        // Snapshots are cumulative. A later sibling must not re-adopt a pre-redirect write.
        let previous = self.batch_progress.as_ref().filter(|old| {
            old.session_id == batch.session_id && old.tool_call_id == batch.tool_call_id
        });
        if self.request_progress.is_some()
            && self.active_client_session_id() == Some(batch.session_id.as_str())
            && batch.subcalls.iter().enumerate().any(|(i, child)| {
                matches!(child.state, BatchSubcallState::Succeeded)
                    && crate::tool::request_progress::writes_todos(
                        &child.tool_call.name,
                        &child.tool_call.input,
                    )
                    && !previous
                        .and_then(|old| old.subcalls.get(i))
                        .is_some_and(|prior| matches!(prior.state, BatchSubcallState::Succeeded))
            })
        {
            self.track_request_todos();
            self.request_remote_todos_refresh_soon();
        }
        self.batch_progress = Some(batch);
    }
}

#[derive(Default)]
pub(super) struct RequestProgress {
    model: Option<u8>,
    todos: Option<u8>,
    pub(super) tracking_todos: bool,
}

impl RequestProgress {
    pub(super) fn observe(&mut self, call: &ToolCall, failed: bool) {
        if failed {
            self.model = None;
        } else if let Some(pct) = crate::tool::request_progress::estimate(&call.name, &call.input) {
            self.model = Some(pct);
        }
    }

    pub(super) fn update_todos(&mut self, todos: &[TodoItem]) {
        self.tracking_todos = true;
        self.todos = (!todos.is_empty()).then(|| {
            let done = todos
                .iter()
                .filter(|todo| todo.status == "completed")
                .count();
            (100 * done / todos.len()) as u8
        });
    }

    pub(super) fn percent(&self) -> u8 {
        // Recompute instead of taking a high-water mark: scope can grow.
        let estimate = match (self.model, self.todos) {
            (Some(model), Some(todos)) => (model + todos) / 2,
            (model, todos) => model.or(todos).unwrap_or(0),
        };
        // Even a finished plan can still need verification or a final answer.
        estimate.min(99)
    }
}
