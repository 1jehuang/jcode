//! Purpose: Validate typed session metadata invocations against explicit trusted caller context and persist bookmark/title changes.
//! Invariants: The caller supplies authenticated ownership and holds the live session lock; expected digest binds current relevant metadata but is not durable CAS or monotonic revision; receipts disclose non-durable commit and maintenance warnings truthfully.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session/metadata.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── external: serde_json [runtime]
//! └── external: sha2 [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! └── crates/jcode-app-core/src/session_commands/tests.rs

use super::*;
use crate::session::Session;
use sha2::{Digest, Sha256};

/// Only the authenticated owner may construct this context. The caller must resolve
/// authority + session ownership before borrowing Session, and hold the same live
/// session lock from revision observation through this synchronous call's return.
/// This is an in-process trust boundary, not a deserializable request DTO.
pub struct MetadataAuthorityContext<'a> {
    pub owning_authority: &'a AuthorityId,
    pub caller_identity: &'a str,
    pub capabilities: &'a [String],
    pub request_scope: &'a str,
}

/// Covers the actual metadata touched by these commands, including bookmark/title
/// coupling. It intentionally offers neither a monotonic revision nor ABA detection.
pub fn metadata_revision(session: &Session) -> String {
    let bytes = serde_json::to_vec(&(
        "session.metadata.v1",
        &session.id,
        session.saved,
        &session.save_label,
        &session.custom_title,
    ))
    .expect("metadata tuple contains only serializable primitives");
    format!("metadata-v1:{:x}", Sha256::digest(bytes))
}

pub fn execute_metadata(
    session: &mut Session,
    invocation: &CommandInvocation,
    trusted: &MetadataAuthorityContext<'_>,
) -> CommandOutcome {
    let target = CommandTarget::Session {
        authority: trusted.owning_authority.clone(),
        session: SessionId(session.id.clone()),
    };
    let reject = |code, key, retry| CommandError {
        code,
        message_key: key,
        retry,
        target: Some(target.clone()),
        scope: Some(trusted.request_scope.into()),
        committed_effects: vec![],
        recovery: None,
        detail: None,
    };
    let Some(descriptor) = metadata_descriptors()
        .into_iter()
        .find(|d| d.id == invocation.command_id)
    else {
        return CommandOutcome::Rejected {
            error: reject(
                ErrorCode::UnknownCommand,
                "command.unknown".into(),
                RetryGuidance::Never,
            ),
        };
    };
    if invocation.request_scope != trusted.request_scope || trusted.caller_identity.is_empty() {
        return CommandOutcome::Rejected {
            error: reject(
                ErrorCode::Unauthorized,
                "command.unauthorized".into(),
                RetryGuidance::Never,
            ),
        };
    }
    let revision = metadata_revision(session);
    if let Err(code) = validate_invocation(
        invocation,
        &descriptor,
        &InvocationContext {
            target: &target,
            caller_identity: trusted.caller_identity,
            capabilities: trusted.capabilities,
            current_revision: Some(&revision),
            busy: false,
            allow_internal: true,
        },
    ) {
        let conflict = code == ErrorCode::Conflict;
        let error = reject(
            code,
            "command.metadata.rejected".into(),
            if conflict {
                RetryGuidance::AfterRefresh
            } else {
                RetryGuidance::Never
            },
        );
        return if conflict {
            CommandOutcome::Conflict { error }
        } else {
            CommandOutcome::Rejected { error }
        };
    }
    if invocation.expected_revision.is_none() {
        return CommandOutcome::Conflict {
            error: reject(
                ErrorCode::Conflict,
                "command.metadata.revision_required".into(),
                RetryGuidance::AfterRefresh,
            ),
        };
    }
    if invocation.idempotency.is_some() {
        return CommandOutcome::Unsupported {
            error: reject(
                ErrorCode::UnsupportedCapability,
                "command.metadata.idempotency_unavailable".into(),
                RetryGuidance::AfterReconciliation,
            ),
        };
    }
    let string = |name: &str| {
        invocation
            .arguments
            .get(name)
            .and_then(|v| v.first())
            .and_then(|v| match v {
                ArgumentValue::String(s) => Some(s.clone()),
                _ => None,
            })
    };
    // Domain methods own trimming/empty-string semantics, without shell unquoting
    // or new length/control restrictions. Structured title "" clears as Session does.
    let result = match descriptor.id.0.as_str() {
        BOOKMARK_SET => session.set_saved_persisted(true, string("label")),
        BOOKMARK_CLEAR => session.set_saved_persisted(false, None),
        TITLE_SET => session.rename_title_persisted(string("title"), None),
        TITLE_CLEAR => session.rename_title_persisted(None, None),
        _ => unreachable!("selected from the closed metadata descriptor set"),
    };
    match result {
        Err(_) => CommandOutcome::Failed {
            error: reject(
                ErrorCode::Internal,
                "command.metadata.write_failed".into(),
                RetryGuidance::AfterReconciliation,
            ),
        },
        Ok(commit) => {
            let receipt = EffectReceipt {
                receipt_id: format!("metadata:{}", invocation.invocation_id.0),
                target: target.clone(),
                revision: Some(metadata_revision(session)),
                committed_effects: vec![descriptor.id.0],
                durable: false,
            };
            // Maintenance is outside the requested metadata effect. Never expose raw
            // filesystem diagnostics or imply that a committed mutation failed.
            let warning = commit
                .maintenance_warning()
                .map(|_| "session.metadata.maintenance_warning");
            CommandOutcome::Completed {
                data: serde_json::json!({"saved": session.saved,
                    "label": session.save_label, "title": session.custom_title,
                    "maintenance_warning": warning,
                    "retry_guidance": "after_reconciliation"}),
                receipts: vec![receipt],
                display_key: "command.metadata.committed".into(),
            }
        }
    }
}
