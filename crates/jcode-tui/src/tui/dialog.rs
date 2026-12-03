//! Stacked list and detail dialogs. The first consumer is live background tasks.

use crossterm::event::{KeyCode, KeyModifiers};
use jcode_tui_style::theme::{accent_color, dim_color, error_color, success_color, warning_color};
use ratatui::prelude::*;

#[path = "dialog_mcp.rs"]
mod mcp;
#[path = "dialog_plugin.rs"]
mod plugin;
#[path = "dialog_render.rs"]
mod render;
#[path = "dialog_tasks.rs"]
mod tasks;
pub use tasks::{ShellTask, TAIL_LINES, TaskTarget, TasksSnapshot, read_output_tail, task_pill};
pub(crate) use tasks::{open_task_file, single_line};

pub(crate) fn is_command(input: &str) -> bool {
    matches!(
        input.split_whitespace().next(),
        Some("/tasks" | "/plugin" | "/mcp")
    )
}

#[derive(Debug, Clone, PartialEq)]
enum Route {
    Tasks,
    TaskShell(String),
    TaskAgent(String),
    Plugin(String),
    PluginDetail(String, String, String),
    PluginConfirm(Vec<String>),
    PluginAddMarketplace,
    Mcp,
    McpServer(String),
    McpTools(String),
    McpTool(String, String),
    McpReview(String, String, bool),
    McpClearAuth(String, String),
    McpAuth,
}

#[derive(Debug, Clone, PartialEq)]
enum ItemAction {
    Open(Route),
    Back,
    Plugin(Vec<String>),
    Mcp(Vec<String>),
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
    body: Vec<String>,
    body_scroll: usize,
    body_column: usize,
    notes: Vec<String>,
    searchable: bool,
    filter: String,
    on_escape: Option<ItemAction>,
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
            body: Vec::new(),
            body_scroll: 0,
            body_column: 0,
            notes: Vec::new(),
            searchable: false,
            filter: String::new(),
            on_escape: None,
        }
    }

    fn visible(&self) -> Vec<usize> {
        let query = self.filter.to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                (query.is_empty()
                    || item.label.to_lowercase().contains(&query)
                    || item
                        .meta
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query)))
                .then_some(i)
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
}

pub struct Dialog {
    stack: Vec<View>,
    tasks: Option<TasksSnapshot>,
    plugin: Option<plugin::PluginState>,
    mcp: Option<mcp::McpState>,
    status: Option<String>,
}

impl Dialog {
    pub fn set_status(&mut self, status: Option<String>) {
        self.status = status;
    }

    pub fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> DialogKey {
        self.refresh_plugin();
        if matches!(code, KeyCode::Char('c' | 'd')) && modifiers == KeyModifiers::CONTROL {
            return DialogKey::Close;
        }
        let typing = (self.plugin.is_some() || self.mcp.is_some())
            && modifiers == KeyModifiers::SHIFT
            && matches!(code, KeyCode::Char(_));
        if !modifiers.is_empty()
            && !typing
            && !(code == KeyCode::BackTab && modifiers == KeyModifiers::SHIFT)
        {
            return DialogKey::Handled;
        }
        if self.plugin.is_some() && self.handle_plugin_key(code) {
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
        if self.mcp.is_some() && mcp::handle_body_key(view, code) {
            return DialogKey::Handled;
        }
        if matches!(&view.route, Route::Plugin(tab) if tab == "errors") {
            let next = match code {
                KeyCode::Up | KeyCode::BackTab => Some(view.body_scroll.saturating_sub(1)),
                KeyCode::Down | KeyCode::Tab => Some(view.body_scroll.saturating_add(1)),
                KeyCode::PageUp => Some(view.body_scroll.saturating_sub(10)),
                KeyCode::PageDown => Some(view.body_scroll.saturating_add(10)),
                KeyCode::Home => Some(0),
                KeyCode::End => Some(view.body.len()),
                _ => None,
            };
            if let Some(next) = next {
                view.body_scroll = next.min(view.body.len().saturating_sub(1));
                return DialogKey::Handled;
            }
        }
        let visible = view.visible();
        let count = visible.len();
        match code {
            KeyCode::Esc if !view.filter.is_empty() => {
                view.filter.clear();
                view.selected = 0;
            }
            KeyCode::Esc => {
                if let Some(action) = view.on_escape.clone() {
                    self.run(Some(action));
                    return DialogKey::Handled;
                }
                self.status = None;
                self.stack.pop();
                if self.stack.is_empty() {
                    return DialogKey::Close;
                }
            }
            KeyCode::Char(c) if view.searchable => {
                view.filter.push(c);
                view.selected = 0;
            }
            KeyCode::Backspace if view.searchable => {
                view.filter.pop();
                view.selected = 0;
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
                let action = visible
                    .get(view.selected)
                    .and_then(|i| view.items.get(*i).and_then(|item| item.action.clone()));
                self.status = None;
                self.run(action);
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
            fresh.filter = view.filter.clone();
            fresh.body_scroll = view.body_scroll.min(fresh.body.len().saturating_sub(1));
            fresh.body_column = if fresh.body == view.body {
                view.body_column
            } else {
                0
            };
            let followed = view
                .visible()
                .get(view.selected)
                .and_then(|i| view.items.get(*i))
                .and_then(|item| item.action.as_ref());
            fresh.selected = followed
                .and_then(|action| {
                    fresh
                        .visible()
                        .iter()
                        .position(|i| fresh.items[*i].action.as_ref() == Some(action))
                })
                .unwrap_or_else(|| view.selected.min(fresh.visible().len().saturating_sub(1)));
            self.stack.push(fresh);
        }
    }

    fn build(&self, route: &Route) -> View {
        match route {
            Route::Tasks => self.tasks_list_view(),
            Route::TaskShell(id) => self.task_shell_view(id),
            Route::TaskAgent(id) => self.task_agent_view(id),
            route if self.mcp.is_some() => self.mcp_view(route),
            route => self.plugin_view(route),
        }
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;
