//! Session policy ownership and restrictive SDK composition.
//! Inbound: Agent lifecycle registration, Registry admissions and SDK projection.
//! Outbound: in-memory owner state and SDK disconnect cleanup only.
use super::super::*;

#[derive(Clone, Debug, Default)]
pub(in crate::tool) struct SessionToolPolicy {
    pub(in crate::tool) allowed_tools: Option<HashSet<String>>,
    pub(in crate::tool) disabled_tools: HashSet<String>,
    owner: Option<u64>,
    pub(in crate::tool) additional_allowlists: Vec<HashSet<String>>,
    pub(in crate::tool) revision: u64,
}

static POLICIES: LazyLock<StdRwLock<HashMap<String, SessionToolPolicy>>> =
    LazyLock::new(|| StdRwLock::new(HashMap::new()));
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

/// Ownership token prevents a stale Agent from removing its successor policy.
pub(crate) struct SessionToolPolicyRegistration {
    session_id: String,
    owner: u64,
}

impl Drop for SessionToolPolicyRegistration {
    fn drop(&mut self) {
        let mut policies = POLICIES.write().unwrap_or_else(|e| e.into_inner());
        if policies
            .get(&self.session_id)
            .is_some_and(|p| p.owner == Some(self.owner))
        {
            // Preserve restrictive state after the live owner leaves. Reconnect
            // must explicitly register its persisted constraints before dispatch.
            if let Some(policy) = policies.get_mut(&self.session_id) {
                policy.owner = None;
                policy.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

pub(crate) fn register_session_tool_policy(
    session_id: &str,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
) -> SessionToolPolicyRegistration {
    let owner = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
    POLICIES.write().unwrap_or_else(|e| e.into_inner()).insert(
        session_id.into(),
        SessionToolPolicy {
            allowed_tools,
            disabled_tools,
            owner: Some(owner),
            additional_allowlists: Vec::new(),
            revision: NEXT_REVISION.fetch_add(1, Ordering::Relaxed),
        },
    );
    SessionToolPolicyRegistration {
        session_id: session_id.into(),
        owner,
    }
}

#[cfg(test)]
pub(crate) fn set_session_tool_policy(
    session_id: &str,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
) {
    POLICIES.write().unwrap_or_else(|e| e.into_inner()).insert(
        session_id.into(),
        SessionToolPolicy {
            allowed_tools,
            disabled_tools,
            owner: None,
            additional_allowlists: Vec::new(),
            revision: NEXT_REVISION.fetch_add(1, Ordering::Relaxed),
        },
    );
}

#[cfg(test)]
pub(crate) fn clear_session_tool_policy(session_id: &str) {
    POLICIES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
}

pub(in crate::tool) fn session_tool_policy(session_id: &str) -> Option<SessionToolPolicy> {
    let mut policy = POLICIES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned();
    if let Some(config) = sdk::config(session_id) {
        let policy = policy.get_or_insert_with(SessionToolPolicy::default);
        if let Some(enabled) = config.enabled {
            policy
                .additional_allowlists
                .push(enabled.into_iter().collect());
        }
        policy.disabled_tools.extend(config.disabled);
        // Custom callbacks do not add authority to the base allowlist.
    }
    policy
}

#[cfg(test)]
pub(crate) fn session_tool_policy_allows_tool_for_test(
    session_id: &str,
    tool_name: &str,
) -> Option<bool> {
    session_tool_policy(session_id).map(|policy| {
        policy
            .allowed_tools
            .as_ref()
            .is_none_or(|list| tool_name_is_allowed(list, tool_name))
            && policy
                .additional_allowlists
                .iter()
                .all(|list| tool_name_is_allowed(list, tool_name))
            && !tool_name_is_disabled(&policy.disabled_tools, tool_name)
    })
}
