//! Purpose: Exercise planning, stale owners, native-provider rejection and grant ceilings through the production Registry.
//! Invariants: Tests use temporary roots and unique session ids and restore normal mode.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/tests.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/effect_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/guard_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/management_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/write.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: tokio [test]
use super::*;
#[path = "effect_tests.rs"]
mod effect_tests;
#[path = "guard_tests.rs"]
mod guard_tests;
#[path = "management_tests.rs"]
mod management_tests;
use crate::tool::{Registry, ToolContext, ToolExecutionMode, write::WriteTool};
use std::collections::HashSet;
use std::sync::Arc;

fn context(session: &str, root: &std::path::Path) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: "policy".into(),
        tool_call_id: format!("policy-{session}"),
        working_dir: Some(root.into()),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::Direct,
    }
}

#[tokio::test]
async fn planning_denies_write_before_parent_creation_and_preserves_normal() {
    // Hook env vars set by sibling tests are process-global; serialize Registry runs.
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir().unwrap();
    let registry = Registry::empty();
    registry
        .register("write".into(), Arc::new(WriteTool::new()))
        .await;
    let session = "policy-entry-write";
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    let args =
        serde_json::json!({"file_path":"missing/target", "content":"blocked", "intent":"test"});
    let error = registry
        .execute("write", args.clone(), context(session, root.path()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("planning_policy_denied"));
    assert!(!root.path().join("missing").exists());
    set_session_execution_mode(session, SessionExecutionMode::Normal);
    registry
        .execute("write", args, context(session, root.path()))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("missing/target")).unwrap(),
        "blocked"
    );
}

#[test]
fn planning_allows_only_claude_codes_own_plan_file() {
    use super::execution_guard::planning_action_allowed;
    let plans = dirs::home_dir().unwrap().join(".claude/plans");
    let at = |path: std::path::PathBuf| serde_json::json!({"file_path": path, "content": "plan"});
    assert!(planning_action_allowed(
        "write",
        &at(plans.join("p.md")),
        false
    ));
    assert!(planning_action_allowed(
        "edit",
        &at(plans.join("p.md")),
        false
    ));
    assert!(!planning_action_allowed(
        "write",
        &at(plans.join("p.md")),
        true
    ));
    assert!(!planning_action_allowed(
        "bash",
        &at(plans.join("p.md")),
        false
    ));
    assert!(!planning_action_allowed(
        "write",
        &at(plans.join("p.txt")),
        false
    ));
    assert!(!planning_action_allowed(
        "write",
        &at(plans.join("sub/p.md")),
        false
    ));
    assert!(!planning_action_allowed(
        "write",
        &at(plans.join("../p.md")),
        false
    ));
    assert!(!planning_action_allowed(
        "write",
        &serde_json::json!({"file_path": "plans/p.md"}),
        false
    ));
    assert!(!planning_action_allowed(
        "write",
        &serde_json::json!({"file_path": "/tmp/plans/p.md"}),
        false
    ));
}

#[test]
fn stale_agent_drop_cannot_remove_successor_restrictions_or_planning() {
    let session = "policy-stale-agent";
    let old = crate::tool::register_session_tool_policy(session, None, HashSet::new());
    let current = crate::tool::register_session_tool_policy(
        session,
        Some(HashSet::from(["read".into()])),
        HashSet::from(["write".into()]),
    );
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    drop(old);
    assert_eq!(
        crate::tool::session_tool_policy_allows_tool_for_test(session, "write"),
        Some(false)
    );
    drop(current);
    assert_eq!(
        session_execution_mode(session).mode,
        SessionExecutionMode::Planning
    );
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[test]
fn native_provider_rejects_restrictions_but_preserves_unconfigured_mode() {
    let session = "policy-native-owner";
    assert!(ensure_provider_execution_supported(session, true, false).is_ok());
    let owner = crate::tool::register_session_tool_policy(session, None, HashSet::new());
    assert!(ensure_provider_execution_supported(session, true, false).is_ok());
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    assert!(ensure_provider_execution_supported(session, true, false).is_err());
    assert!(ensure_provider_execution_supported(session, false, false).is_ok());
    // A provider that gates its own tools in planning (Claude Code) may run.
    assert!(ensure_provider_execution_supported(session, true, true).is_ok());
    drop(owner);
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[tokio::test]
async fn child_grant_can_only_attenuate_and_registry_enforces_the_ceiling() {
    // Hook env vars set by sibling tests are process-global; serialize Registry runs.
    let _lock = crate::storage::lock_test_env();
    let parent = PolicyGrant::new(
        Some(HashSet::from(["read".into(), "write".into()])),
        HashSet::new(),
    );
    let child = parent.attenuate(&PolicyGrant::new(
        Some(HashSet::from(["read".into(), "shell".into()])),
        HashSet::from(["read".into()]),
    ));
    assert!(!child.allows("read"));
    assert!(!child.allows("write"));
    assert!(!child.allows("shell"));

    let mcp_parent = PolicyGrant::new(Some(HashSet::from(["mcp".into()])), HashSet::new());
    let mcp_child = PolicyGrant::new(
        Some(HashSet::from(["mcp__files__read".into()])),
        HashSet::new(),
    );
    let mcp_effective = mcp_parent.attenuate(&mcp_child);
    assert!(mcp_effective.allows("mcp__files__read"));

    let session = "policy-immutable-grant";
    let registration =
        register_session_tool_policy_with_grant(session, None, HashSet::new(), Some(parent));
    assert_eq!(
        session_tool_policy_allows_tool_for_test(session, "read"),
        Some(true)
    );
    assert_eq!(
        session_tool_policy_allows_tool_for_test(session, "shell"),
        Some(false)
    );
    assert!(ensure_provider_execution_supported(session, true, false).is_err());
    let successor = register_session_tool_policy(session, None, HashSet::new());
    drop(registration);
    let root = tempfile::tempdir().unwrap();
    let registry = Registry::empty();
    registry
        .register("write".into(), Arc::new(WriteTool::new()))
        .await;
    // A successor may request fewer tools but cannot remove the grant ceiling.
    let narrowed =
        register_session_tool_policy_with_grant(session, None, HashSet::new(), Some(child));
    drop(successor);
    let error = registry
        .execute(
            "write",
            serde_json::json!({"file_path":"missing/target","content":"blocked"}),
            context(session, root.path()),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("immutable grant ceiling"),
        "{error:#}"
    );
    assert!(!root.path().join("missing").exists());
    drop(narrowed);
    clear_session_tool_policy(session);
}
