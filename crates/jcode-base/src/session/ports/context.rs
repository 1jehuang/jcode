//! Purpose: Represent observed, estimated and unknown request counts and validate summary completion against captured revisions.
//! Invariants: Budgets remain observations; summaries never mutate source transcripts or claim provider request reconstruction.
//! Outbound module/file tree:
//! crates/jcode-base/src/session/ports/context.rs
//! ├── crates/jcode-base/src/session/ports.rs
//! └── external: serde [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/session/ports/context.rs
//! ├── crates/jcode-base/src/session/ports.rs
//! └── crates/jcode-base/src/session/ports/tests.rs

use super::{ContractError, SnapshotRef, text};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TokenCount {
    Observed { tokens: u64, source: String },
    Estimated { tokens: u64, method: String },
    Unknown { reason: String },
}

impl TokenCount {
    pub fn validate(&self) -> Result<(), ContractError> {
        match self {
            Self::Observed { source, .. } => text(source, "count source"),
            Self::Estimated { method, .. } => text(method, "estimation method"),
            Self::Unknown { reason } => text(reason, "unknown count reason"),
        }
    }
}

/// Provider and model identifiers correspond to Session.provider_key/model/route_api_method.
/// Revision must change when request-shaping model, effort or capacity settings change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider_key: String,
    pub model_id: String,
    pub route_api_method: Option<String>,
    pub revision: String,
}

impl ModelRef {
    pub fn validate(&self) -> Result<(), ContractError> {
        text(&self.provider_key, "provider_key")?;
        text(&self.model_id, "model_id")?;
        text(&self.revision, "model revision")?;
        if let Some(route) = &self.route_api_method {
            text(route, "route_api_method")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetCategory {
    SystemInstructions,
    AgentInstructions,
    ToolDefinitions,
    Conversation,
    CompactionSummary,
    Memory,
    Attachments,
    ProviderOverhead,
    ReservedOutput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetEntry {
    pub category: BudgetCategory,
    pub count: TokenCount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextManagement {
    ClientManaged,
    ProviderManaged { explanation: String },
    Unknown { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudget {
    pub snapshot: SnapshotRef,
    pub model: ModelRef,
    /// Identity of the materialized request, not just displayed history.
    pub request_id: String,
    pub categories: Vec<BudgetEntry>,
    /// Independently measured or estimated total. Categories need not be additive
    /// because providers may report inclusive accounting. No implied complete sum.
    pub total_input: TokenCount,
    pub effective_capacity: TokenCount,
    pub management: ContextManagement,
}

impl ContextBudget {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.snapshot.validate()?;
        self.model.validate()?;
        text(&self.request_id, "request_id")?;
        self.total_input.validate()?;
        self.effective_capacity.validate()?;
        if self.categories.len() != 9 {
            return Err(ContractError::InvalidField(
                "every budget category must be explicit".into(),
            ));
        }
        for (index, entry) in self.categories.iter().enumerate() {
            entry.count.validate()?;
            if self.categories[..index]
                .iter()
                .any(|old| old.category == entry.category)
            {
                return Err(ContractError::InvalidField(
                    "duplicate budget category".into(),
                ));
            }
        }
        match &self.management {
            ContextManagement::ClientManaged => Ok(()),
            ContextManagement::ProviderManaged { explanation } => {
                text(explanation, "provider management")
            }
            ContextManagement::Unknown { reason } => text(reason, "management unknown"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SummaryPurpose {
    Compact,
    SelectedRange,
    Recap,
    TransferPreparation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRange {
    pub first_id: String,
    pub last_id: String,
}

impl MessageRange {
    fn bounds(&self, snapshot: &SnapshotRef) -> Result<(usize, usize), ContractError> {
        let first = snapshot
            .message_ids
            .iter()
            .position(|id| id == &self.first_id);
        let last = snapshot
            .message_ids
            .iter()
            .position(|id| id == &self.last_id);
        match (first, last) {
            (Some(a), Some(b)) if a <= b => Ok((a, b)),
            _ => Err(ContractError::InvalidField("summary message range".into())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryRequest {
    pub request_id: String,
    pub snapshot: SnapshotRef,
    pub model: ModelRef,
    pub purpose: SummaryPurpose,
    pub focus: Option<String>,
    pub selected: MessageRange,
    pub retained: Option<MessageRange>,
    pub cancellation_token: String,
    /// Required invariant for the future summary executor, not a verified claim.
    pub preserve_tool_pairs: bool,
    /// Provenance of the requesting workflow, not generated summary content.
    pub requested_by: String,
}

impl SummaryRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.snapshot.validate()?;
        self.model.validate()?;
        text(&self.request_id, "summary request_id")?;
        text(&self.cancellation_token, "cancellation_token")?;
        text(&self.requested_by, "requested_by")?;
        if let Some(focus) = &self.focus {
            text(focus, "summary focus")?;
        }
        if !self.preserve_tool_pairs {
            return Err(ContractError::InvalidField(
                "tool pair preservation required".into(),
            ));
        }
        let (first, last) = self.selected.bounds(&self.snapshot)?;
        if let Some(retained) = &self.retained {
            let (a, b) = retained.bounds(&self.snapshot)?;
            if first <= b && a <= last {
                return Err(ContractError::InvalidField(
                    "selected and retained ranges overlap".into(),
                ));
            }
        }
        Ok(())
    }

    /// Completion admission check only. Call again under the owner's mutation lease.
    /// Cancellation token resolution and tool-pair inspection belong to that owner.
    pub fn check_completion(
        &self,
        current: &super::SessionRef,
        model: &ModelRef,
    ) -> Result<(), ContractError> {
        self.validate()?;
        self.snapshot.session.check_against(current)?;
        model.validate()?;
        if &self.model != model {
            return Err(ContractError::Inconsistent("stale summary model".into()));
        }
        Ok(())
    }
}
