//! Purpose: versioned command contracts and pure catalog/parsing shared by adapters.
//! Invariants: The facade has no application state or execution dependencies.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/command/catalog.rs
//! ├── crates/jcode-protocol/src/command/contracts.rs
//! ├── crates/jcode-protocol/src/command/event.rs
//! ├── crates/jcode-protocol/src/command/legacy.rs
//! ├── crates/jcode-protocol/src/command/native.rs
//! ├── crates/jcode-protocol/src/command/parse.rs
//! ├── crates/jcode-protocol/src/command/tests.rs
//! └── crates/jcode-protocol/src/command/validate.rs
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-app-core/src/agent/metadata_commands.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/session_metadata.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/session_services.rs
//! ├── crates/jcode-app-core/src/server/session_metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/service_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/services.rs
//! └── crates/jcode-protocol/src/lib.rs

mod catalog;
mod contracts;
mod event;
pub use event::*;
pub mod legacy;
pub mod native;
mod parse;
mod validate;
pub use catalog::*;
pub use contracts::*;
pub use parse::*;
pub use validate::*;

pub const COMMAND_SCHEMA_VERSION: u16 = 1;

#[cfg(test)]
mod tests;
