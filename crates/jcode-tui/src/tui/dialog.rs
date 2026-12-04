//! Stacked list and detail dialogs. The first consumer is live background tasks.

use crate::protocol::{RewindCheckpoint, RewindMode};
use crossterm::event::{KeyCode, KeyModifiers};
use jcode_tui_style::theme::{accent_color, dim_color, error_color, success_color, warning_color};
use ratatui::prelude::*;

#[path = "dialog_rewind.rs"]
mod rewind;

#[path = "dialog_render.rs"]
mod render;
#[path = "dialog_tasks.rs"]
mod tasks;
pub use tasks::{ShellTask, TAIL_LINES, TaskTarget, TasksSnapshot, read_output_tail, task_pill};
pub(crate) use tasks::{open_task_file, single_line};

pub(crate) fn is_command(input: &str) -> bool {
    matches!(input.split_whitespace().next(), Some("/tasks" | "/rewind"))
}

#[derive(Debug, Clone, PartialEq)]
enum Route {
    Tasks,
    TaskShell(String),
    TaskAgent(String),
    RewindList,
    RewindModes(String),
}

#[derive(Debug, Clone, PartialEq)]
enum ItemAction {
    Open(Route),
    Close,
    Back,
    Rewind(String, RewindMode),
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
    search_text: String,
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
    notes: Vec<String>,
    searchable: bool,
    filter: String,
    numbered: bool,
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
            notes: Vec::new(),
            searchable: false,
            filter: String::new(),
            numbered: false,
        }
    }
    fn visible(&self) -> Vec<usize> {
        let query = self.filter.to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                (query.is_empty()
                    || item.label.to_lowercase().contains(&query)
                    || item.search_text.to_lowercase().contains(&query)
                    || item
                        .meta
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query)))
                .then_some(index)
            })
            .collect()
    }
}

#[derive(Debug, PartialEq)]
pub enum DialogKey {
    Handled,
    Close,
    StopTask(TaskTarget),
    EnterAgent(String),
    Rewind(String, RewindMode),
}

pub struct Dialog {
    stack: Vec<View>,
    tasks: Option<TasksSnapshot>,
    rewind: Option<Vec<RewindCheckpoint>>,
    pub(crate) pending_rewind: bool,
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
        let typing = self.stack.last().is_some_and(|view| view.searchable)
            && modifiers == KeyModifiers::SHIFT
            && matches!(code, KeyCode::Char(_));
        if !modifiers.is_empty()
            && !typing
            && !(code == KeyCode::BackTab && modifiers == KeyModifiers::SHIFT)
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
        let visible = view.visible();
        let count = visible.len();
        match code {
            KeyCode::Esc if !view.filter.is_empty() => {
                view.filter.clear();
                view.selected = 0;
            }
            KeyCode::Esc => {
                self.status = None;
                self.stack.pop();
                if self.stack.is_empty() {
                    return DialogKey::Close;
                }
            }
            KeyCode::Char(ch) if view.numbered && ('1'..='9').contains(&ch) => {
                let action = view
                    .items
                    .get(usize::from(ch as u8 - b'1'))
                    .and_then(|item| item.action.clone());
                return self.run_action(action);
            }
            KeyCode::Char(ch) if view.searchable => {
                view.filter.push(ch);
                view.selected = 0;
            }
            KeyCode::Backspace if view.searchable => {
                view.filter.pop();
                view.selected = 0;
            }
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') if count > 0 => {
                view.selected = if matches!(view.route, Route::RewindList) {
                    view.selected.saturating_sub(1)
                } else {
                    (view.selected + count - 1) % count
                };
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') if count > 0 => {
                view.selected = if matches!(view.route, Route::RewindList) {
                    (view.selected + 1).min(count - 1)
                } else {
                    (view.selected + 1) % count
                };
            }
            KeyCode::Home => view.selected = 0,
            KeyCode::End => view.selected = count.saturating_sub(1),
            KeyCode::PageUp => view.selected = view.selected.saturating_sub(10),
            KeyCode::PageDown => view.selected = (view.selected + 10).min(count.saturating_sub(1)),
            KeyCode::Enter => {
                let action = visible
                    .get(view.selected)
                    .and_then(|index| view.items.get(*index))
                    .and_then(|item| item.action.clone());
                return self.run_action(action);
            }
            _ => {}
        }
        DialogKey::Handled
    }

    fn run_action(&mut self, action: Option<ItemAction>) -> DialogKey {
        match action {
            Some(ItemAction::Open(route)) => {
                self.status = None;
                self.stack.push(self.build(&route));
            }
            Some(ItemAction::Close) => return DialogKey::Close,
            Some(ItemAction::Back) => {
                self.stack.pop();
            }
            Some(ItemAction::Rewind(id, mode)) if !self.pending_rewind => {
                self.pending_rewind = true;
                self.status = Some("Restoring checkpoint…".into());
                return DialogKey::Rewind(id, mode);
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
            Route::RewindList => self.rewind_list_view(),
            Route::RewindModes(id) => self.rewind_modes_view(id),
        }
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "dialog_rewind_tests.rs"]
mod rewind_tests;
