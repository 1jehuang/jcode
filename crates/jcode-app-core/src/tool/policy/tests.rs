//! Entry-to-effect policy checks through the production Registry.
use super::*;
#[path = "effect_tests.rs"]
mod effect_tests;
#[path = "management_tests.rs"]
mod management_tests;
use crate::tool::{ToolExecutionMode, write::WriteTool};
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
    assert!(ensure_provider_execution_supported(session, true).is_ok());
    let owner = crate::tool::register_session_tool_policy(session, None, HashSet::new());
    assert!(ensure_provider_execution_supported(session, true).is_ok());
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    assert!(ensure_provider_execution_supported(session, true).is_err());
    assert!(ensure_provider_execution_supported(session, false).is_ok());
    drop(owner);
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}
