//! Purpose: Bind plan approval to an immutable plan version and content digest and issue the approved scoped grants through the grant store.
//! Invariants: A stale version, digest, session revision or policy revision issues nothing; actors come from the host, never model text; finishing or cancelling revokes the plan's grants.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/session.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: sha2 [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval_tests.rs
//! └── crates/jcode-app-core/src/tool/policy/mod.rs
// Planning approval broker: the first production caller of `GrantStore::issue`.
// Not yet wired to clients; phase 10 connects TUI, CLI and protocol routes.
#![cfg_attr(not(test), allow(dead_code))]

use super::grant_store::{GrantLifetime, GrantRequest, GrantStore};
use super::{SessionExecutionMode, session_execution_mode, set_session_execution_mode};
use anyhow::Result;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalPhase {
    Normal,
    Planning,
    ApprovalPending,
    Executing,
}

/// Immutable identity of one proposed plan, shown on its approval card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanCard {
    pub(crate) version: u64,
    pub(crate) digest: String,
    pub(crate) session_revision: u64,
}

/// One tool call the human approves, optionally bound to exact arguments.
pub(crate) struct ScopedCall {
    pub(crate) tool: String,
    pub(crate) arguments: Option<Value>,
}

/// Grants an approval issues. Persistent grants are never issued from a plan.
pub(crate) struct ApprovalScope {
    pub(crate) lifetime: GrantLifetime,
    pub(crate) calls: Vec<ScopedCall>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ApprovalOutcome {
    Approved {
        grant_ids: Vec<String>,
    },
    /// The card names another plan version or digest; nothing was issued.
    StalePlan,
    /// Session mode or policy changed since the plan was proposed; nothing was issued.
    RevisionConflict,
    /// No plan awaits approval.
    NotPending,
}

#[derive(Default)]
struct State {
    version: u64,
    pending: Option<Pending>,
    executing: Vec<String>,
}

struct Pending {
    card: PlanCard,
    policy_revision: Option<u64>,
}

static STATES: LazyLock<Mutex<HashMap<String, State>>> = LazyLock::new(Default::default);

fn states() -> std::sync::MutexGuard<'static, HashMap<String, State>> {
    STATES.lock().unwrap_or_else(|e| e.into_inner())
}

fn policy_revision(session: &str) -> Option<u64> {
    super::session_tool_policy(session).map(|policy| policy.revision)
}

pub(crate) fn plan_digest(plan_text: &str) -> String {
    format!("{:x}", Sha256::digest(plan_text.as_bytes()))
}

pub(crate) fn approval_phase(session: &str) -> ApprovalPhase {
    let states = states();
    let state = states.get(session);
    if state.is_some_and(|state| !state.executing.is_empty()) {
        ApprovalPhase::Executing
    } else if session_execution_mode(session).mode == SessionExecutionMode::Normal {
        ApprovalPhase::Normal
    } else if state.is_some_and(|state| pending_is_current(session, state)) {
        ApprovalPhase::ApprovalPending
    } else {
        ApprovalPhase::Planning
    }
}

fn pending_is_current(session: &str, state: &State) -> bool {
    state.pending.as_ref().is_some_and(|pending| {
        pending.card.session_revision == session_execution_mode(session).revision
            && pending.policy_revision == policy_revision(session)
    })
}

/// Enter planning. The mode table is what admission reads, so this takes
/// effect before the next admission, including already queued tool calls.
pub(crate) fn enter_planning(session: &str) -> u64 {
    set_session_execution_mode(session, SessionExecutionMode::Planning).revision
}

/// Propose a plan. Bumps the plan version and replaces any pending plan, so an
/// older card can no longer approve. Refuses during execution.
pub(crate) fn propose(
    session: &str,
    plan_text: &str,
    expected_session_revision: u64,
) -> Result<PlanCard> {
    let mut states = states();
    let state = states.entry(session.to_string()).or_default();
    anyhow::ensure!(state.executing.is_empty(), "a plan is already executing");
    let current = session_execution_mode(session).revision;
    anyhow::ensure!(
        current == expected_session_revision,
        "stale session revision {expected_session_revision}; current is {current}"
    );
    let session_revision = enter_planning(session);
    state.version = state
        .version
        .checked_add(1)
        .expect("plan version exhausted");
    let card = PlanCard {
        version: state.version,
        digest: plan_digest(plan_text),
        session_revision,
    };
    state.pending = Some(Pending {
        card: card.clone(),
        policy_revision: policy_revision(session),
    });
    Ok(card)
}

/// Approve the pending plan named by `plan_version` and `digest`. `actor` must
/// be the authenticated human principal supplied by the host, never model text.
/// On success the scoped grants are issued and the session leaves planning.
pub(crate) fn approve(
    session: &str,
    plan_version: u64,
    digest: &str,
    scope: &ApprovalScope,
    actor: &str,
    expected_session_revision: u64,
) -> Result<ApprovalOutcome> {
    anyhow::ensure!(
        scope.lifetime != GrantLifetime::Persistent,
        "a plan approval issues only one-use or session grants"
    );
    let mut states = states();
    let Some(state) = states.get_mut(session) else {
        return Ok(ApprovalOutcome::NotPending);
    };
    let Some(pending) = &state.pending else {
        return Ok(ApprovalOutcome::NotPending);
    };
    if pending.card.version != plan_version || pending.card.digest != digest {
        return Ok(ApprovalOutcome::StalePlan);
    }
    let mode = session_execution_mode(session);
    if expected_session_revision != pending.card.session_revision
        || mode.revision != pending.card.session_revision
        || mode.mode != SessionExecutionMode::Planning
        || pending.policy_revision != policy_revision(session)
    {
        state.pending = None;
        return Ok(ApprovalOutcome::RevisionConflict);
    }

    let store = GrantStore::open(super::execution_guard::grant_store_path()?);
    let ceiling = super::session_tool_policy(session).and_then(|policy| policy.grant);
    let provenance = format!("plan v{plan_version} sha256:{digest}");
    let now = now();
    let mut grant_ids = Vec::with_capacity(scope.calls.len());
    for call in &scope.calls {
        let issued = store.issue(
            GrantRequest {
                session_id: Some(session),
                tool: &call.tool,
                arguments: call.arguments.as_ref(),
                lifetime: scope.lifetime,
                actor,
                provenance: &provenance,
                ttl_secs: None,
            },
            ceiling.as_ref(),
            now,
        );
        match issued {
            Ok(grant) => grant_ids.push(grant.id),
            Err(error) => {
                // All or nothing: a partial scope must not stay live.
                for id in &grant_ids {
                    let _ = store.revoke(id, now);
                }
                return Err(error);
            }
        }
    }
    state.pending = None;
    state.executing = grant_ids.clone();
    set_session_execution_mode(session, SessionExecutionMode::Normal);
    Ok(ApprovalOutcome::Approved { grant_ids })
}

/// End execution (finished or cancelled): revoke every grant this plan issued.
/// Also drops any pending plan. Returns how many live grants were revoked.
pub(crate) fn finish(session: &str) -> Result<usize> {
    let mut states = states();
    let Some(state) = states.get_mut(session) else {
        return Ok(0);
    };
    state.pending = None;
    if state.executing.is_empty() {
        return Ok(0);
    }
    let store = GrantStore::open(super::execution_guard::grant_store_path()?);
    let now = now();
    let mut revoked = 0;
    for id in &state.executing {
        revoked += usize::from(store.revoke(id, now)?);
    }
    state.executing.clear();
    Ok(revoked)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
