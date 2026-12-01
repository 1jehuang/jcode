//! Persisted planning mode and pre-provider enforcement for Agent entry points.
//! Inbound: authenticated commands and turn execution. Outbound: Session metadata and Registry policy.
use super::*;
use crate::tool::policy::{self, SessionExecutionMode};

impl Agent {
    pub fn set_planning_mode(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            anyhow::ensure!(
                !self.provider.handles_tools_internally() || self.provider.enforces_planning_mode(),
                "unsupported_policy_enforcement: provider-owned tools cannot enforce planning mode"
            );
        }
        let outcome = self.session.set_planning_mode_persisted(enabled)?;
        if let Some(warning) = outcome.maintenance_warning() {
            crate::logging::warn(warning);
        }
        self.restore_execution_policy();
        Ok(())
    }

    pub(super) fn restore_execution_policy(&self) {
        policy::set_session_execution_mode(
            &self.session.id,
            if self.session.planning_mode {
                SessionExecutionMode::Planning
            } else {
                SessionExecutionMode::Normal
            },
        );
    }

    pub(super) fn ensure_execution_policy_supported(&self) -> Result<()> {
        self.restore_execution_policy();
        policy::ensure_provider_execution_supported(
            &self.session.id,
            self.provider.handles_tools_internally(),
            self.provider.enforces_planning_mode(),
        )
    }

    /// Planning and client approval for tools the provider runs itself.
    pub(super) fn tool_approval_binding(&self) -> jcode_provider_core::ToolApprovalBinding {
        jcode_provider_core::ToolApprovalBinding {
            planning: self.session.planning_mode,
            approver: crate::tool::client_approval::approver(
                &self.session.id,
                self.stdin_request_tx.clone(),
            ),
        }
    }
}
