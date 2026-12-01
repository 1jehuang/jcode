//! Purpose: Expose typed session metadata, lookup and transcript export descriptors and handlers without migrating legacy aliases or clients.
//! Invariants: Descriptors are internal, caller admission remains required, and this facade performs no independent authorization or persistence.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/destination.rs
//! ├── crates/jcode-app-core/src/session_commands/export.rs
//! ├── crates/jcode-app-core/src/session_commands/lookup.rs
//! ├── crates/jcode-app-core/src/session_commands/metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/service_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/services.rs
//! ├── crates/jcode-app-core/src/session_commands/tests.rs
//! └── crates/jcode-protocol/src/command/mod.rs
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/agent/metadata_commands.rs
//! ├── crates/jcode-app-core/src/lib.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/session_metadata.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle_tests/session_services.rs
//! ├── crates/jcode-app-core/src/server/session_metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/metadata.rs
//! ├── crates/jcode-app-core/src/session_commands/service_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/services.rs
//! └── crates/jcode-app-core/src/session_commands/tests.rs

mod compaction;
mod destination;
mod export;
mod lookup;
mod metadata;
mod services;
use crate::protocol::command::*;
#[cfg(test)]
pub(crate) use compaction::test_compact_context;
pub use compaction::{
    COMPACT_CAPABILITY, CONTEXT_COMPACT, CompactIntent, MAX_FOCUS_CHARS, RequestedThreshold,
    ThresholdBudget, compact_invocation, compact_notice, compact_status_lines,
    compaction_descriptors, compaction_revision, execute_compact, parse_compact_text,
    parse_threshold, request_budget,
};
pub use export::{ExportFormat, ExportSelection, ExportSnapshot, render, transcript_revision};
pub use lookup::{LookupCandidate, LookupOutcome, lookup_session, sanitize_title};
pub use metadata::{MetadataAuthorityContext, execute_metadata, metadata_revision};
pub use services::{
    EXPORT_CAPABILITY, LOOKUP_CAPABILITY, PreparedExport, SESSION_LOOKUP, TRANSCRIPT_EXPORT,
    commit_export, execute_lookup, prepare_export, service_descriptors,
};

pub const METADATA_CAPABILITY: &str = "session.metadata.write";
pub const BOOKMARK_SET: &str = "jcode.session.bookmark.set";
pub const BOOKMARK_CLEAR: &str = "jcode.session.bookmark.clear";
pub const TITLE_SET: &str = "jcode.session.title.set";
pub const TITLE_CLEAR: &str = "jcode.session.title.clear";

/// Structured spellings intentionally do not claim legacy /save or /rename aliases.
pub fn metadata_descriptors() -> Vec<CommandDescriptor> {
    [
        (
            BOOKMARK_SET,
            "/session bookmark set",
            Some(("label", false)),
        ),
        (BOOKMARK_CLEAR, "/session bookmark clear", None),
        (TITLE_SET, "/session title set", Some(("title", true))),
        (TITLE_CLEAR, "/session title clear", None),
    ]
    .into_iter()
    .map(|(id, canonical, argument)| CommandDescriptor {
        schema_version: COMMAND_SCHEMA_VERSION,
        id: CommandId(id.into()),
        owner: "session.metadata".into(),
        handler: "session_commands.execute_metadata".into(),
        canonical: canonical.into(),
        aliases: vec![],
        arguments: argument
            .into_iter()
            .map(|(name, required)| ArgumentSpec {
                name: name.into(),
                kind: ArgumentKind::String,
                required,
                repeated: false,
            })
            .collect(),
        visibility: Visibility::Internal,
        effect: EffectClass::Mutation,
        targets: vec![TargetKind::Session],
        setting_scopes: vec![SettingScope::Session],
        // Caller has already acquired the owning live session lock. There is no queue.
        busy: BusyPolicy::Immediate,
        cancellation: CancellationModel::None,
        required_capabilities: vec![METADATA_CAPABILITY.into()],
        help_key: format!("{id}.help"),
        error_schema: "command.error.v1".into(),
        compatibility: CompatibilityDisposition::Harmonized,
    })
    .collect()
}

pub fn metadata_catalog() -> Result<CommandCatalog, CatalogError> {
    CommandCatalog::new(metadata_descriptors())
}

#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod tests;
