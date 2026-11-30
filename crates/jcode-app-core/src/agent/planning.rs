//! Persisted planning mode and pre-provider enforcement for Agent entry points.
//! Inbound: authenticated commands and turn execution. Outbound: Session metadata and Registry policy.
use super::*;
use crate::tool::policy::{self, SessionExecutionMode};

impl Agent {
    pub fn set_planning_mode(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            anyhow::ensure!(
                !self.provider.handles_tools_internally(),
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
        )
    }
}
