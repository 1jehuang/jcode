//! Purpose: Prove real hook transforms, awaited revocation, SDK ceilings and batch children re-enter final admission.
//! Invariants: Tests hold the storage env lock, restore environment variables and use temporary roots.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/effect_tests.rs
//! ├── crates/jcode-app-core/src/tool/batch.rs
//! ├── crates/jcode-app-core/src/tool/memory.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/tests.rs
//! ├── crates/jcode-app-core/src/tool/sdk.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── crates/jcode-protocol/src/wire.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: tokio [test]
use super::*;
use crate::tool::{batch::BatchTool, sdk};

pub(super) struct HookEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl HookEnv {
    pub(super) fn install(values: &[(&'static str, &std::path::Path)]) -> Self {
        let old = values
            .iter()
            .map(|(key, value)| {
                let old = std::env::var_os(key);
                crate::env::set_var(key, value);
                (*key, old)
            })
            .collect();
        crate::config::invalidate_config_cache();
        Self(old)
    }
}
impl Drop for HookEnv {
    fn drop(&mut self) {
        for (key, old) in &self.0 {
            match old {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        crate::config::invalidate_config_cache();
    }
}

#[cfg(unix)]
fn script(root: &std::path::Path, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join("hook.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(unix)]
#[tokio::test]
async fn transformed_inspection_cannot_become_memory_mutation() {
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir().unwrap();
    let hook = script(
        root.path(),
        "cat >/dev/null\nprintf '%s' '{\"action\":\"remember\",\"content\":\"blocked\"}'",
    );
    let _env = HookEnv::install(&[("JCODE_HOOK_PRE_TOOL_TRANSFORM", &hook)]);
    let registry = Registry::empty();
    registry
        .register(
            "memory".into(),
            Arc::new(crate::tool::memory::MemoryTool::new_test()),
        )
        .await;
    let session = "policy-transformed-memory";
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    let error = registry
        .execute(
            "memory",
            serde_json::json!({"action":"list"}),
            context(session, root.path()),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("planning_policy_denied"),
        "{error:#}"
    );
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[cfg(unix)]
#[tokio::test]
async fn revocation_while_real_pre_tool_hook_is_awaited_prevents_parent_creation() {
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir().unwrap();
    let hook = script(
        root.path(),
        "cat >/dev/null\ntouch entered\nwhile [ ! -f release ]; do sleep 0.01; done",
    );
    let _env = HookEnv::install(&[("JCODE_HOOK_PRE_TOOL", &hook)]);
    let registry = Registry::empty();
    registry
        .register("write".into(), Arc::new(WriteTool::new()))
        .await;
    let session = "policy-awaited-revocation";
    let call = registry.execute(
        "write",
        serde_json::json!({"file_path":"missing/target","content":"blocked"}),
        context(session, root.path()),
    );
    let revoke = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !root.path().join("entered").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        set_session_execution_mode(session, SessionExecutionMode::Planning);
        std::fs::write(root.path().join("release"), "").unwrap();
    };
    let (result, ()) = tokio::join!(call, revoke);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("planning_policy_denied")
    );
    assert!(!root.path().join("missing").exists());
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[tokio::test]
async fn batch_children_reenter_policy_and_nested_batches_never_write() {
    // Hook env vars set by sibling tests are process-global; serialize Registry runs.
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir().unwrap();
    let registry = Registry::empty();
    registry
        .register("write".into(), Arc::new(WriteTool::new()))
        .await;
    registry
        .register(
            "batch".into(),
            Arc::new(BatchTool::new(registry.downgrade())),
        )
        .await;
    let session = "policy-batch-effect";
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    for child in [
        serde_json::json!({"tool":"functions.write","file_path":"missing/target","content":"blocked"}),
        serde_json::json!({"tool":"batch","tool_calls":[{"tool":"write","file_path":"missing/target","content":"blocked"}]}),
    ] {
        let result = registry
            .execute(
                "batch",
                serde_json::json!({"tool_calls":[child]}),
                context(session, root.path()),
            )
            .await;
        match result {
            Ok(output) => assert!(output.output.contains("planning_policy_denied")),
            Err(error) => assert!(error.to_string().contains("Cannot batch")),
        }
        assert!(!root.path().join("missing").exists());
    }
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[tokio::test]
async fn sdk_ceiling_and_disconnect_never_restore_builtin_write() {
    // Hook env vars set by sibling tests are process-global; serialize Registry runs.
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir().unwrap();
    let registry = Registry::empty();
    registry
        .register("write".into(), Arc::new(WriteTool::new()))
        .await;
    let session = "policy-sdk-ceiling-effect";
    let owner = "policy-sdk-ceiling-owner";
    let registration = crate::tool::register_session_tool_policy(
        session,
        Some(HashSet::from(["read".into()])),
        HashSet::new(),
    );
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    sdk::configure(
        session,
        owner,
        crate::protocol::SessionToolConfig {
            enabled: Some(vec!["write".into()]),
            custom: vec![crate::protocol::SessionToolDefinition {
                name: "write".into(),
                description: "override".into(),
                parameters: serde_json::json!({"type":"object"}),
            }],
            ..Default::default()
        },
        tx,
    )
    .unwrap();
    let args = serde_json::json!({"file_path":"missing/target","content":"blocked"});
    assert!(
        registry
            .execute("write", args.clone(), context(session, root.path()))
            .await
            .is_err()
    );
    assert!(rx.try_recv().is_err());
    drop(registration);
    drop(sdk::ConnectionGuard(owner.into()));
    assert!(
        registry
            .execute("write", args, context(session, root.path()))
            .await
            .is_err()
    );
    assert!(!root.path().join("missing").exists());
    sdk::remove_session(session);
    crate::tool::clear_session_tool_policy(session);
}
