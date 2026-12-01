//! Purpose: Validate lifecycle intent, attachment outcomes and snapshot delivery receipts without executing transitions.
//! Invariants: Precommit rejection is distinct from committed activation with failed delivery; receipt validation never performs effects.
//! Outbound module/file tree:
//! crates/jcode-base/src/session/ports/transition.rs
//! ├── crates/jcode-base/src/session/ports.rs
//! └── external: serde [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/session/ports/transition.rs
//! ├── crates/jcode-base/src/session/ports.rs
//! └── crates/jcode-base/src/session/ports/tests.rs

use super::{ContractError, SessionRef, SnapshotRef, text};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloneIntent {
    SwitchCurrent,
    OpenTerminal,
    /// Clone only. Acceptance or launch of paid work belongs to the workflow service.
    PrepareBackground,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionIntent {
    Clear {
        previous_title: Option<String>,
    },
    Resume {
        target: SessionRef,
        mode: ResumeMode,
    },
    Clone {
        intent: CloneIntent,
    },
    Attach {
        target: SessionRef,
    },
    Detach,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResumeMode {
    AttachLive,
    RestoreDetached,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusyPolicy {
    Reject,
    Queue,
    CancelOwnedTurn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkspacePolicy {
    KeepCurrent,
    UseTarget,
    Explicit(super::WorkspaceRef),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoutingPolicy {
    KeepCurrent,
    RestoreTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTransition {
    pub operation_id: String,
    pub source: SessionRef,
    pub requesting_attachment: String,
    pub intent: TransitionIntent,
    pub busy_policy: BusyPolicy,
    pub workspace_policy: WorkspacePolicy,
    pub routing_policy: RoutingPolicy,
    /// Opaque client token. No draft text or credentials belong in this contract.
    pub recoverable_draft_token: Option<String>,
}

impl SessionTransition {
    pub fn validate(&self) -> Result<(), ContractError> {
        text(&self.operation_id, "operation_id")?;
        text(&self.requesting_attachment, "requesting_attachment")?;
        self.source.validate()?;
        if let Some(token) = &self.recoverable_draft_token {
            text(token, "recoverable_draft_token")?;
        }
        if let WorkspacePolicy::Explicit(workspace) = &self.workspace_policy {
            text(&workspace.id, "workspace.id")?;
            if let Some(path) = &workspace.working_dir_hint {
                text(path, "workspace.working_dir_hint")?;
            }
        }
        match &self.intent {
            TransitionIntent::Resume { target, .. } | TransitionIntent::Attach { target } => {
                target.validate()?;
                if target.owning_host != self.source.owning_host {
                    // Cross-host transfer is not a local activation operation.
                    return Err(ContractError::WrongAuthority);
                }
            }
            TransitionIntent::Clear {
                previous_title: Some(title),
            } => text(title, "previous_title")?,
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreparationStage {
    SourceFlush,
    TargetReservation,
    ProviderValidation,
    WorkspaceValidation,
    Activation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetryRule {
    DoNotRetry,
    RevalidateSource,
    /// Reconcile operation_id against the owner's ledger, never blindly re-execute.
    ReconcileOperation,
    RedeliverSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RestorationOutcome {
    NotRequested,
    Restored,
    /// Activation succeeded but requested serving route was not fully restored.
    ServingRouteWarning {
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommittedEffect {
    SourceFlushed,
    TargetCreated,
    AttachmentActivated,
    RequestingAttachmentDetached,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentOwnership {
    pub attachment_id: String,
    pub active_session: Option<SessionRef>,
    /// Other viewers retain their canonical runtime. This is not a kill-session flag.
    pub other_viewers_preserved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotDelivery {
    NotRequired,
    Delivered {
        snapshot: SnapshotRef,
        cursor: String,
    },
    Pending {
        snapshot: SnapshotRef,
        cursor: String,
    },
    Failed {
        snapshot: SnapshotRef,
        cursor: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedTransition {
    pub source_after: SessionRef,
    pub target_after: Option<SessionRef>,
    pub attachment: AttachmentOwnership,
    pub effects: Vec<CommittedEffect>,
    pub restoration: RestorationOutcome,
    pub delivery: SnapshotDelivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionOutcome {
    PrecommitRejected {
        stage: PreparationStage,
        reason: ContractError,
    },
    Committed(CommittedTransition),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionReceipt {
    pub request: SessionTransition,
    pub outcome: TransitionOutcome,
    pub retry: RetryRule,
}

impl TransitionReceipt {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.request.validate()?;
        let invalid = || ContractError::Inconsistent("transition receipt".into());
        let TransitionOutcome::Committed(commit) = &self.outcome else {
            return match self.retry {
                RetryRule::DoNotRetry | RetryRule::RevalidateSource => Ok(()),
                _ => Err(invalid()),
            };
        };
        if !matches!(
            self.retry,
            RetryRule::ReconcileOperation | RetryRule::RedeliverSnapshot | RetryRule::DoNotRetry
        ) {
            return Err(invalid());
        }
        commit.source_after.validate()?;
        let source = &self.request.source;
        if source.owning_host != commit.source_after.owning_host {
            return Err(ContractError::WrongAuthority);
        }
        if source.session_id != commit.source_after.session_id {
            return Err(ContractError::WrongSession);
        }
        // Revisions are opaque tokens, not monotonic sequence numbers here.
        text(&commit.attachment.attachment_id, "attachment_id")?;
        if commit.attachment.attachment_id != self.request.requesting_attachment
            || !commit.attachment.other_viewers_preserved
            || commit.effects.len() > 4
        {
            return Err(invalid());
        }
        for (index, effect) in commit.effects.iter().enumerate() {
            if commit.effects[..index].contains(effect) {
                return Err(invalid());
            }
        }
        if let Some(target) = &commit.target_after {
            target.validate()?;
            if source.owning_host != target.owning_host {
                return Err(ContractError::WrongAuthority);
            }
        }
        match &self.request.intent {
            TransitionIntent::Clear { .. } | TransitionIntent::Clone { .. } => {
                if !commit.effects.contains(&CommittedEffect::SourceFlushed)
                    || !commit.effects.contains(&CommittedEffect::TargetCreated)
                    || commit
                        .target_after
                        .as_ref()
                        .is_none_or(|t| t.session_id == source.session_id)
                {
                    return Err(invalid());
                }
            }
            TransitionIntent::Resume { target, .. } | TransitionIntent::Attach { target } => {
                if commit
                    .target_after
                    .as_ref()
                    .is_none_or(|t| t.session_id != target.session_id)
                {
                    return Err(invalid());
                }
            }
            TransitionIntent::Detach => {
                if commit.target_after.is_some()
                    || !commit
                        .effects
                        .contains(&CommittedEffect::RequestingAttachmentDetached)
                {
                    return Err(invalid());
                }
            }
        }
        let switch = matches!(
            self.request.intent,
            TransitionIntent::Clear { .. }
                | TransitionIntent::Resume { .. }
                | TransitionIntent::Attach { .. }
                | TransitionIntent::Clone {
                    intent: CloneIntent::SwitchCurrent
                }
        );
        let expected_active = if switch {
            commit.target_after.as_ref()
        } else if matches!(self.request.intent, TransitionIntent::Detach) {
            None
        } else {
            Some(&commit.source_after)
        };
        if commit.attachment.active_session.as_ref() != expected_active
            || (switch
                && !commit
                    .effects
                    .contains(&CommittedEffect::AttachmentActivated))
        {
            return Err(invalid());
        }
        if let RestorationOutcome::ServingRouteWarning { detail } = &commit.restoration {
            text(detail, "restoration warning")?;
        }
        match &commit.delivery {
            SnapshotDelivery::NotRequired => {
                if self.retry == RetryRule::RedeliverSnapshot {
                    return Err(invalid());
                }
            }
            SnapshotDelivery::Delivered { snapshot, cursor }
            | SnapshotDelivery::Pending { snapshot, cursor }
            | SnapshotDelivery::Failed {
                snapshot, cursor, ..
            } => {
                snapshot.validate()?;
                text(cursor, "snapshot cursor")?;
                let expected = commit.target_after.as_ref().unwrap_or(&commit.source_after);
                snapshot.session.check_against(expected)?;
                if matches!(commit.delivery, SnapshotDelivery::Delivered { .. })
                    && self.retry == RetryRule::RedeliverSnapshot
                {
                    return Err(invalid());
                }
            }
        }
        if let SnapshotDelivery::Failed { detail, .. } = &commit.delivery {
            text(detail, "delivery failure")?;
        }
        Ok(())
    }
}
