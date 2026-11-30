//! Purpose: validate operation replay ordering and one terminal result per stream.
//! Invariants: Event cursors increase strictly and terminal results cannot repeat.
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
    UnsupportedVersion,
    Gap { expected: u64 },
    AfterTerminal,
    InvalidTerminal,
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
        if event.cursor != self.cursor + 1 {
            return Err(EventError::Gap {
                expected: self.cursor + 1,
            });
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
