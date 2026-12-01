//! Purpose: Prove planning admits only typed MCP inspection through the management adapter.
//! Invariants: Counted fixture records dispatches; tests restore normal mode.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/management_tests.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/management.rs
//! ├── crates/jcode-app-core/src/tool/policy/tests.rs
//! ├── external: async_trait [test]
//! ├── external: std [test]
//! └── external: tokio [test]
use super::*;
use crate::tool::policy::McpManagementAction;

struct Counted(std::sync::atomic::AtomicUsize);
#[async_trait::async_trait]
impl crate::tool::Tool for Counted {
    fn name(&self) -> &str {
        "mcp"
    }
    fn description(&self) -> &str {
        "counted management fixture"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        _: ToolContext,
    ) -> anyhow::Result<crate::tool::ToolOutput> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(crate::tool::ToolOutput::new(input.to_string()))
    }
}
#[tokio::test]
async fn typed_management_inspects_but_denies_connection_effects_in_planning() {
    // Hook env vars set by sibling tests are process-global; serialize Registry runs.
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir().unwrap();
    let registry = Registry::empty();
    let counted = Arc::new(Counted(std::sync::atomic::AtomicUsize::new(0)));
    registry.register("mcp".into(), counted.clone()).await;
    let session = "policy-typed-management";
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    for action in [
        McpManagementAction::Connect("fixture".into()),
        McpManagementAction::Disconnect("fixture".into()),
    ] {
        assert!(
            registry
                .execute_mcp_management(action, context(session, root.path()))
                .await
                .is_err()
        );
    }
    assert_eq!(counted.0.load(std::sync::atomic::Ordering::Relaxed), 0);
    let output = registry
        .execute_mcp_management(McpManagementAction::Inspect, context(session, root.path()))
        .await
        .unwrap();
    assert!(output.output.contains("inspect"));
    assert_eq!(counted.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}
