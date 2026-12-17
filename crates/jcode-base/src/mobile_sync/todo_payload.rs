//! The account API drops the **entire** array over either limit. Never send
//! a truncated list (or an empty clear) in its place. Keep the title even
//! when the list is omitted, and encode accepted lists just once per pass.
use super::*;
use crate::todo::{TodoItem, derive_session_title, load_plan, load_todos};
use jcode_todo_policy::store::{TodoFile, todo_file_path};
use serde_json::value::{RawValue, to_raw_value};

const MAX_ITEMS: usize = 200;
const MAX_JSON_UNITS: usize = 32_768;
// The todo store writes compact UTF-8 JSON. Three bytes per UTF-16 code
// unit is an upper bound, including JSON escapes (which are ASCII).
const MAX_JSON_BYTES: usize = MAX_JSON_UNITS * 3;

fn encode(todos: &[TodoItem]) -> Option<Box<RawValue>> {
    if todos.len() > MAX_ITEMS {
        return None;
    }
    let Ok(json) = to_raw_value(todos) else {
        crate::logging::debug("Omitting unserializable mobile todo list");
        return None;
    };
    let text = json.get();
    (text.len() <= MAX_JSON_UNITS || text.encode_utf16().count() <= MAX_JSON_UNITS).then_some(json)
}

pub(super) fn load(session: &Session) -> (Option<String>, Option<Box<RawValue>>) {
    let id = &session.id;
    if !valid_session_id(id) {
        return (None, None);
    }
    let plan = load_plan(id).unwrap_or_else(|_| {
        crate::logging::debug("Mobile plan unavailable, deriving title from todos");
        Default::default()
    });
    let oversized = storage::jcode_dir().is_ok_and(|home| {
        std::fs::metadata(todo_file_path(&home, id, TodoFile::Todos))
            .is_ok_and(|meta| meta.len() > MAX_JSON_BYTES as u64)
    });
    if oversized {
        // A plan title takes precedence over every todo, and an explicit
        // session title or saved label beats even the plan. In those cases
        // no part of a multi-megabyte todo file needs to be read at all.
        let present = |text: &Option<String>| text.as_deref().is_some_and(|s| !s.trim().is_empty());
        if present(&plan.title)
            || present(&session.custom_title)
            || (session.saved && present(&session.save_label))
        {
            return (plan.title, None);
        }
    }
    let Ok(todos) = load_todos(id) else {
        return (None, None);
    };
    let title = derive_session_title(&todos, &plan);
    let json = if oversized { None } else { encode(&todos) };
    (title, json)
}

#[cfg(test)]
#[path = "todo_payload_tests.rs"]
mod tests;
