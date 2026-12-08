//! Snapshot preparation for session split and transfer actions.

use super::*;

pub(super) fn clone_split_session(
    parent_session_id: &str,
    live_parent: Option<&Session>,
    feedback_role: Option<&str>,
) -> anyhow::Result<(String, String)> {
    clone_split_session_with_working_dir(parent_session_id, live_parent, None, false, feedback_role)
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
    clone_split_session_with_working_dir(parent_session_id, None, working_dir, true, None)
}

fn clone_split_session_with_working_dir(
    parent_session_id: &str,
    live_parent: Option<&Session>,
    working_dir: Option<&str>,
    copy_runtime_state: bool,
    feedback_role: Option<&str>,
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

    let feedback_model = if let Some(role) = feedback_role {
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
            Some(model) if model != "inherit" => Some(model),
            None if one_shot
                && crate::auth::codex::load_credentials().is_ok_and(|credentials| {
                    !credentials.refresh_token.trim().is_empty() || credentials.id_token.is_some()
                }) =>
            {
                Some(jcode_provider_core::DEFAULT_OPENAI_MODEL.to_owned())
            }
            _ => None,
        }
    } else {
        None
    };

    let mut child = Session::create(Some(parent_session_id.to_string()), None);
    child.replace_messages(parent.messages.clone());
    child.compaction = parent.compaction.clone();
    child.system_prompt = parent.system_prompt.clone();
    child.working_dir = working_dir
        .map(str::to_owned)
        .or_else(|| parent.working_dir.clone());
    child.model = parent.model.clone();
    // Keep the same provider account. Replayed provider-native blocks (Anthropic
    // web search `encrypted_content`) are bound to the account that produced
    // them, and another account rejects the whole request with a 400.
    child.provider_key = parent.provider_key.clone();
    child.route_api_method = parent.route_api_method.clone();
    if let Some(model) = feedback_model {
        let credential_provider = child.provider_key.as_deref().and_then(|key| {
            let route = jcode_provider_core::ModelRouteApiMethod::parse(key);
            if route.is_openai_credential_route() {
                Some("openai")
            } else if route.is_anthropic_credential_route() {
                Some("claude")
            } else {
                None
            }
        });
        if let Some(provider) = crate::provider::models::provider_for_model(&model)
            && child.provider_key.as_deref() != Some(provider)
            && credential_provider != Some(provider)
            && jcode_provider_core::provider_key_from_hint(child.provider_key.as_deref())
                != Some(provider)
        {
            child.provider_key = Some(provider.to_owned());
            child.route_api_method = None;
        }
        child.model = Some(model);
    }
    if copy_runtime_state {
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
    // The parent agent keeps ownership of any in-flight request; tell the
    // forked agent so it treats the next prompt as fresh work instead of
    // continuing (and duplicating) the parent's current turn.
    child.append_fork_notice(parent_session_id, parent.display_name());
    child.save()?;
    if copy_runtime_state {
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
    let mut child = Session::create(Some(parent_session_id.to_string()), None);
    child.messages.clear();
    child.compaction = compaction;
    child.system_prompt = parent.system_prompt.clone();
    child.working_dir = parent.working_dir.clone();
    child.model = parent.model.clone();
    child.provider_key = parent.provider_key.clone();
    child.route_api_method = parent.route_api_method.clone();
    child.subagent_model = parent.subagent_model.clone();
    child.improve_mode = parent.improve_mode;
    child.autoreview_enabled = parent.autoreview_enabled;
    child.autojudge_enabled = parent.autojudge_enabled;
    child.is_canary = parent.is_canary;
    child.testing_build = parent.testing_build.clone();
    child.provider_session_id = None;
    child.status = crate::session::SessionStatus::Closed;
    child.save()?;
    crate::todo::save_todos(&child.id, &todos)?;
    crate::session_env::inherit_session_env(parent_session_id, &child.id);
    Ok((child.id.clone(), child.display_name().to_string()))
}

pub(in crate::server) async fn handle_split(
    id: u64,
    client_session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    feedback_role: Option<&str>,
) {
    let started = Instant::now();
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "split_start".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
        ],
    );
    // Splitting must remain available during a streaming turn. Never await the
    // Agent lock: busy sessions can still fork their last persisted snapshot.
    let result = {
        let idle_agent = match agent.try_lock() {
            Ok(agent) => Some(agent),
            Err(error) => {
                crate::logging::debug(&format!(
                    "Split uses persisted snapshot while agent is busy: {error}"
                ));
                None
            }
        };
        clone_split_session(
            client_session_id,
            idle_agent.as_ref().map(|agent| agent.session_for_split()),
            feedback_role,
        )
    };
    let (new_session_id, new_session_name) = match result {
        Ok(result) => result,
        Err(e) => {
            crate::logging::event_warn(
                "SESSION_LIFECYCLE",
                vec![
                    ("phase", "split_error".to_string()),
                    ("request_id", id.to_string()),
                    ("session_id", client_session_id.to_string()),
                    ("error", crate::util::format_error_chain(&e)),
                    ("elapsed_ms", started.elapsed().as_millis().to_string()),
                ],
            );
            if let Err(error) = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!("Failed to save split session: {e}"),
                retry_after_secs: None,
            }) {
                crate::logging::debug(&format!("Cannot deliver split failure: {error}"));
            }
            return;
        }
    };
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "split_done".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
            ("new_session_id", new_session_id.clone()),
            ("elapsed_ms", started.elapsed().as_millis().to_string()),
        ],
    );

    if let Err(error) = client_event_tx.send(ServerEvent::SplitResponse {
        id,
        new_session_id,
        new_session_name,
    }) {
        crate::logging::debug(&format!("Cannot deliver split response: {error}"));
    }
}
