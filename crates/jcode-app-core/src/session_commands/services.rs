//! Purpose: Typed descriptors and admission for read-only session lookup and transcript export over trusted owner context.
//! Invariants: Authority, caller, scope and capabilities come only from the trusted context; client claims are compared, never granted; export captures under the caller's session lock and writes only under the trusted destination root.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/services.rs
//! ├── crates/jcode-app-core/src/session_commands/destination.rs
//! ├── crates/jcode-app-core/src/session_commands/export.rs
//! ├── crates/jcode-app-core/src/session_commands/lookup.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── external: chrono [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/services.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! └── crates/jcode-app-core/src/session_commands/service_tests.rs

use super::destination::{DestinationError, write_create_new};
use super::export::{ExportFormat, ExportSelection, ExportSnapshot, render, transcript_revision};
use super::lookup::{LookupOutcome, lookup_session};
use super::*;
use crate::session::Session;
use std::path::Path;

pub const LOOKUP_CAPABILITY: &str = "session.lookup.read";
pub const EXPORT_CAPABILITY: &str = "session.transcript.export";
pub const SESSION_LOOKUP: &str = "jcode.session.lookup";
pub const TRANSCRIPT_EXPORT: &str = "jcode.session.transcript.export";

fn argument(name: &str, kind: ArgumentKind, required: bool) -> ArgumentSpec {
    ArgumentSpec {
        name: name.into(),
        kind,
        required,
        repeated: false,
    }
}

/// Internal structured spellings only; no legacy alias such as /transcript is claimed.
pub fn service_descriptors() -> Vec<CommandDescriptor> {
    let lookup = (
        SESSION_LOOKUP,
        "/session lookup",
        vec![argument("query", ArgumentKind::String, true)],
        EffectClass::ReadOnly,
        TargetKind::Host,
        LOOKUP_CAPABILITY,
    );
    let formats = ArgumentKind::Enum(vec!["markdown".into(), "text".into()]);
    let export = (
        TRANSCRIPT_EXPORT,
        "/session export",
        vec![
            argument("format", formats, false),
            argument("reply", ArgumentKind::Integer, false),
            argument("file_name", ArgumentKind::String, false),
        ],
        EffectClass::External,
        TargetKind::Session,
        EXPORT_CAPABILITY,
    );
    [lookup, export]
        .into_iter()
        .map(
            |(id, canonical, arguments, effect, target, capability)| CommandDescriptor {
                schema_version: COMMAND_SCHEMA_VERSION,
                id: CommandId(id.into()),
                owner: "session.services".into(),
                handler: "session_commands.services".into(),
                canonical: canonical.into(),
                aliases: vec![],
                arguments,
                visibility: Visibility::Internal,
                effect,
                targets: vec![target],
                setting_scopes: vec![],
                busy: BusyPolicy::Immediate,
                cancellation: CancellationModel::None,
                required_capabilities: vec![capability.into()],
                help_key: format!("{id}.help"),
                error_schema: "command.error.v1".into(),
                compatibility: CompatibilityDisposition::Harmonized,
            },
        )
        .collect()
}

pub(super) fn error(
    code: ErrorCode,
    key: &str,
    retry: RetryGuidance,
    target: &CommandTarget,
    scope: &str,
) -> CommandError {
    CommandError {
        code,
        message_key: key.into(),
        retry,
        target: Some(target.clone()),
        scope: Some(scope.into()),
        committed_effects: vec![],
        recovery: None,
        detail: None,
    }
}

/// Shared admission: closed descriptor set, trusted scope/caller, protocol
/// validation against trusted capabilities and no idempotency promise.
pub(super) fn admit(
    invocation: &CommandInvocation,
    descriptors: Vec<CommandDescriptor>,
    command: &str,
    trusted: &MetadataAuthorityContext<'_>,
    target: &CommandTarget,
    revision: Option<&str>,
) -> Result<CommandDescriptor, CommandOutcome> {
    let reject = |code, key: &str| {
        error(
            code,
            key,
            RetryGuidance::Never,
            target,
            trusted.request_scope,
        )
    };
    let descriptor = descriptors
        .into_iter()
        .find(|d| d.id.0 == command && d.id == invocation.command_id)
        .ok_or_else(|| CommandOutcome::Rejected {
            error: reject(ErrorCode::UnknownCommand, "command.unknown"),
        })?;
    if invocation.request_scope != trusted.request_scope || trusted.caller_identity.is_empty() {
        return Err(CommandOutcome::Rejected {
            error: reject(ErrorCode::Unauthorized, "command.unauthorized"),
        });
    }
    let context = InvocationContext {
        target,
        caller_identity: trusted.caller_identity,
        capabilities: trusted.capabilities,
        current_revision: revision,
        busy: false,
        allow_internal: true,
    };
    match validate_invocation(invocation, &descriptor, &context) {
        Ok(()) if invocation.idempotency.is_some() => Err(CommandOutcome::Unsupported {
            error: error(
                ErrorCode::UnsupportedCapability,
                "command.session.idempotency_unavailable",
                RetryGuidance::AfterReconciliation,
                target,
                trusted.request_scope,
            ),
        }),
        Ok(()) => Ok(descriptor),
        Err(ErrorCode::Conflict) => Err(CommandOutcome::Conflict {
            error: error(
                ErrorCode::Conflict,
                "command.session.revision_changed",
                RetryGuidance::AfterRefresh,
                target,
                trusted.request_scope,
            ),
        }),
        Err(code) => Err(CommandOutcome::Rejected {
            error: reject(code, "command.session.rejected"),
        }),
    }
}

fn single<'a>(invocation: &'a CommandInvocation, name: &str) -> Option<&'a ArgumentValue> {
    invocation.arguments.get(name).and_then(|v| v.first())
}

/// Read-only host lookup. Blocking filesystem work: run off async executors.
pub fn execute_lookup(
    invocation: &CommandInvocation,
    trusted: &MetadataAuthorityContext<'_>,
) -> CommandOutcome {
    let target = CommandTarget::Host {
        authority: trusted.owning_authority.clone(),
    };
    if let Err(outcome) = admit(
        invocation,
        service_descriptors(),
        SESSION_LOOKUP,
        trusted,
        &target,
        None,
    ) {
        return outcome;
    }
    let Some(ArgumentValue::String(query)) = single(invocation, "query") else {
        unreachable!("validated required string argument");
    };
    let fail = |code, key: &str, retry| CommandOutcome::Rejected {
        error: error(code, key, retry, &target, trusted.request_scope),
    };
    match lookup_session(query) {
        Err(_) => CommandOutcome::Failed {
            error: error(
                ErrorCode::Internal,
                "command.session.lookup.unavailable",
                RetryGuidance::AfterRefresh,
                &target,
                trusted.request_scope,
            ),
        },
        Ok(LookupOutcome::InvalidQuery) => fail(
            ErrorCode::InvalidArguments,
            "command.session.lookup.invalid_query",
            RetryGuidance::Never,
        ),
        Ok(LookupOutcome::NotFound { skipped }) => fail(
            ErrorCode::NotFound,
            if skipped > 0 {
                "command.session.lookup.not_found_incomplete"
            } else {
                "command.session.lookup.not_found"
            },
            RetryGuidance::AfterRefresh,
        ),
        Ok(found) => CommandOutcome::Completed {
            data: serde_json::to_value(found).expect("lookup outcome serializes"),
            receipts: vec![],
            display_key: "command.session.lookup.result".into(),
        },
    }
}

/// Snapshot taken while the caller holds the session lock; holds no borrow.
pub struct PreparedExport {
    receipt_id: String,
    target: CommandTarget,
    scope: String,
    snapshot: ExportSnapshot,
    format: ExportFormat,
    file_name: Option<String>,
}

pub fn prepare_export(
    session: &Session,
    invocation: &CommandInvocation,
    trusted: &MetadataAuthorityContext<'_>,
) -> Result<PreparedExport, CommandOutcome> {
    let target = CommandTarget::Session {
        authority: trusted.owning_authority.clone(),
        session: SessionId(session.id.clone()),
    };
    let revision = transcript_revision(session);
    admit(
        invocation,
        service_descriptors(),
        TRANSCRIPT_EXPORT,
        trusted,
        &target,
        Some(&revision),
    )?;
    let invalid = |key: &str| CommandOutcome::Rejected {
        error: error(
            ErrorCode::InvalidArguments,
            key,
            RetryGuidance::Never,
            &target,
            trusted.request_scope,
        ),
    };
    let format = match single(invocation, "format") {
        Some(ArgumentValue::Enum(value)) if value == "text" => ExportFormat::Text,
        _ => ExportFormat::Markdown,
    };
    let selection = match single(invocation, "reply") {
        None => ExportSelection::All,
        Some(ArgumentValue::Integer(n)) if *n >= 1 => ExportSelection::LatestReply(*n as usize),
        Some(_) => return Err(invalid("command.session.export.invalid_reply")),
    };
    let file_name = match single(invocation, "file_name") {
        None => None,
        Some(ArgumentValue::String(name)) if super::destination::valid_file_name(name) => {
            Some(name.clone())
        }
        Some(_) => return Err(invalid("command.session.export.invalid_file_name")),
    };
    let snapshot =
        ExportSnapshot::capture(session, selection).ok_or_else(|| CommandOutcome::Rejected {
            error: error(
                ErrorCode::NotFound,
                "command.session.export.reply_not_found",
                RetryGuidance::AfterRefresh,
                &target,
                trusted.request_scope,
            ),
        })?;
    Ok(PreparedExport {
        receipt_id: format!("export:{}", invocation.invocation_id.0),
        target,
        scope: trusted.request_scope.into(),
        snapshot,
        format,
        file_name,
    })
}

/// Renders and writes after the session lock is released. `root` is the trusted
/// destination authority. Blocking filesystem work: run off async executors.
pub fn commit_export(prepared: PreparedExport, root: &Path) -> CommandOutcome {
    let PreparedExport {
        receipt_id,
        target,
        scope,
        snapshot,
        format,
        file_name,
    } = prepared;
    let text = render(&snapshot, format);
    let name = file_name.unwrap_or_else(|| {
        format!(
            "{}-{}.{}",
            snapshot.session_id,
            chrono::Utc::now().timestamp_millis(),
            format.extension()
        )
    });
    let fail = |outcome: fn(CommandError) -> CommandOutcome, code, key: &str, retry| {
        outcome(error(code, key, retry, &target, &scope))
    };
    match write_create_new(root, &name, text.as_bytes()) {
        Ok(path) => CommandOutcome::Completed {
            data: serde_json::json!({
                "scope": "runtime host",
                "path": path,
                "bytes": text.len(),
                "rows": snapshot.rows.len(),
                "revision": snapshot.revision,
            }),
            receipts: vec![EffectReceipt {
                receipt_id,
                target: target.clone(),
                revision: Some(snapshot.revision),
                committed_effects: vec![TRANSCRIPT_EXPORT.into()],
                durable: false,
            }],
            display_key: "command.session.export.created".into(),
        },
        Err(DestinationError::Exists) => fail(
            |error| CommandOutcome::Conflict { error },
            ErrorCode::Conflict,
            "command.session.export.destination_exists",
            RetryGuidance::Never,
        ),
        Err(DestinationError::InvalidName) => fail(
            |error| CommandOutcome::Rejected { error },
            ErrorCode::InvalidArguments,
            "command.session.export.invalid_file_name",
            RetryGuidance::Never,
        ),
        // Never expose raw filesystem diagnostics to the client.
        Err(DestinationError::Unavailable) => fail(
            |error| CommandOutcome::Failed { error },
            ErrorCode::Internal,
            "command.session.export.write_failed",
            RetryGuidance::AfterReconciliation,
        ),
    }
}
