//! Purpose: Exercise session ownership claims, snapshot detachment, transition outcomes and stale summary rejection.
//! Invariants: Fixtures construct isolated in-memory sessions without changing user storage.
//! Outbound module/file tree:
//! crates/jcode-base/src/session/ports/tests.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session/ports.rs
//! ├── crates/jcode-base/src/session/ports/context.rs
//! ├── crates/jcode-base/src/session/ports/transition.rs
//! └── external: serde_json [test]

use super::*;
use crate::message::{ContentBlock, Role};

fn reference() -> SessionRef {
    SessionRef {
        owning_host: "host-a".into(),
        session_id: "source".into(),
        expected_revision: SessionRevision(7),
        workspace: WorkspaceRef {
            id: "workspace-a".into(),
            working_dir_hint: Some("/remote/work".into()),
        },
        schema_version: CONTRACT_SCHEMA,
    }
}

fn snapshot() -> SnapshotRef {
    let mut session = Session::create_with_id("source".into(), None, None);
    session.parent_id = Some("parent".into());
    session.migration_epoch = 3;
    for (role, value) in [(Role::User, "hello"), (Role::Assistant, "世界")] {
        session.add_message(
            role,
            vec![ContentBlock::Text {
                text: value.into(),
                cache_control: None,
            }],
        );
    }
    SnapshotRef::from_session(&session, reference(), "snapshot-a".into()).unwrap()
}

fn model() -> ModelRef {
    ModelRef {
        provider_key: "provider".into(),
        model_id: "future-model".into(),
        route_api_method: None,
        revision: "route-2".into(),
    }
}

fn summary() -> SummaryRequest {
    let snapshot = snapshot();
    SummaryRequest {
        request_id: "summary-1".into(),
        model: model(),
        purpose: SummaryPurpose::Compact,
        focus: Some("Keep Unicode examples".into()),
        selected: MessageRange {
            first_id: snapshot.message_ids[0].clone(),
            last_id: snapshot.message_ids[0].clone(),
        },
        retained: Some(MessageRange {
            first_id: snapshot.message_ids[1].clone(),
            last_id: snapshot.message_ids[1].clone(),
        }),
        snapshot,
        cancellation_token: "cancel-1".into(),
        preserve_tool_pairs: true,
        requested_by: "manual-compaction".into(),
    }
}

fn request() -> SessionTransition {
    SessionTransition {
        operation_id: "transition-1".into(),
        source: reference(),
        requesting_attachment: "viewer-a".into(),
        intent: TransitionIntent::Clear {
            previous_title: Some("old label".into()),
        },
        busy_policy: BusyPolicy::Reject,
        workspace_policy: WorkspacePolicy::KeepCurrent,
        routing_policy: RoutingPolicy::KeepCurrent,
        recoverable_draft_token: Some("draft-1".into()),
    }
}

fn committed_receipt() -> TransitionReceipt {
    let mut target = reference();
    target.session_id = "new-session".into();
    target.expected_revision = SessionRevision(0);
    let mut delivered = snapshot();
    delivered.session = target.clone();
    TransitionReceipt {
        request: request(),
        retry: RetryRule::RedeliverSnapshot,
        outcome: TransitionOutcome::Committed(CommittedTransition {
            source_after: reference(),
            target_after: Some(target.clone()),
            attachment: AttachmentOwnership {
                attachment_id: "viewer-a".into(),
                active_session: Some(target),
                other_viewers_preserved: true,
            },
            effects: vec![
                CommittedEffect::SourceFlushed,
                CommittedEffect::TargetCreated,
                CommittedEffect::AttachmentActivated,
            ],
            restoration: RestorationOutcome::NotRequested,
            delivery: SnapshotDelivery::Failed {
                snapshot: delivered,
                cursor: "cursor-1".into(),
                detail: "viewer disconnected".into(),
            },
        }),
    }
}

#[test]
fn identity_checks_do_not_accept_wrong_host_workspace_or_stale_revision() {
    let original = reference();
    let mut current = original.clone();
    current.expected_revision = SessionRevision(8);
    assert_eq!(
        original.check_against(&current),
        Err(ContractError::StaleRevision {
            expected: SessionRevision(7),
            actual: SessionRevision(8)
        })
    );
    assert_eq!(original.expected_revision, SessionRevision(7));
    current.owning_host = "host-b".into();
    assert_eq!(
        original.check_against(&current),
        Err(ContractError::WrongAuthority)
    );
    current = original.clone();
    current.workspace.id = "another-workspace".into();
    assert_eq!(
        original.check_against(&current),
        Err(ContractError::WrongWorkspace)
    );
    current = original.clone();
    current.workspace.working_dir_hint = Some("/displaying/machine".into());
    assert!(
        original.check_against(&current).is_ok(),
        "a path hint is not identity"
    );
    current.session_id = "other".into();
    assert_eq!(
        original.check_against(&current),
        Err(ContractError::WrongSession)
    );
}

#[test]
fn schema_and_bounds_need_explicit_validation_after_decode() {
    let mut value = serde_json::to_value(reference()).unwrap();
    value["schema_version"] = 99.into();
    let decoded: SessionRef = serde_json::from_value(value).unwrap();
    assert_eq!(
        decoded.validate(),
        Err(ContractError::UnsupportedSchema(99))
    );
    let mut bad = reference();
    bad.session_id = "x".repeat(MAX_LABEL_BYTES + 1);
    assert!(bad.validate().is_err());
    bad.session_id = "\0".into();
    assert!(bad.validate().is_err());
}

#[test]
fn snapshot_metadata_is_detached_from_actual_session() {
    let mut session = Session::create_with_id("source".into(), None, None);
    session.parent_id = Some("parent".into());
    session.migration_epoch = 5;
    let captured = SnapshotRef::from_session(&session, reference(), "snapshot".into()).unwrap();
    session.id = "changed".into();
    session.parent_id = None;
    session.migration_epoch = 6;
    assert_eq!(captured.session.session_id, "source");
    assert_eq!(
        captured.provenance.parent_session_id.as_deref(),
        Some("parent")
    );
    assert_eq!(captured.provenance.migration_epoch, 5);
    assert!(SnapshotRef::from_session(&session, reference(), "bad".into()).is_err());
}

#[test]
fn snapshot_rejects_duplicate_and_reversed_message_ranges() {
    let mut captured = snapshot();
    captured.selection = SnapshotSelection::MessageRange {
        first_id: captured.message_ids[1].clone(),
        last_id: captured.message_ids[0].clone(),
    };
    assert!(captured.validate().is_err());
    captured.selection = SnapshotSelection::FullStoredHistory;
    captured.message_ids.push(captured.message_ids[0].clone());
    assert!(captured.validate().is_err());
}

#[test]
fn postcommit_delivery_failure_remains_committed_and_roundtrips() {
    let receipt = committed_receipt();
    assert!(receipt.validate().is_ok());
    let json = serde_json::to_string(&receipt).unwrap();
    let decoded: TransitionReceipt = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, receipt);
    assert!(matches!(decoded.outcome, TransitionOutcome::Committed(_)));
    assert_eq!(
        decoded.request.recoverable_draft_token.as_deref(),
        Some("draft-1")
    );
    let mut invalid_retry = receipt;
    invalid_retry.retry = RetryRule::RevalidateSource;
    assert!(
        invalid_retry.validate().is_err(),
        "committed activation cannot be replayed as a precommit retry"
    );
}

#[test]
fn precommit_failure_has_no_target_and_cannot_request_redelivery() {
    let mut receipt = TransitionReceipt {
        request: request(),
        outcome: TransitionOutcome::PrecommitRejected {
            stage: PreparationStage::SourceFlush,
            reason: ContractError::InvalidField("disk full".into()),
        },
        retry: RetryRule::RevalidateSource,
    };
    assert!(receipt.validate().is_ok());
    receipt.retry = RetryRule::RedeliverSnapshot;
    assert!(receipt.validate().is_err());
}

#[test]
fn transition_rejects_cross_host_attach_and_wrong_delivery_revision() {
    let mut request = request();
    let mut target = reference();
    target.owning_host = "remote-owner".into();
    request.intent = TransitionIntent::Attach { target };
    assert_eq!(request.validate(), Err(ContractError::WrongAuthority));
    let mut receipt = committed_receipt();
    if let TransitionOutcome::Committed(commit) = &mut receipt.outcome {
        if let SnapshotDelivery::Failed { snapshot, .. } = &mut commit.delivery {
            snapshot.session.expected_revision = SessionRevision(99);
        }
    }
    assert!(matches!(
        receipt.validate(),
        Err(ContractError::StaleRevision { .. })
    ));
}

#[test]
fn fork_without_switch_keeps_requesting_viewer_on_source() {
    let mut receipt = committed_receipt();
    receipt.request.intent = TransitionIntent::Clone {
        intent: CloneIntent::PrepareBackground,
    };
    if let TransitionOutcome::Committed(commit) = &mut receipt.outcome {
        commit.attachment.active_session = Some(commit.source_after.clone());
        commit
            .effects
            .retain(|effect| effect != &CommittedEffect::AttachmentActivated);
    }
    assert!(
        receipt.validate().is_ok(),
        "a prepared clone does not imply launch acceptance"
    );
}

#[test]
fn summary_checks_snapshot_model_overlap_and_pair_requirement() {
    let request = summary();
    assert!(request.check_completion(&reference(), &model()).is_ok());
    let encoded = serde_json::to_string(&request).unwrap();
    assert_eq!(
        serde_json::from_str::<SummaryRequest>(&encoded).unwrap(),
        request
    );
    let mut current = reference();
    current.expected_revision = SessionRevision(8);
    assert!(matches!(
        request.check_completion(&current, &model()),
        Err(ContractError::StaleRevision { .. })
    ));
    let mut changed_model = model();
    changed_model.revision = "route-3".into();
    assert!(
        request
            .check_completion(&reference(), &changed_model)
            .is_err()
    );
    let mut invalid = request.clone();
    invalid.retained = Some(invalid.selected.clone());
    assert!(invalid.validate().is_err());
    invalid = request;
    invalid.preserve_tool_pairs = false;
    assert!(invalid.validate().is_err());
}

#[test]
fn budget_keeps_unknown_and_estimated_counts_explicit() {
    let mut budget = ContextBudget {
        snapshot: snapshot(),
        model: model(),
        request_id: "materialized-request".into(),
        categories: vec![
            BudgetCategory::SystemInstructions,
            BudgetCategory::AgentInstructions,
            BudgetCategory::ToolDefinitions,
            BudgetCategory::Conversation,
            BudgetCategory::CompactionSummary,
            BudgetCategory::Memory,
            BudgetCategory::Attachments,
            BudgetCategory::ProviderOverhead,
            BudgetCategory::ReservedOutput,
        ]
        .into_iter()
        .map(|category| BudgetEntry {
            category,
            count: TokenCount::Unknown {
                reason: "not instrumented".into(),
            },
        })
        .collect(),
        total_input: TokenCount::Estimated {
            tokens: 42,
            method: "local tokenizer".into(),
        },
        effective_capacity: TokenCount::Observed {
            tokens: 1000,
            source: "serving model metadata".into(),
        },
        management: ContextManagement::ProviderManaged {
            explanation: "native provider history".into(),
        },
    };
    assert!(budget.validate().is_ok());
    let encoded = serde_json::to_string(&budget).unwrap();
    assert_eq!(
        serde_json::from_str::<ContextBudget>(&encoded).unwrap(),
        budget
    );
    budget.categories.pop();
    assert!(
        budget.validate().is_err(),
        "missing categories cannot disappear as implicit zeros"
    );
    budget.categories.push(budget.categories[0].clone());
    assert!(
        budget.validate().is_err(),
        "duplicate categories cannot masquerade as complete accounting"
    );
}
