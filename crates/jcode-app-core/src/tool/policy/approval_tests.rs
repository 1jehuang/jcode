//! Purpose: Prove stale plan cards and policy changes issue nothing, approval admits the approved call once, and cancel revokes plan grants.
//! Invariants: Tests run under the storage env lock with a temporary JCODE_HOME.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/approval_tests.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::super::{clear_session_tool_policy, set_session_tool_policy};
use super::*;
use crate::tool::{Registry, ToolContext, ToolExecutionMode};
use serde_json::json;
use std::collections::HashSet;

/// Temporary JCODE_HOME, restored on drop (same pattern as effect_tests HookEnv).
struct HomeEnv(Option<std::ffi::OsString>);
impl HomeEnv {
    fn install(home: &std::path::Path) -> Self {
        let old = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", home);
        crate::config::invalidate_config_cache();
        Self(old)
    }
}
impl Drop for HomeEnv {
    fn drop(&mut self) {
        match &self.0 {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        crate::config::invalidate_config_cache();
    }
}

fn context(session: &str, root: &std::path::Path) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: "approval".into(),
        tool_call_id: format!("approval-{session}"),
        working_dir: Some(root.into()),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::Direct,
    }
}

fn bash_scope(args: &Value, lifetime: GrantLifetime) -> ApprovalScope {
    ApprovalScope {
        lifetime,
        calls: vec![ScopedCall {
            tool: "bash".into(),
            arguments: Some(args.clone()),
        }],
    }
}

fn live_grants() -> Vec<crate::tool::policy::grant_store::StoredGrant> {
    let path = super::super::execution_guard::grant_store_path().unwrap();
    if !path.exists() {
        return Vec::new();
    }
    GrantStore::open(path).active(now()).unwrap()
}

#[test]
fn old_plan_card_cannot_approve_new_plan() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = HomeEnv::install(home.path());
    let session = "approval-old-card";
    let args = json!({"command": "cargo fmt"});
    let scope = bash_scope(&args, GrantLifetime::OneUse);

    let old = propose(
        session,
        "plan one",
        session_execution_mode(session).revision,
    )
    .unwrap();
    assert_eq!(approval_phase(session), ApprovalPhase::ApprovalPending);
    let new = propose(session, "plan two", old.session_revision).unwrap();
    assert_eq!(new.version, old.version + 1);
    assert_ne!(new.digest, old.digest);

    let stale = approve(
        session,
        old.version,
        &old.digest,
        &scope,
        "local-user",
        old.session_revision,
    );
    assert_eq!(stale.unwrap(), ApprovalOutcome::StalePlan);
    // Right version with the old digest is still stale.
    let mixed = approve(
        session,
        new.version,
        &old.digest,
        &scope,
        "local-user",
        new.session_revision,
    );
    assert_eq!(mixed.unwrap(), ApprovalOutcome::StalePlan);
    assert!(live_grants().is_empty(), "a stale approve issues nothing");
    assert_eq!(approval_phase(session), ApprovalPhase::ApprovalPending);

    let ok = approve(
        session,
        new.version,
        &new.digest,
        &scope,
        "local-user",
        new.session_revision,
    );
    assert!(matches!(ok.unwrap(), ApprovalOutcome::Approved { .. }));
    finish(session).unwrap();
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[test]
fn policy_change_invalidates_pending_approval() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = HomeEnv::install(home.path());
    let session = "approval-policy-change";
    let args = json!({"command": "cargo fmt"});
    let scope = bash_scope(&args, GrantLifetime::OneUse);
    set_session_tool_policy(
        session,
        Some(HashSet::from(["read".into()])),
        HashSet::new(),
    );

    let card = propose(session, "plan", session_execution_mode(session).revision).unwrap();
    set_session_tool_policy(
        session,
        Some(HashSet::from(["read".into(), "grep".into()])),
        HashSet::new(),
    );
    assert_eq!(approval_phase(session), ApprovalPhase::Planning);
    let outcome = approve(
        session,
        card.version,
        &card.digest,
        &scope,
        "local-user",
        card.session_revision,
    );
    assert_eq!(outcome.unwrap(), ApprovalOutcome::RevisionConflict);
    assert!(live_grants().is_empty());
    // The conflict consumed the pending card; it cannot be retried.
    let retry = approve(
        session,
        card.version,
        &card.digest,
        &scope,
        "local-user",
        card.session_revision,
    );
    assert_eq!(retry.unwrap(), ApprovalOutcome::NotPending);

    // A mode revision change also invalidates, and a stale expected revision is refused.
    let card = propose(session, "plan", session_execution_mode(session).revision).unwrap();
    set_session_execution_mode(session, SessionExecutionMode::Normal);
    set_session_execution_mode(session, SessionExecutionMode::Planning);
    let outcome = approve(
        session,
        card.version,
        &card.digest,
        &scope,
        "local-user",
        card.session_revision,
    );
    assert_eq!(outcome.unwrap(), ApprovalOutcome::RevisionConflict);
    assert!(propose(session, "plan", card.session_revision).is_err());
    assert!(live_grants().is_empty());

    clear_session_tool_policy(session);
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}

#[test]
fn approval_issues_scoped_grants_and_guard_admits_once() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = HomeEnv::install(home.path());
    let registry = Registry::empty();
    let session = "approval-admits-once";
    set_session_tool_policy(
        session,
        Some(HashSet::from(["read".into()])),
        HashSet::new(),
    );
    let ctx = context(session, home.path());
    let args = json!({"command": "cargo fmt"});
    let admit =
        |final_dispatch| registry.admit_session_action("bash", &args, &ctx, false, final_dispatch);

    let card = propose(
        session,
        "run cargo fmt",
        session_execution_mode(session).revision,
    )
    .unwrap();
    assert!(admit(true).is_err(), "planning and no grant deny bash");
    let outcome = approve(
        session,
        card.version,
        &card.digest,
        &bash_scope(&args, GrantLifetime::OneUse),
        "local-user",
        card.session_revision,
    )
    .unwrap();
    let ApprovalOutcome::Approved { grant_ids } = outcome else {
        panic!("expected approval, got {outcome:?}");
    };
    let grants = live_grants();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].id, grant_ids[0]);
    assert_eq!(grants[0].tool, "bash");
    assert_eq!(grants[0].lifetime, GrantLifetime::OneUse);
    assert_eq!(grants[0].actor, "local-user");
    assert_eq!(grants[0].session_id.as_deref(), Some(session));
    assert!(grants[0].provenance.contains(&card.digest));
    assert_eq!(approval_phase(session), ApprovalPhase::Executing);

    admit(true).expect("approved call admits once");
    assert!(admit(true).is_err(), "one-use grant is consumed");
    finish(session).unwrap();
    assert_eq!(approval_phase(session), ApprovalPhase::Normal);
    clear_session_tool_policy(session);
}

#[test]
fn cancel_revokes_plan_grants() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = HomeEnv::install(home.path());
    let registry = Registry::empty();
    let session = "approval-cancel";
    set_session_tool_policy(
        session,
        Some(HashSet::from(["read".into()])),
        HashSet::new(),
    );
    let ctx = context(session, home.path());
    let args = json!({"command": "cargo test"});

    let card = propose(session, "plan", session_execution_mode(session).revision).unwrap();
    let scope = bash_scope(&args, GrantLifetime::Session);
    let outcome = approve(
        session,
        card.version,
        &card.digest,
        &scope,
        "local-user",
        card.session_revision,
    );
    assert!(matches!(outcome.unwrap(), ApprovalOutcome::Approved { .. }));
    registry
        .admit_session_action("bash", &args, &ctx, false, true)
        .expect("session grant admits");
    assert_eq!(finish(session).unwrap(), 1);
    assert!(live_grants().is_empty());
    assert!(
        registry
            .admit_session_action("bash", &args, &ctx, false, true)
            .is_err()
    );

    let persistent = bash_scope(&args, GrantLifetime::Persistent);
    let card = propose(session, "plan", session_execution_mode(session).revision).unwrap();
    assert!(
        approve(
            session,
            card.version,
            &card.digest,
            &persistent,
            "local-user",
            card.session_revision
        )
        .is_err()
    );
    clear_session_tool_policy(session);
    finish(session).unwrap();
    set_session_execution_mode(session, SessionExecutionMode::Normal);
}
