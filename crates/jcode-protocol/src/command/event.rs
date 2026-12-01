//! Purpose: Validate operation replay ordering, recovery snapshots, authority binding and terminal receipts.
//! Invariants: Event cursors increase strictly; snapshots bind exact authority/operation/cursor and terminal results cannot repeat.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/event.rs
//! └── crates/jcode-protocol/src/command/contracts.rs
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/event.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! └── crates/jcode-protocol/src/command/tests.rs
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventError {
    WrongOperation,
    WrongAuthority,
    UnsupportedVersion,
    Gap { expected: u64 },
    AfterTerminal,
    InvalidTerminal,
    InvalidSnapshot,
}
#[derive(Debug, Clone)]
pub struct OperationCursor {
    operation_id: OperationId,
    cursor: u64,
    terminal: bool,
}
impl OperationCursor {
    pub fn new(operation_id: OperationId, cursor: u64, terminal: bool) -> Self {
        Self {
            operation_id,
            cursor,
            terminal,
        }
    }
    /// Recover only the operation requested from the expected owning authority.
    /// Authentication and authorization of the snapshot remain the transport owner's job.
    pub fn from_snapshot(
        authority: &AuthorityId,
        operation_id: &OperationId,
        snapshot: &OperationSnapshot,
    ) -> Result<Self, EventError> {
        if snapshot.handle.authority != *authority {
            return Err(EventError::WrongAuthority);
        }
        if snapshot.handle.operation_id != *operation_id {
            return Err(EventError::WrongOperation);
        }
        validate_operation_snapshot(snapshot)?;
        Ok(Self::new(
            operation_id.clone(),
            snapshot.handle.cursor,
            snapshot.terminal.is_some(),
        ))
    }
    /// Returns false for an already observed cursor. Gaps require snapshot recovery.
    pub fn accept(&mut self, event: &OperationEvent) -> Result<bool, EventError> {
        if event.schema_version != COMMAND_SCHEMA_VERSION {
            return Err(EventError::UnsupportedVersion);
        }
        if event.operation_id != self.operation_id {
            return Err(EventError::WrongOperation);
        }
        if event.cursor <= self.cursor {
            return Ok(false);
        }
        if self.terminal {
            return Err(EventError::AfterTerminal);
        }
        let expected = self.cursor.checked_add(1).ok_or(EventError::Gap {
            expected: self.cursor,
        })?;
        if event.cursor != expected {
            return Err(EventError::Gap { expected });
        }
        if let OperationEventBody::Terminal { outcome } = &event.body {
            if !outcome.is_terminal() {
                return Err(EventError::InvalidTerminal);
            }
            self.terminal = true;
        }
        self.cursor = event.cursor;
        Ok(true)
    }
}

/// Validate a recovery snapshot before a client advances its durable operation cursor.
/// The latest event must belong to the handle and represent its exact cursor; terminal
/// event and snapshot receipts must agree so recovery cannot silently change an outcome.
pub fn validate_operation_snapshot(snapshot: &OperationSnapshot) -> Result<(), EventError> {
    if snapshot.handle.schema_version != COMMAND_SCHEMA_VERSION {
        return Err(EventError::UnsupportedVersion);
    }
    match (&snapshot.latest, &snapshot.terminal) {
        (Some(event), terminal) => {
            if event.schema_version != COMMAND_SCHEMA_VERSION {
                return Err(EventError::UnsupportedVersion);
            }
            if event.operation_id != snapshot.handle.operation_id
                || event.cursor != snapshot.handle.cursor
            {
                return Err(EventError::InvalidSnapshot);
            }
            match (&event.body, terminal) {
                (OperationEventBody::Terminal { outcome }, Some(receipt))
                    if outcome.is_terminal() && outcome == receipt => {}
                (OperationEventBody::Terminal { .. }, _) | (_, Some(_)) => {
                    return Err(EventError::InvalidSnapshot);
                }
                _ => {}
            }
        }
        (None, Some(_)) => return Err(EventError::InvalidSnapshot),
        (None, None) if snapshot.handle.cursor != 0 => {
            return Err(EventError::InvalidSnapshot);
        }
        (None, None) => {}
    }
    Ok(())
}
