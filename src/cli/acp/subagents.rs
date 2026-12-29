//! Client capability negotiation and the session-scoped state that outlives a
//! single prompt: the ACP `subagent_update` roster derived from swarm status.

use super::*;
use crate::protocol::SwarmMemberStatus;
use std::collections::HashSet;

/// Optional ACP v1 client capabilities that gate agent-sent session updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AcpClientCapabilities {
    /// `clientCapabilities.subagents: {}`. ACP v1 agents MUST NOT send
    /// `subagent_update` unless the client advertised it.
    pub(super) subagents: bool,
    /// `clientCapabilities.session.notices: {}`. Without it, notifications
    /// fall back to plain agent message chunks.
    pub(super) notices: bool,
    /// `clientCapabilities.session.compaction: {}`, gating the
    /// `compaction_update` / `compaction_summary_chunk` variants.
    pub(super) compaction: bool,
    /// `clientCapabilities.plan: {}`, switching todo snapshots from the
    /// baseline `plan` update to the identified `plan_update` form.
    pub(super) plan: bool,
}

impl AcpClientCapabilities {
    pub(super) fn from_initialize_params(params: &Value) -> Self {
        let capabilities = params.get("clientCapabilities");
        Self {
            subagents: capability_enabled(capabilities.and_then(|caps| caps.get("subagents"))),
            compaction: capability_enabled(
                capabilities
                    .and_then(|caps| caps.get("session"))
                    .and_then(|session| session.get("compaction")),
            ),
            plan: capability_enabled(capabilities.and_then(|caps| caps.get("plan"))),
            notices: capability_enabled(
                capabilities
                    .and_then(|caps| caps.get("session"))
                    .and_then(|session| session.get("notices")),
            ),
        }
    }
}

/// ACP capability objects are opt-in: omitted or `null` means unsupported and
/// an object (usually `{}`) means supported.
fn capability_enabled(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

/// State that must survive across prompts for one ACP session.
#[derive(Debug, Default)]
pub(super) struct SessionActivity {
    subagents: HashMap<String, AnnouncedSubagent>,
    /// Last daemon notification mapped, to drop identical repeats.
    pub(super) last_notification: Option<String>,
    /// Compactions seen this session, so `compactionId`s stay unique across
    /// prompts and mappers: `run_prompt` builds a fresh mapper per turn, so a
    /// per-mapper counter would restart and collide on the client timeline.
    compaction_count: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct AnnouncedSubagent {
    /// The session the child was announced under. ACP forbids reparenting.
    parent: String,
    title: Option<String>,
    description: Option<String>,
    state: Value,
}

/// A mapped session update. `session_id` is `None` for the mapper's own
/// session and names an announced child for nested subagent updates.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RoutedUpdate {
    pub(super) session_id: Option<String>,
    pub(super) update: Value,
}

impl RoutedUpdate {
    pub(super) fn root(update: Value) -> Self {
        Self {
            session_id: None,
            update,
        }
    }
}

impl EventMapper {
    pub(super) fn with_client_capabilities(mut self, client: AcpClientCapabilities) -> Self {
        self.client = client;
        self
    }

    pub(super) fn with_activity(
        mut self,
        activity: Arc<std::sync::Mutex<SessionActivity>>,
    ) -> Self {
        self.activity = activity;
        self
    }

    /// Map a daemon event, including updates addressed to subagent sessions.
    pub(super) fn map_event_routed(&mut self, event: ServerEvent) -> Vec<RoutedUpdate> {
        match super::super::commands::unwrap_turn_event(event) {
            ServerEvent::SwarmStatus { members } => {
                if !self.client.subagents {
                    return Vec::new();
                }
                self.activity
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .subagent_updates(&self.session_id, &members)
            }
            event => self
                .map_event(event)
                .into_iter()
                .map(RoutedUpdate::root)
                .collect(),
        }
    }
}

impl SessionActivity {
    /// Next compaction sequence number for this session, shared across
    /// prompt and idle mappers so ids never repeat.
    pub(super) fn next_compaction_sequence(&mut self) -> u64 {
        self.compaction_count += 1;
        self.compaction_count
    }
    /// Diff a swarm snapshot against the announced roster and produce the
    /// `subagent_update`s that announce new children and patch changed ones.
    ///
    /// Only the subtree this session spawned is exposed (members whose
    /// `report_back_to_session_id` chain reaches `root`), matching the TUI's
    /// inline swarm scoping. Parents are always announced before their
    /// children, and nested children are announced on their parent's session.
    pub(super) fn subagent_updates(
        &mut self,
        root: &str,
        members: &[SwarmMemberStatus],
    ) -> Vec<RoutedUpdate> {
        let mut children_by_parent: HashMap<&str, Vec<&SwarmMemberStatus>> = HashMap::new();
        for member in members {
            if let Some(parent) = member.report_back_to_session_id.as_deref()
                && parent != member.session_id
            {
                children_by_parent.entry(parent).or_default().push(member);
            }
        }

        let mut updates = Vec::new();
        let mut visited: HashSet<&str> = HashSet::from([root]);
        let mut queue = std::collections::VecDeque::from([root]);
        while let Some(parent) = queue.pop_front() {
            let Some(children) = children_by_parent.get(parent) else {
                continue;
            };
            for member in children {
                if !visited.insert(member.session_id.as_str()) {
                    continue;
                }
                queue.push_back(member.session_id.as_str());
                if let Some(update) = self.observe_member(root, parent, member) {
                    updates.push(update);
                }
            }
        }
        updates
    }

    fn observe_member(
        &mut self,
        root: &str,
        parent: &str,
        member: &SwarmMemberStatus,
    ) -> Option<RoutedUpdate> {
        let (title, description) = subagent_labels(member);
        let state = subagent_state(&member.status);
        let mut update = serde_json::Map::new();
        update.insert("sessionUpdate".into(), json!("subagent_update"));
        update.insert("sessionId".into(), json!(member.session_id));

        let outer = match self.subagents.get_mut(&member.session_id) {
            None => {
                if let Some(title) = &title {
                    update.insert("title".into(), json!(title));
                }
                if let Some(description) = &description {
                    update.insert("description".into(), json!(description));
                }
                update.insert("state".into(), state.clone());
                self.subagents.insert(
                    member.session_id.clone(),
                    AnnouncedSubagent {
                        parent: parent.to_string(),
                        title,
                        description,
                        state,
                    },
                );
                parent.to_string()
            }
            Some(known) => {
                // Patch semantics: omitted fields are unchanged, `null` clears.
                if known.title != title {
                    update.insert("title".into(), json!(title));
                    known.title = title;
                }
                if known.description != description {
                    update.insert("description".into(), json!(description));
                    known.description = description;
                }
                if known.state != state {
                    update.insert("state".into(), state.clone());
                    known.state = state;
                }
                if update.len() == 2 {
                    return None;
                }
                known.parent.clone()
            }
        };
        Some(RoutedUpdate {
            session_id: (outer != root).then_some(outer),
            update: Value::Object(update),
        })
    }
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Roster label and role: the friendly name titles the child and the task
/// label describes it. Without a name, the task label becomes the title.
fn subagent_labels(member: &SwarmMemberStatus) -> (Option<String>, Option<String>) {
    let name = non_empty(member.friendly_name.as_deref());
    let task = non_empty(member.task_label.as_deref());
    match (name, task) {
        (Some(name), task) => (Some(name), task),
        (None, Some(task)) => (Some(task), None),
        (None, None) => (Some(member.session_id.chars().take(8).collect()), None),
    }
}

/// Map a jcode swarm lifecycle status onto the ACP v1 subagent work state.
fn subagent_state(status: &str) -> Value {
    match status {
        "spawned" | "running" | "streaming" | "thinking" | "waiting_network" => {
            json!({ "state": "running" })
        }
        "blocked" => json!({ "state": "requires_action" }),
        "ready" => json!({ "state": "idle" }),
        "completed" | "done" => json!({ "state": "idle", "stopReason": "end_turn" }),
        "stopped" => json!({ "state": "idle", "stopReason": "cancelled" }),
        "failed" | "crashed" => json!({ "state": "idle", "stopReason": "error" }),
        _ => json!({ "state": "unknown" }),
    }
}

/// Map a daemon todo card snapshot onto an ACP `plan` update. Cancelled todos
/// are dropped, as the TUI hides them, and other statuses fall back to pending.
pub(super) fn plan_update(payload: &str) -> Option<Value> {
    let payload: Value = serde_json::from_str(payload).ok()?;
    let todos = payload.get("todos")?.as_array()?;
    let entries: Vec<Value> = todos
        .iter()
        .filter_map(|todo| {
            let content = todo.get("content")?.as_str()?.trim();
            let status = todo
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let status = match status {
                "cancelled" => return None,
                "in_progress" | "completed" => status,
                _ => "pending",
            };
            let priority = todo
                .get("priority")
                .and_then(Value::as_str)
                .filter(|p| matches!(*p, "high" | "medium" | "low"))
                .unwrap_or("medium");
            (!content.is_empty()).then(|| {
                json!({
                    "content": content,
                    "priority": priority,
                    "status": status,
                })
            })
        })
        .collect();
    Some(json!({
        "sessionUpdate": "plan",
        "entries": entries,
    }))
}
