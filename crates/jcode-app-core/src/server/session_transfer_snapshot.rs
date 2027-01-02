//! Snapshot preparation for session split and transfer actions.

use super::*;

enum CopyKind {
    Split,
    Fork,
    MobileFork,
}

pub(super) fn clone_split_session(
    parent_session_id: &str,
    live_parent: Option<&Session>,
) -> anyhow::Result<(String, String)> {
    clone_split_session_with_working_dir(parent_session_id, live_parent, None, CopyKind::Split)
}

/// Fork a saved conversation for another client surface. The working directory comes from the
/// caller because a client may open the copy from a workspace path that differs from the saved
/// snapshot's spelling.
pub fn fork_session(
    parent_session_id: &str,
    working_dir: Option<&str>,
) -> anyhow::Result<(String, String)> {
    // A client surface takes over the conversation, so the copy also carries the
    // model routing, review toggles and plan the user configured for it.
    clone_split_session_with_working_dir(parent_session_id, None, working_dir, CopyKind::Fork)
}

fn clone_split_session_with_working_dir(
    parent_session_id: &str,
    live_parent: Option<&Session>,
    working_dir: Option<&str>,
    kind: CopyKind,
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

    anyhow::ensure!(
        parent.id == parent_session_id,
        "fork source identity mismatch"
    );
    let child = copy_snapshot(&parent, working_dir, kind)?;
    let name = child.display_name().to_string();
    Ok((child.id, name))
}

/// The daemon already loaded and verified the source snapshot and local cwd.
pub(in crate::server) fn fork_mobile_session(
    parent: &Session,
    cwd: &str,
) -> anyhow::Result<Session> {
    copy_snapshot(parent, Some(cwd), CopyKind::MobileFork)
}

fn copy_snapshot(
    parent: &Session,
    working_dir: Option<&str>,
    kind: CopyKind,
) -> anyhow::Result<Session> {
    let mut child = Session::create(Some(parent.id.clone()), None);
    child.created_from_phone = matches!(kind, CopyKind::MobileFork);
    child.inherit_history(parent);
    child.system_prompt = parent.system_prompt.clone();
    child.tool_allowlist = parent.tool_allowlist.clone();
    child.working_dir = working_dir
        .map(str::to_owned)
        .or_else(|| parent.working_dir.clone());
    child.model = parent.model.clone();
    // Keep the same provider account. Replayed provider-native blocks (Anthropic
    // web search `encrypted_content`) are bound to the account that produced
    // them, and another account rejects the whole request with a 400.
    child.inherit_provider_route(parent);
    if !matches!(kind, CopyKind::Split) {
        child.reasoning_effort = parent.reasoning_effort.clone();
        child.context_cap = parent.context_cap;
        child.subagent_model = parent.subagent_model.clone();
        child.agent_model_overrides = parent.agent_model_overrides.clone();
        child.improve_mode = parent.improve_mode;
        child.autoreview_enabled = parent.autoreview_enabled;
        child.autojudge_enabled = parent.autojudge_enabled;
        child.is_canary = parent.is_canary;
        child.testing_build = parent.testing_build.clone();
    }
    child.status = crate::session::SessionStatus::Closed;
    child.save_fork(&parent.id, parent.display_name())?;
    // The copied history still cites folded tool results, so the child needs the
    // same expansion grants the parent had or `fold_expand` rejects it.
    crate::folding::inherit_ref_grants_for_history(&child.id, &parent.id, &child.messages);
    if matches!(kind, CopyKind::Split) {
        crate::server::initialize_split_session(&child.id)?;
    }
    crate::session_env::inherit_session_env(&parent.id, &child.id);
    Ok(child)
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
    let mut child = Session::create(Some(parent_session_id.to_string()), None);
    child.messages.clear();
    child.compaction = compaction;
    child.system_prompt = parent.system_prompt.clone();
    child.tool_allowlist = parent.tool_allowlist.clone();
    child.working_dir = parent.working_dir.clone();
    child.model = parent.model.clone();
    child.inherit_provider_route(parent);
    child.subagent_model = parent.subagent_model.clone();
    child.improve_mode = parent.improve_mode;
    child.autoreview_enabled = parent.autoreview_enabled;
    child.autojudge_enabled = parent.autojudge_enabled;
    child.is_canary = parent.is_canary;
    child.testing_build = parent.testing_build.clone();
    child.provider_session_id = None;
    child.status = crate::session::SessionStatus::Closed;
    child.save()?;
    crate::todo::copy_fork_todo_state(parent_session_id, &child.id)?;
    crate::session_env::inherit_session_env(parent_session_id, &child.id);
    Ok((child.id.clone(), child.display_name().to_string()))
}
