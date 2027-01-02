//! Stacked list and detail dialogs. The first consumer is live background tasks.

use crossterm::event::{KeyCode, KeyModifiers};
use jcode_tui_style::theme::{accent_color, dim_color, error_color, success_color, warning_color};
use ratatui::prelude::*;

#[path = "dialog_render.rs"]
mod render;
#[path = "dialog_tasks.rs"]
mod tasks;
pub use tasks::{
    BackgroundTaskRow, BackgroundTaskRowStatus, ShellTask, TAIL_LINES, TaskTarget, TasksSnapshot,
    read_output_tail, task_pill,
};
pub(crate) use tasks::{open_task_file, single_line};

#[derive(Debug, Clone, PartialEq)]
enum Route {
    Tasks,
    TaskShell(String),
    TaskAgent(String),
}

#[derive(Debug, Clone, PartialEq)]
enum ItemAction {
    Open(Route),
}

#[derive(Debug, Clone, Copy)]
enum Tone {
    Success,
    Error,
    Warning,
    Running,
}

impl Tone {
    fn glyph(self) -> &'static str {
        match self {
            Self::Success => "✔",
            Self::Error => "✘",
            Self::Warning => "⚠",
            Self::Running => "●",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Success => success_color(),
            Self::Error => error_color(),
            Self::Warning => warning_color(),
            Self::Running => accent_color(),
        }
    }
}

#[derive(Debug, Clone)]
struct Item {
    group: Option<String>,
    icon: Option<Tone>,
    label: String,
    meta: Vec<String>,
    action: Option<ItemAction>,
}

#[derive(Debug, Clone)]
struct View {
    route: Route,
    title: String,
    subtitle: String,
    info: Vec<(String, String)>,
    items: Vec<Item>,
    empty: String,
    selected: usize,
    boxed: Option<(String, Vec<String>, String)>,
}

impl View {
    fn new(route: Route, title: impl Into<String>) -> Self {
        Self {
            route,
            title: title.into(),
            subtitle: String::new(),
            info: Vec::new(),
            items: Vec::new(),
            empty: String::new(),
            selected: 0,
            boxed: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum DialogKey {
    Handled,
    Close,
    StopTask(TaskTarget),
    EnterAgent(String),
}

pub struct Dialog {
    stack: Vec<View>,
    tasks: Option<TasksSnapshot>,
    status: Option<String>,
}

impl Dialog {
    pub fn set_status(&mut self, status: Option<String>) {
        self.status = status;
    }

    pub fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> DialogKey {
        if matches!(code, KeyCode::Char('c' | 'd')) && modifiers == KeyModifiers::CONTROL {
            return DialogKey::Close;
        }
        if !modifiers.is_empty() && !(code == KeyCode::BackTab && modifiers == KeyModifiers::SHIFT)
        {
            return DialogKey::Handled;
        }
        if modifiers.is_empty()
            && let Some(action) = self.tasks_key(code)
        {
            return action;
        }
        let Some(view) = self.stack.last_mut() else {
            return DialogKey::Close;
        };
        let count = view.items.len();
        match code {
            KeyCode::Esc => {
                self.status = None;
                self.stack.pop();
                if self.stack.is_empty() {
                    return DialogKey::Close;
                }
            }
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') if count > 0 => {
                view.selected = (view.selected + count - 1) % count;
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') if count > 0 => {
                view.selected = (view.selected + 1) % count;
            }
            KeyCode::Home => view.selected = 0,
            KeyCode::End => view.selected = count.saturating_sub(1),
            KeyCode::PageUp => view.selected = view.selected.saturating_sub(10),
            KeyCode::PageDown => view.selected = (view.selected + 10).min(count.saturating_sub(1)),
            KeyCode::Enter => {
                if let Some(ItemAction::Open(route)) = view
                    .items
                    .get(view.selected)
                    .and_then(|item| item.action.clone())
                {
                    self.status = None;
                    self.stack.push(self.build(&route));
                }
            }
            _ => {}
        }
        DialogKey::Handled
    }

    fn rebuild(&mut self) {
        for view in std::mem::take(&mut self.stack) {
            let mut fresh = self.build(&view.route);
            if fresh.title.is_empty() {
                break;
            }
            let followed = view
                .items
                .get(view.selected)
                .and_then(|item| item.action.as_ref());
            fresh.selected = followed
                .and_then(|action| {
                    fresh
                        .items
                        .iter()
                        .position(|item| item.action.as_ref() == Some(action))
                })
                .unwrap_or_else(|| view.selected.min(fresh.items.len().saturating_sub(1)));
            self.stack.push(fresh);
        }
    }

    fn build(&self, route: &Route) -> View {
        match route {
            Route::Tasks => self.tasks_list_view(),
            Route::TaskShell(id) => self.task_shell_view(id),
            Route::TaskAgent(id) => self.task_agent_view(id),
        }
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;
