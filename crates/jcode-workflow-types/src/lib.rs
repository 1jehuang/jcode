//! Purpose: provisional, serializable workflow ports for the phase-05 contract.
//!
//! Outbound module/file tree:
//! ```text
//! crates/jcode-workflow-types/src/lib.rs
//! ├── workflow identity, state, trigger, event, and effect contracts
//! └── pure transition and cancellation invariants
//! ```
//! Inbound consuming file tree:
//! ```text
//! crates/jcode-app-core/src/workflow (future runtime adapter)
//! crates/jcode-storage/src/workflow (future repository adapter)
//! crates/jcode-protocol/src (future wire projection)
//! ```
//!
//! This crate deliberately contains no executor, timer, persistence, or delivery
//! implementation. A serialized value is a contract snapshot, not evidence that
//! work will resume, be delivered, or produce an exactly-once external effect.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const WORKFLOW_SCHEMA_VERSION: u16 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkflowId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AttemptId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowState {
    Proposed,
    Ready,
    Claimed,
    Running,
    WaitingTime,
    WaitingDependency,
    WaitingProvider,
    Verifying,
    RetryScheduled,
    Completed,
    Failed,
    Superseded,
    CancelRequested,
    Cancelling,
    Cancelled,
}

impl WorkflowState {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Superseded | Self::Cancelled
        )
    }

    pub const fn can_accept_result(self) -> bool {
        matches!(self, Self::Running | Self::Verifying)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationReason {
    UserRequested,
    AuthorityRevoked,
    Superseded,
    DeadlineExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cancellation {
    pub epoch: u64,
    pub reason: CancellationReason,
    pub requested_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerPolicy {
    pub next_due: Option<DateTime<Utc>>,
    pub recurrence: Option<RecurrencePolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurrencePolicy {
    pub interval_seconds: u64,
    pub max_occurrences: Option<u32>,
}

impl RecurrencePolicy {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.interval_seconds == 0 {
            return Err("recurrence interval must be positive");
        }
        if self.max_occurrences == Some(0) {
            return Err("recurrence occurrence limit must be positive");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRecord {
    pub schema_version: u16,
    pub workflow_id: WorkflowId,
    pub attempt_id: AttemptId,
    pub generation: u64,
    pub state: WorkflowState,
    pub cancellation: Option<Cancellation>,
    pub trigger: TriggerPolicy,
    pub input_digest: String,
}

impl WorkflowRecord {
    pub fn new(workflow_id: WorkflowId, attempt_id: AttemptId, input_digest: String) -> Self {
        Self {
            schema_version: WORKFLOW_SCHEMA_VERSION,
            workflow_id,
            attempt_id,
            generation: 0,
            state: WorkflowState::Proposed,
            cancellation: None,
            trigger: TriggerPolicy {
                next_due: None,
                recurrence: None,
            },
            input_digest,
        }
    }

    pub fn request_cancellation(&mut self, cancellation: Cancellation) -> bool {
        if self.state.is_terminal()
            || cancellation.epoch <= self.cancellation.as_ref().map_or(0, |c| c.epoch)
        {
            return false;
        }
        self.cancellation = Some(cancellation);
        if !matches!(
            self.state,
            WorkflowState::CancelRequested | WorkflowState::Cancelling
        ) {
            self.state = WorkflowState::CancelRequested;
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEvent {
    pub event_id: EventId,
    pub workflow_id: WorkflowId,
    pub attempt_id: AttemptId,
    pub generation: u64,
    pub state: WorkflowState,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectIntent {
    pub effect_id: String,
    pub idempotency_key: String,
    pub operation: String,
    pub input_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectOutcome {
    Applied { receipt_digest: String },
    Rejected { reason: String },
    NeedsReconciliation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_state_rejects_late_cancellation() {
        let mut record =
            WorkflowRecord::new(WorkflowId("w".into()), AttemptId("a".into()), "d".into());
        record.state = WorkflowState::Completed;
        assert!(!record.request_cancellation(Cancellation {
            epoch: 1,
            reason: CancellationReason::UserRequested,
            requested_at: Utc::now(),
        }));
        assert!(record.cancellation.is_none());
    }

    #[test]
    fn cancellation_epoch_is_monotonic() {
        let mut record =
            WorkflowRecord::new(WorkflowId("w".into()), AttemptId("a".into()), "d".into());
        let now = Utc::now();
        assert!(record.request_cancellation(Cancellation {
            epoch: 2,
            reason: CancellationReason::UserRequested,
            requested_at: now
        }));
        assert!(!record.request_cancellation(Cancellation {
            epoch: 1,
            reason: CancellationReason::AuthorityRevoked,
            requested_at: now
        }));
        assert_eq!(record.cancellation.as_ref().unwrap().epoch, 2);
    }

    #[test]
    fn recurrence_rejects_zero_values() {
        assert!(
            RecurrencePolicy {
                interval_seconds: 0,
                max_occurrences: None
            }
            .validate()
            .is_err()
        );
        assert!(
            RecurrencePolicy {
                interval_seconds: 1,
                max_occurrences: Some(0)
            }
            .validate()
            .is_err()
        );
        assert!(
            RecurrencePolicy {
                interval_seconds: 1,
                max_occurrences: Some(2)
            }
            .validate()
            .is_ok()
        );
    }
}
