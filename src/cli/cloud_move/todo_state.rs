//! Stage and restore the session todo list and its portable metadata.
use super::copy_if_exists;
use crate::storage;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub(super) fn stage_todo_state(session_id: &str, stage: &Path) -> Result<()> {
    copy_if_exists(&todo_file(session_id)?, &stage.join("todos.json"))?;
    let dir = stage.join("todo-state");
    for (name, source) in crate::todo::fork_sidecars(session_id)? {
        if source.is_file() {
            std::fs::create_dir_all(&dir)?;
            std::fs::copy(source, dir.join(name))?;
        }
    }
    Ok(())
}

pub(super) fn install_todo_state(session_id: &str, stage: &Path) -> Result<()> {
    let files = crate::todo::fork_sidecars(session_id)?;
    let metadata = files
        .into_iter()
        .map(|(name, dest)| (stage.join("todo-state").join(name), dest));
    let todos = (stage.join("todos.json"), todo_file(session_id)?);
    for (source, dest) in metadata.chain([todos]) {
        if source.is_file() {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(source, dest)?;
        }
    }
    Ok(())
}

pub(super) fn todo_file(session_id: &str) -> Result<PathBuf> {
    Ok(storage::jcode_dir()?
        .join("todos")
        .join(format!("{session_id}.json")))
}
