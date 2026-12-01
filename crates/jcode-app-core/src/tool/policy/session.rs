//! Purpose: Own Agent-registered session tool ceilings, immutable grants and restrictive SDK overlay composition.
//! Invariants: Denies compose by union, grants only attenuate, stale owners cannot clear successors, and deferred MCP identities face every ceiling including the grant.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/session.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/name_policy.rs
//! ├── crates/jcode-app-core/src/tool/sdk.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/session.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store_tests.rs
//! └── crates/jcode-app-core/src/tool/policy/mod.rs
use super::super::*;

/// Immutable in-memory tool ceiling. This is not a persisted approval or sandbox.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PolicyGrant {
    allowed_tools: Option<HashSet<String>>,
    denied_tools: HashSet<String>,
}

impl PolicyGrant {
    pub(crate) fn new(
        allowed_tools: Option<HashSet<String>>,
        denied_tools: HashSet<String>,
    ) -> Self {
        Self {
            allowed_tools,
            denied_tools,
        }
    }

    pub(crate) fn attenuate(&self, requested: &PolicyGrant) -> PolicyGrant {
        let allowed_tools = match (&self.allowed_tools, &requested.allowed_tools) {
            (Some(parent), Some(child)) => Some(
                parent
                    .union(child)
                    .filter(|name| {
                        tool_name_is_allowed(parent, name) && tool_name_is_allowed(child, name)
                    })
                    .cloned()
                    .collect(),
            ),
            (Some(parent), None) => Some(parent.clone()),
            (None, Some(child)) => Some(child.clone()),
            (None, None) => None,
        };
        let mut denied_tools = self.denied_tools.clone();
        denied_tools.extend(requested.denied_tools.iter().cloned());
        PolicyGrant {
            allowed_tools,
            denied_tools,
        }
    }

    pub(super) fn allows(&self, name: &str) -> bool {
        self.allowed_tools
            .as_ref()
            .is_none_or(|allowed| tool_name_is_allowed(allowed, name))
            && !tool_name_is_disabled(&self.denied_tools, name)
    }

    pub(super) fn is_restrictive(&self) -> bool {
        self.allowed_tools.is_some() || !self.denied_tools.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub(in crate::tool) struct SessionToolPolicy {
    pub(in crate::tool) allowed_tools: Option<HashSet<String>>,
    pub(in crate::tool) disabled_tools: HashSet<String>,
    owner: Option<u64>,
    pub(in crate::tool) additional_allowlists: Vec<HashSet<String>>,
    pub(in crate::tool) revision: u64,
    pub(in crate::tool) grant: Option<PolicyGrant>,
}

impl SessionToolPolicy {
    /// Deferred MCP dispatch through a fixed surface. An allow on the surface
    /// or on any identity admits; a deny on any identity wins. Every ceiling,
    /// including the immutable grant, applies to the underlying identity.
    pub(in crate::tool) fn admits_mcp_identities<'a>(
        &self,
        names: impl Iterator<Item = &'a str> + Clone,
        surface: &str,
    ) -> bool {
        let allows = |list: &HashSet<String>| {
            list.contains(surface) || names.clone().any(|name| tool_name_is_allowed(list, name))
        };
        let denies =
            |list: &HashSet<String>| names.clone().any(|name| tool_name_is_disabled(list, name));
        self.allowed_tools.as_ref().is_none_or(allows)
            && self.additional_allowlists.iter().all(allows)
            && !denies(&self.disabled_tools)
            && self.grant.as_ref().is_none_or(|grant| {
                grant.allowed_tools.as_ref().is_none_or(allows) && !denies(&grant.denied_tools)
            })
    }

    /// Unified `mcp` actions. The management surface requires an exact `mcp`
    /// entry, so a per-server allow cannot grant connect/disconnect authority.
    pub(in crate::tool) fn admit_mcp_surface(&self, surface: &str) -> anyhow::Result<()> {
        let allows = |list: &HashSet<String>| {
            if surface == "mcp" {
                list.contains("mcp")
            } else {
                tool_name_is_allowed(list, surface)
            }
        };
        let grant = self.grant.as_ref();
        anyhow::ensure!(
            self.allowed_tools.as_ref().is_none_or(allows)
                && self.additional_allowlists.iter().all(allows)
                && grant.is_none_or(|grant| grant.allowed_tools.as_ref().is_none_or(allows)),
            "MCP action '{}' is not allowed",
            surface
        );
        anyhow::ensure!(
            !tool_name_is_disabled(&self.disabled_tools, surface)
                && grant.is_none_or(|grant| !tool_name_is_disabled(&grant.denied_tools, surface)),
            "MCP action '{}' is disabled",
            surface
        );
        Ok(())
    }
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
    register_session_tool_policy_with_grant(session_id, allowed_tools, disabled_tools, None)
}

pub(crate) fn register_session_tool_policy_with_grant(
    session_id: &str,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
    grant: Option<PolicyGrant>,
) -> SessionToolPolicyRegistration {
    let owner = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
    let mut policies = POLICIES.write().unwrap_or_else(|e| e.into_inner());
    let grant = match (
        policies.get(session_id).and_then(|p| p.grant.as_ref()),
        grant,
    ) {
        (Some(parent), Some(requested)) => Some(parent.attenuate(&requested)),
        (Some(parent), None) => Some(parent.clone()),
        (None, requested) => requested,
    };
    policies.insert(
        session_id.into(),
        SessionToolPolicy {
            allowed_tools,
            disabled_tools,
            owner: Some(owner),
            additional_allowlists: Vec::new(),
            revision: NEXT_REVISION.fetch_add(1, Ordering::Relaxed),
            grant,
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
            grant: None,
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
            // The owner's own callbacks pass its overlay, matching
            // Agent::validate_tool_allowed; base allowlist and grant still apply.
            let custom = config.custom.iter().map(|tool| tool.name.clone());
            policy
                .additional_allowlists
                .push(enabled.into_iter().chain(custom).collect());
        }
        policy.disabled_tools.extend(config.disabled);
    }
    policy
}

#[cfg(test)]
pub(crate) fn session_tool_policy_revision_for_test(session_id: &str) -> Option<u64> {
    POLICIES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .map(|policy| policy.revision)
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
            && policy
                .grant
                .as_ref()
                .is_none_or(|grant| grant.allows(tool_name))
    })
}
