use super::ToolCall;
use crate::todo::TodoItem;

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
