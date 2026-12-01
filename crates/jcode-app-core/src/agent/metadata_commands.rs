//! Purpose: Dispatch typed metadata changes without exposing the Agent's mutable session.
//! Invariants: Callers hold the canonical Agent lock and supply server-owned admission context.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/agent/metadata_commands.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! └── crates/jcode-protocol/src/command/mod.rs
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/agent/metadata_commands.rs
//! ├── crates/jcode-app-core/src/agent/status.rs
//! └── crates/jcode-app-core/src/server/session_metadata.rs

use crate::agent::Agent;
use crate::protocol::command::{CommandInvocation, CommandOutcome};
use crate::session_commands::{self, MetadataAuthorityContext};

impl Agent {
    pub(crate) fn metadata_command_revision(&self) -> String {
        session_commands::metadata_revision(&self.session)
    }

    pub(crate) fn execute_metadata_command(
        &mut self,
        invocation: &CommandInvocation,
        trusted: &MetadataAuthorityContext<'_>,
    ) -> CommandOutcome {
        session_commands::execute_metadata(&mut self.session, invocation, trusted)
    }
}
