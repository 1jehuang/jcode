//! Purpose: Validate owning-host session identities and capture detached snapshot metadata from canonical session records.
//! Invariants: Revisions are caller-supplied equality tokens; observation and validation do not authenticate authority or implement a durable store.
//! Outbound module/file tree:
//! crates/jcode-base/src/session/ports.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session/ports/context.rs
//! ├── crates/jcode-base/src/session/ports/tests.rs
//! ├── crates/jcode-base/src/session/ports/transition.rs
//! ├── external: chrono [runtime]
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/session/ports.rs
//! ├── crates/jcode-base/src/session/ports/context.rs
//! ├── crates/jcode-base/src/session/ports/tests.rs
//! └── crates/jcode-base/src/session/ports/transition.rs

use super::Session;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

mod context;
mod transition;
pub use context::*;
pub use transition::*;
#[cfg(test)]
mod tests;

pub const CONTRACT_SCHEMA: u32 = 1;
pub const MAX_LABEL_BYTES: usize = 4096;
pub const MAX_SNAPSHOT_MESSAGES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContractError {
    InvalidField(String),
    UnsupportedSchema(u32),
    WrongAuthority,
    WrongSession,
    WrongWorkspace,
    StaleRevision {
        expected: SessionRevision,
        actual: SessionRevision,
    },
    Inconsistent(String),
}

pub(super) fn text(value: &str, field: &str) -> Result<(), ContractError> {
    if value.trim().is_empty() || value.len() > MAX_LABEL_BYTES || value.contains('\0') {
        return Err(ContractError::InvalidField(field.into()));
    }
    Ok(())
}

/// Assigned by a future owner adapter. Neither updated_at nor migration_epoch is a CAS counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRevision(pub u64);

/// Workspace identity is owner-scoped, not a path on the displaying machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRef {
    pub id: String,
    /// Informational Session.working_dir only. Never authorizes filesystem access.
    pub working_dir_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub owning_host: String,
    pub session_id: String,
    pub expected_revision: SessionRevision,
    pub workspace: WorkspaceRef,
    pub schema_version: u32,
}

impl SessionRef {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.schema_version != CONTRACT_SCHEMA {
            return Err(ContractError::UnsupportedSchema(self.schema_version));
        }
        text(&self.owning_host, "owning_host")?;
        text(&self.session_id, "session_id")?;
        text(&self.workspace.id, "workspace.id")?;
        if let Some(path) = &self.workspace.working_dir_hint {
            text(path, "workspace.working_dir_hint")?;
        }
        Ok(())
    }

    /// Compare against an adapter's current observation. This neither acquires a lease
    /// nor prevents a race after validation. The owner must recheck at its commit point.
    pub fn check_against(&self, current: &Self) -> Result<(), ContractError> {
        self.validate()?;
        current.validate()?;
        if self.owning_host != current.owning_host {
            return Err(ContractError::WrongAuthority);
        }
        if self.session_id != current.session_id {
            return Err(ContractError::WrongSession);
        }
        if self.workspace.id != current.workspace.id {
            return Err(ContractError::WrongWorkspace);
        }
        if self.expected_revision != current.expected_revision {
            return Err(ContractError::StaleRevision {
                expected: self.expected_revision,
                actual: current.expected_revision,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotSelection {
    FullStoredHistory,
    VisibleConversation,
    PersistedHistory,
    /// Zero-based rendered assistant reply ordinal, not stored message index.
    AssistantReply {
        ordinal: u32,
    },
    /// Inclusive stable StoredMessage.id bounds. Pair safety requires owner validation.
    MessageRange {
        first_id: String,
        last_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotProvenance {
    pub parent_session_id: Option<String>,
    pub source_updated_at: DateTime<Utc>,
    pub migration_epoch: u64,
    pub includes_compaction: bool,
    pub omissions: Vec<String>,
}

/// Owned metadata only, with no live Session handle, storage path or mutable cache.
/// The adapter must retain the referenced content or report that it has expired.
/// Content integrity and immutable storage are not implemented by this DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    pub session: SessionRef,
    pub snapshot_id: String,
    pub selection: SnapshotSelection,
    pub message_ids: Vec<String>,
    pub provenance: SnapshotProvenance,
}

impl SnapshotRef {
    /// Copies actual session metadata. Host, workspace identity, revision and snapshot
    /// ID must come from an owner adapter because Session does not store them.
    /// FullStoredHistory describes Session.messages, not provider request reconstruction.
    pub fn from_session(
        session: &Session,
        mut reference: SessionRef,
        snapshot_id: String,
    ) -> Result<Self, ContractError> {
        reference.workspace.working_dir_hint = session.working_dir.clone();
        reference.validate()?;
        if reference.session_id != session.id {
            return Err(ContractError::WrongSession);
        }
        let snapshot = Self {
            session: reference,
            snapshot_id,
            selection: SnapshotSelection::FullStoredHistory,
            message_ids: session.messages.iter().map(|m| m.id.clone()).collect(),
            provenance: SnapshotProvenance {
                parent_session_id: session.parent_id.clone(),
                source_updated_at: session.updated_at,
                migration_epoch: session.migration_epoch,
                includes_compaction: session.compaction.is_some(),
                omissions: Vec::new(),
            },
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub fn validate(&self) -> Result<(), ContractError> {
        self.session.validate()?;
        text(&self.snapshot_id, "snapshot_id")?;
        if self.message_ids.len() > MAX_SNAPSHOT_MESSAGES || self.provenance.omissions.len() > 128 {
            return Err(ContractError::InvalidField("snapshot bounds".into()));
        }
        let mut seen = std::collections::HashSet::new();
        for id in &self.message_ids {
            text(id, "message_id")?;
            if !seen.insert(id) {
                return Err(ContractError::InvalidField("duplicate message_id".into()));
            }
        }
        for omission in &self.provenance.omissions {
            text(omission, "omission")?;
        }
        if let Some(parent) = &self.provenance.parent_session_id {
            text(parent, "parent_session_id")?;
        }
        if let SnapshotSelection::MessageRange { first_id, last_id } = &self.selection {
            let first = self.message_ids.iter().position(|id| id == first_id);
            let last = self.message_ids.iter().position(|id| id == last_id);
            if !matches!((first, last), (Some(a), Some(b)) if a <= b) {
                return Err(ContractError::InvalidField("message range".into()));
            }
        }
        Ok(())
    }
}
