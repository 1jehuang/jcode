//! Purpose: Construct fresh fork and summary-only handoff children with explicit configuration inheritance.
//! Invariants: Children retain restrictive planning policy but never inherit parent runtime ownership or provider conversation identities.
//! Outbound module/file tree:
//! crates/jcode-base/src/session/clone_policy.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session/agent_models.rs
//! ├── crates/jcode-base/src/session/clone_policy_tests.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/session/clone_policy.rs
//! ├── crates/jcode-app-core/src/ambient/runner_delivery.rs
//! └── crates/jcode-app-core/src/server/session_transfer_snapshot.rs

use super::{Session, SessionStatus, StoredCompactionState};
use std::sync::Arc;

impl Session {
    /// Clone the transcript and configuration into a fresh, closed child.
    /// Stored message IDs remain stable. Provider conversation/usage identities,
    /// failover-home history, bookmarks and replay bookkeeping start fresh.
    pub fn clone_for_fork(&self) -> Self {
        let mut child = self.create_handoff_child(self.compaction.clone());
        child.replace_messages(self.messages.clone());
        child.append_fork_notice(&self.id, self.display_name());
        child
    }

    /// Create a child whose history is represented only by the supplied summary.
    /// No source messages or source-owned background task state are copied here.
    pub fn create_handoff_child(&self, compaction: Option<Arc<StoredCompactionState>>) -> Self {
        let mut child = Self::create(Some(self.id.clone()), None);
        self.inherit_child_configuration(&mut child);
        child.compaction = compaction;
        child.status = SessionStatus::Closed;
        child
    }

    fn inherit_child_configuration(&self, child: &mut Self) {
        child.system_prompt = self.system_prompt.clone();
        child.agent_profile = self.agent_profile.clone();
        child.working_dir = self.working_dir.clone();
        child.model = self.model.clone();
        child.provider_key = self.provider_key.clone();
        child.route_api_method = self.route_api_method.clone();
        child.reasoning_effort = self.reasoning_effort.clone();
        // Provider-native encrypted replay blocks are bound to their account.
        // The preferred pre-failover home belongs to the parent's history.
        child.account_pins = self.account_pins.clone();
        child.account_failover = self.account_failover;
        child.context_cap = self.context_cap;
        child.planning_mode = self.planning_mode;
        child.subagent_model = self.subagent_model.clone();
        child.agent_model_overrides = self.current_agent_model_overrides();
        child.improve_mode = self.improve_mode;
        child.autoreview_enabled = self.autoreview_enabled;
        child.autojudge_enabled = self.autojudge_enabled;
        child.is_canary = self.is_canary;
        child.testing_build = self.testing_build.clone();
        child.is_debug |= self.is_debug;
    }
}

#[cfg(test)]
#[path = "clone_policy_tests.rs"]
mod tests;
