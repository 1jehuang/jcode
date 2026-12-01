//! Purpose: pure invocation validation using a server-owned authorization snapshot.
//! Invariants: Service-owned authorization context overrides client claims.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/validate.rs
//! └── crates/jcode-protocol/src/command/contracts.rs
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/validate.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/command/native/tests.rs
//! └── crates/jcode-protocol/src/command/tests.rs
use super::*;

/// Supplied by the service, never deserialized from the invocation's capability claim.
pub struct InvocationContext<'a> {
    pub target: &'a CommandTarget,
    pub caller_identity: &'a str,
    pub capabilities: &'a [String],
    pub current_revision: Option<&'a str>,
    pub busy: bool,
    pub allow_internal: bool,
}
pub fn validate_invocation(
    invocation: &CommandInvocation,
    descriptor: &CommandDescriptor,
    context: &InvocationContext<'_>,
) -> Result<(), ErrorCode> {
    if invocation.schema_version != COMMAND_SCHEMA_VERSION
        || descriptor.schema_version != COMMAND_SCHEMA_VERSION
        || invocation.command_version != descriptor.schema_version
    {
        return Err(ErrorCode::UnsupportedVersion);
    }
    if invocation.command_id != descriptor.id {
        return Err(ErrorCode::UnknownCommand);
    }
    if invocation.target != *context.target
        || !descriptor.targets.contains(&invocation.target.kind())
    {
        return Err(ErrorCode::InvalidTarget);
    }
    if invocation.caller_identity != context.caller_identity {
        return Err(ErrorCode::Unauthorized);
    }
    if let Some(expected) = &invocation.expected_revision {
        if Some(expected.as_str()) != context.current_revision {
            return Err(ErrorCode::Conflict);
        }
    }
    let available = availability(descriptor, context.capabilities, context.allow_internal);
    if !available.callable {
        return Err(available.disabled_reason.unwrap_or(ErrorCode::Unauthorized));
    }
    if context.busy && descriptor.busy == BusyPolicy::Reject {
        return Err(ErrorCode::Busy);
    }
    if invocation
        .arguments
        .keys()
        .any(|name| !descriptor.arguments.iter().any(|s| &s.name == name))
    {
        return Err(ErrorCode::InvalidArguments);
    }
    for spec in &descriptor.arguments {
        let values = invocation
            .arguments
            .get(&spec.name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if (spec.required && values.is_empty())
            || (!spec.repeated && values.len() > 1)
            || values.iter().any(|v| !matches_kind(v, &spec.kind))
        {
            return Err(ErrorCode::InvalidArguments);
        }
    }
    if let Some(claim) = &invocation.idempotency {
        let authority = match &invocation.target {
            CommandTarget::Host { authority }
            | CommandTarget::Session { authority, .. }
            | CommandTarget::Account { authority, .. }
            | CommandTarget::Installation { authority, .. } => Some(authority),
            CommandTarget::Client { .. } => None,
        };
        if authority != Some(&claim.authority)
            || claim.key.is_empty()
            || claim.request_hash.is_empty()
        {
            return Err(ErrorCode::IdempotencyConflict);
        }
    }
    Ok(())
}
fn matches_kind(value: &ArgumentValue, kind: &ArgumentKind) -> bool {
    match (value, kind) {
        (ArgumentValue::String(_), ArgumentKind::String)
        | (ArgumentValue::Integer(_), ArgumentKind::Integer)
        | (ArgumentValue::Boolean(_), ArgumentKind::Boolean)
        | (ArgumentValue::Path(_), ArgumentKind::Path) => true,
        (ArgumentValue::Enum(value), ArgumentKind::Enum(values)) => values.contains(value),
        _ => false,
    }
}
