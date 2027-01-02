use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct RemoteStartupSessionSnapshot {
    pub(super) id: String,
    #[serde(default)]
    pub(super) created_from_phone: bool,
    #[serde(default)]
    pub(super) parent_id: Option<String>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) custom_title: Option<String>,
    #[serde(default)]
    pub(super) system_prompt: Option<String>,
    #[serde(default)]
    pub(super) tool_allowlist: Option<Vec<String>>,
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
    #[serde(default, deserialize_with = "parallel_messages::deserialize")]
    pub(super) messages: Vec<StoredMessage>,
    #[serde(default)]
    pub(super) omitted_response_after: BTreeSet<String>,
    #[serde(default)]
    pub(super) compaction: Option<std::sync::Arc<StoredCompactionState>>,
    #[serde(default)]
    pub(super) provider_session_id: Option<String>,
    #[serde(default)]
    pub(super) provider_key: Option<String>,
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) route_api_method: Option<String>,
    #[serde(default)]
    pub(super) allow_account_failover: bool,
    #[serde(default)]
    pub(super) allow_model_fallback: bool,
    #[serde(default)]
    pub(super) reasoning_effort: Option<String>,
    #[serde(default)]
    pub(super) context_cap: Option<usize>,
    #[serde(default)]
    pub(super) subagent_model: Option<String>,
    #[serde(default)]
    pub(super) agent_model_overrides: AgentModelOverrides,
    #[serde(default)]
    pub(super) improve_mode: Option<SessionImproveMode>,
    #[serde(default)]
    pub(super) autoreview_enabled: Option<bool>,
    #[serde(default)]
    pub(super) autojudge_enabled: Option<bool>,
    #[serde(default)]
    pub(super) is_canary: bool,
    #[serde(default)]
    pub(super) testing_build: Option<String>,
    #[serde(default)]
    pub(super) runtime: Option<String>,
    #[serde(default)]
    pub(super) working_dir: Option<String>,
    #[serde(default)]
    pub(super) original_working_dir: Option<String>,
    #[serde(default)]
    pub(super) short_name: Option<String>,
    #[serde(default)]
    pub(super) status: SessionStatus,
    #[serde(default)]
    pub(super) last_pid: Option<u32>,
    #[serde(default)]
    pub(super) last_active_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub(super) is_debug: bool,
    #[serde(default)]
    pub(super) saved: bool,
    #[serde(default)]
    pub(super) save_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) client_instance_id: Option<String>,
}

impl Session {
    pub(super) fn session_from_remote_startup_snapshot(
        snapshot: RemoteStartupSessionSnapshot,
    ) -> Self {
        let mut session = Self::create_with_id(snapshot.id, snapshot.parent_id, snapshot.title);
        session.created_from_phone = snapshot.created_from_phone;
        session.custom_title = snapshot.custom_title;
        session.system_prompt = snapshot.system_prompt;
        session.tool_allowlist = snapshot.tool_allowlist;
        session.omitted_response_after = snapshot.omitted_response_after;
        session.created_at = snapshot.created_at;
        session.updated_at = snapshot.updated_at;
        session.messages = snapshot.messages;
        session.compaction = snapshot.compaction;
        session.provider_session_id = snapshot.provider_session_id;
        session.provider_key = snapshot.provider_key;
        session.model = snapshot.model;
        session.route_api_method = snapshot.route_api_method;
        session.allow_account_failover = snapshot.allow_account_failover;
        session.allow_model_fallback = snapshot.allow_model_fallback;
        session.reasoning_effort = snapshot.reasoning_effort;
        session.context_cap = snapshot.context_cap;
        session.subagent_model = snapshot.subagent_model;
        session.agent_model_overrides = snapshot.agent_model_overrides;
        session.improve_mode = snapshot.improve_mode;
        session.autoreview_enabled = snapshot.autoreview_enabled;
        session.autojudge_enabled = snapshot.autojudge_enabled;
        session.is_canary = snapshot.is_canary;
        session.testing_build = snapshot.testing_build;
        session.runtime = snapshot.runtime;
        session.working_dir = snapshot.working_dir;
        session.original_working_dir = snapshot.original_working_dir;
        session.short_name = snapshot.short_name;
        session.status = snapshot.status;
        session.last_pid = snapshot.last_pid;
        session.last_active_at = snapshot.last_active_at;
        session.is_debug = snapshot.is_debug;
        session.saved = snapshot.saved;
        session.save_label = snapshot.save_label;
        session.client_instance_id = snapshot.client_instance_id;
        session.replay_events.clear();
        session.env_snapshots.clear();
        session.memory_injections.clear();
        session.mark_memory_profile_dirty();
        session.reset_persist_state(true);
        session.reset_provider_messages_cache();
        session
    }
}
