//! Permission-Tiered Agent Modes — DeepSeek-TUI inspired safety layering
//!
//! Three interaction modes with escalating autonomy:
//! - Plan: read-only exploration (no file writes, no commands)
//! - Agent: assisted mode (key ops require user approval)
//! - YOLO: full autonomy (trusted, isolated workspace)
//!
//! DeepSeek-TUI insight: 'make the AI's capabilities explicit so users
//! can safely escalate trust as the task progresses.'

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AgentMode {
    Plan,
    Agent,
    Yolo,
}

/// Operations that require approval in Agent mode
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProtectedOperation {
    FileWrite,
    FileDelete,
    ShellCommand,
    GitPush,
    NetworkRequest,
    DatabaseWrite,
    SystemModify,
}

/// Permission gate for agent operations
pub struct PermissionGate {
    mode: AgentMode,
    /// YOLO bypass: if the workspace is trusted, auto-approve
    trusted_workspaces: Vec<String>,
}

impl PermissionGate {
    pub fn new(mode: AgentMode) -> Self {
        Self {
            mode,
            trusted_workspaces: Vec::new(),
        }
    }

    /// Check if an operation is allowed in the current mode
    pub fn check(&self, op: ProtectedOperation, workspace: &str) -> PermissionResult {
        match self.mode {
            AgentMode::Plan => {
                // Plan mode: read-only
                match op {
                    ProtectedOperation::FileWrite
                    | ProtectedOperation::FileDelete
                    | ProtectedOperation::ShellCommand
                    | ProtectedOperation::GitPush
                    | ProtectedOperation::DatabaseWrite
                    | ProtectedOperation::SystemModify => {
                        PermissionResult::Blocked {
                            reason: format!("{:?} not allowed in Plan mode", op),
                            suggestion: "Switch to Agent or YOLO mode to perform this operation".into(),
                        }
                    }
                    ProtectedOperation::NetworkRequest => {
                        PermissionResult::Allowed // read-only network requests OK
                    }
                }
            }
            AgentMode::Agent => {
                match op {
                    ProtectedOperation::FileWrite
                    | ProtectedOperation::FileDelete
                    | ProtectedOperation::ShellCommand
                    | ProtectedOperation::GitPush => {
                        PermissionResult::RequiresApproval {
                            operation: op,
                            reason: format!("{:?} requires user approval in Agent mode", op),
                        }
                    }
                    ProtectedOperation::DatabaseWrite
                    | ProtectedOperation::SystemModify => {
                        PermissionResult::Blocked {
                            reason: format!("{:?} not allowed in Agent mode — use YOLO", op),
                            suggestion: "Switch to YOLO mode or run in trusted workspace".into(),
                        }
                    }
                    ProtectedOperation::NetworkRequest => {
                        PermissionResult::Allowed
                    }
                }
            }
            AgentMode::Yolo => {
                if self.trusted_workspaces.iter().any(|w| workspace.contains(w)) {
                    PermissionResult::Allowed // Auto-approved in trusted workspace
                } else {
                    PermissionResult::Allowed // YOLO allows everything
                }
            }
        }
    }

    /// Switch agent mode
    pub fn switch_mode(&mut self, mode: AgentMode) {
        self.mode = mode;
    }

    /// Add a trusted workspace for YOLO auto-approval
    pub fn add_trusted_workspace(&mut self, workspace: &str) {
        self.trusted_workspaces.push(workspace.to_string());
    }

    /// Get current mode
    pub fn current_mode(&self) -> AgentMode {
        self.mode
    }

    /// Generate a permission summary for display
    pub fn summary(&self) -> String {
        match self.mode {
            AgentMode::Plan => "Plan: Read-only — explore and analyze".into(),
            AgentMode::Agent => "Agent: Assisted — key ops require approval".into(),
            AgentMode::Yolo => "YOLO: Full autonomy — all operations auto-approved".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PermissionResult {
    Allowed,
    RequiresApproval { operation: ProtectedOperation, reason: String },
    Blocked { reason: String, suggestion: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plan_mode_blocks_writes() {
        let gate = PermissionGate::new(AgentMode::Plan);
        let result = gate.check(ProtectedOperation::FileWrite, "/tmp/test");
        assert!(matches!(result, PermissionResult::Blocked { .. }));
    }

    #[test]
    fn test_agent_mode_requires_approval() {
        let gate = PermissionGate::new(AgentMode::Agent);
        let result = gate.check(ProtectedOperation::GitPush, "/tmp/test");
        assert!(matches!(result, PermissionResult::RequiresApproval { .. }));
    }

    #[test]
    fn test_yolo_in_trusted_workspace() {
        let mut gate = PermissionGate::new(AgentMode::Yolo);
        gate.add_trusted_workspace("/home/dev/project");
        let result = gate.check(ProtectedOperation::FileDelete, "/home/dev/project/src/lib.rs");
        assert!(matches!(result, PermissionResult::Allowed));
    }
}
