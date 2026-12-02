//! Purpose: Persist daemon fork snapshots and summary-only handoff children before returning their identities.
//! Invariants: Only missing persisted parents permit live fallback; handoff copies todo intent without source task wake ownership.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/server/session_transfer_snapshot.rs
//! ├── crates/jcode-app-core/src/server/session_transfer_snapshot_clone_tests.rs
//! ├── crates/jcode-app-core/src/session_env.rs
//! ├── crates/jcode-base/src/auth/codex.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session/agent_models.rs
//! ├── crates/jcode-base/src/session/clone_policy.rs
//! ├── crates/jcode-base/src/todo.rs
//! ├── external: anyhow [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/server/session_transfer_snapshot.rs
//! └── none

use super::*;

#[cfg(test)]
#[path = "session_transfer_snapshot_clone_tests.rs"]
mod clone_tests;

#[cfg(test)]
pub(super) fn clone_split_session(
    parent_session_id: &str,
    live_parent: Option<&Session>,
) -> anyhow::Result<(String, String)> {
    clone_split_session_with_feedback(parent_session_id, live_parent, None)
}

/// Fork a saved conversation for another client surface. The working directory comes from the
/// caller because a client may open the copy from a workspace path that differs from the saved
/// snapshot's spelling.
pub fn fork_session(
    parent_session_id: &str,
    working_dir: Option<&str>,
) -> anyhow::Result<(String, String)> {
    // A client surface takes over the conversation, so the copy also carries the
    // plan and todo view the user configured for it.
    clone_split_session_with_options(parent_session_id, None, working_dir, None, true)
}

pub(super) fn clone_split_session_with_feedback(
    parent_session_id: &str,
    live_parent: Option<&Session>,
    feedback_role: Option<&str>,
) -> anyhow::Result<(String, String)> {
    clone_split_session_with_options(parent_session_id, live_parent, None, feedback_role, false)
}

fn clone_split_session_with_options(
    parent_session_id: &str,
    live_parent: Option<&Session>,
    working_dir: Option<&str>,
    feedback_role: Option<&str>,
    copy_todo_state: bool,
) -> anyhow::Result<(String, String)> {
    let working_dir = working_dir.map(str::trim).filter(|dir| !dir.is_empty());
    if let Some(dir) = working_dir
        && !std::path::Path::new(dir).is_absolute()
    {
        anyhow::bail!("fork working directory must be absolute: {dir}");
    }
    // Keep the persisted snapshot authoritative, including while the parent is
    // busy. A brand-new Agent may not have saved anything yet, however. Only a
    // missing snapshot permits an in-memory fallback, never corrupt/unreadable
    // history or a session belonging to a different client.
    let parent = Session::load(parent_session_id).or_else(|error| {
        let missing = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        match live_parent.filter(|parent| missing && parent.id == parent_session_id) {
            Some(parent) => Ok(parent.clone()),
            None => Err(error),
        }
    })?;

    let mut child = parent.clone_for_fork();
    if let Some(dir) = working_dir {
        child.working_dir = Some(dir.to_owned());
    }
    if let Some(role) = feedback_role {
        let (target, one_shot) = match role {
            "review" => ("review", true),
            "autoreview" => ("review", false),
            "judge" => ("judge", true),
            "autojudge" => ("judge", false),
            _ => anyhow::bail!("Unknown feedback role: {role}"),
        };
        let config = crate::config::Config::load_strict()?;
        let global = if target == "review" {
            config.autoreview.model
        } else {
            config.autojudge.model
        };
        match parent.effective_agent_model(target, global) {
            Some(model) if model != "inherit" => child.model = Some(model),
            Some(_) => {}
            None if one_shot => {
                if let Ok(credentials) = crate::auth::codex::load_credentials()
                    && (!credentials.refresh_token.trim().is_empty()
                        || credentials.id_token.is_some())
                {
                    child.model = Some("gpt-5.5".to_string());
                    child.provider_key = Some("openai".to_string());
                }
            }
            None => {}
        }
    }
    child.save()?;
    if copy_todo_state {
        copy_fork_todo_state(parent_session_id, &child.id)?;
    }

    crate::session_env::inherit_session_env(parent_session_id, &child.id);
    let name = child.display_name().to_string();
    Ok((child.id.clone(), name))
}

/// Move the todo view with the conversation, but not the parent's live links.
/// Background waits and worker assignments point at process-owned tasks and
/// session ids that the fork cannot resume.
fn copy_fork_todo_state(parent_session_id: &str, child_session_id: &str) -> anyhow::Result<()> {
    let mut todos = crate::todo::load_todos(parent_session_id)?;
    for todo in &mut todos {
        todo.waiting_on.clear();
        todo.waiting_reason = None;
        todo.assigned_to = None;
    }
    crate::todo::save_todos(child_session_id, &todos)?;
    // Plan and goals live in separate files, so copying only the todo list
    // would drop the title, intent and feedback-loop assessments.
    let plan = crate::todo::load_plan(parent_session_id)?;
    if plan != crate::todo::TodoPlan::default() {
        crate::todo::save_plan(child_session_id, &plan)?;
    }
    let goals = crate::todo::load_goals(parent_session_id)?;
    if !goals.is_empty() {
        crate::todo::save_goals(child_session_id, &goals)?;
    }
    Ok(())
}

pub(super) fn transfer_active_messages(session: &Session) -> Vec<crate::message::Message> {
    let start = session
        .compaction
        .as_ref()
        .map(|state| state.compacted_count.min(session.messages.len()))
        .unwrap_or(0);
    session.messages[start..]
        .iter()
        .map(crate::session::StoredMessage::to_message)
        .collect()
}

pub(super) fn create_transfer_child_session(
    parent_session_id: &str,
    parent: &Session,
    compaction: Option<Arc<crate::session::StoredCompactionState>>,
) -> anyhow::Result<(String, String)> {
    let mut todos = crate::todo::load_todos(parent_session_id)?;
    // Background tasks belong to the source session. A fresh session must
    // reassess those results, not inherit foreign task IDs or their wakes.
    for todo in &mut todos {
        todo.waiting_on.clear();
        todo.waiting_reason = None;
    }
    let mut child = parent.create_handoff_child(compaction);
    child.save()?;
    crate::todo::save_todos(&child.id, &todos)?;
    crate::session_env::inherit_session_env(parent_session_id, &child.id);
    Ok((child.id.clone(), child.display_name().to_string()))
}
