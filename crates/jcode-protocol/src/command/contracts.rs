//! Purpose: wire-safe command identity, authority, availability and lifecycle DTOs.
//! Invariants: Contracts carry no effects or credentials.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/contracts.rs
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/contracts.rs
//! ├── crates/jcode-protocol/src/command/catalog.rs
//! ├── crates/jcode-protocol/src/command/event.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/command/native.rs
//! ├── crates/jcode-protocol/src/command/native/tests.rs
//! ├── crates/jcode-protocol/src/command/parse.rs
//! ├── crates/jcode-protocol/src/command/tests.rs
//! └── crates/jcode-protocol/src/command/validate.rs

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

macro_rules! string_id {
    ($($name:ident),+ $(,)?) => {$ (
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
    )+};
}
string_id!(
    CommandId,
    InvocationId,
    OperationId,
    AuthorityId,
    SessionId,
    AccountId
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Public,
    Hidden,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    ReadOnly,
    Presentation,
    Mutation,
    StartsTurn,
    External,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Client,
    Host,
    Session,
    Account,
    Installation,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingScope {
    Client,
    Session,
    Workspace,
    Account,
    Host,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyPolicy {
    Immediate,
    Reject,
    QueueAfterTurn,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationModel {
    None,
    BeforeEffect,
    Cooperative,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityDisposition {
    Harmonized,
    LegacyOnly,
    MigrationPending,
    Removed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgumentKind {
    String,
    Integer,
    Boolean,
    Path,
    Enum(Vec<String>),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgumentSpec {
    pub name: String,
    pub kind: ArgumentKind,
    pub required: bool,
    pub repeated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandDescriptor {
    pub schema_version: u16,
    pub id: CommandId,
    /// Owner and handler keys identify domain responsibility, never executable code.
    pub owner: String,
    pub handler: String,
    /// Spellings include the leading slash and may include spaces for skills.
    pub canonical: String,
    pub aliases: Vec<String>,
    pub arguments: Vec<ArgumentSpec>,
    pub visibility: Visibility,
    pub effect: EffectClass,
    pub targets: Vec<TargetKind>,
    pub setting_scopes: Vec<SettingScope>,
    pub busy: BusyPolicy,
    pub cancellation: CancellationModel,
    pub required_capabilities: Vec<String>,
    pub help_key: String,
    pub error_schema: String,
    pub compatibility: CompatibilityDisposition,
}

/// Authority is explicit. Session and account identities cannot be used as paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommandTarget {
    Client {
        client_id: String,
    },
    Host {
        authority: AuthorityId,
    },
    Session {
        authority: AuthorityId,
        session: SessionId,
    },
    Account {
        authority: AuthorityId,
        account: AccountId,
    },
    Installation {
        authority: AuthorityId,
        installation_id: String,
    },
}
impl CommandTarget {
    pub fn kind(&self) -> TargetKind {
        match self {
            Self::Client { .. } => TargetKind::Client,
            Self::Host { .. } => TargetKind::Host,
            Self::Session { .. } => TargetKind::Session,
            Self::Account { .. } => TargetKind::Account,
            Self::Installation { .. } => TargetKind::Installation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ArgumentValue {
    String(String),
    Integer(i64),
    Boolean(bool),
    Path(String),
    Enum(String),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInvocation {
    pub schema_version: u16,
    pub invocation_id: InvocationId,
    pub command_id: CommandId,
    pub command_version: u16,
    pub arguments: BTreeMap<String, Vec<ArgumentValue>>,
    pub target: CommandTarget,
    pub expected_revision: Option<String>,
    pub caller_identity: String,
    pub capabilities: Vec<String>,
    pub request_scope: String,
    pub idempotency: Option<IdempotencyClaim>,
}
/// Storage owners must scope keys to authority/caller and compare the request hash.
/// Expired receipts require lookup/reconciliation, never automatic mutation replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotencyClaim {
    pub key: String,
    pub request_hash: String,
    pub authority: AuthorityId,
    pub retained_until_unix_ms: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Availability {
    pub visible: bool,
    pub callable: bool,
    pub disabled_reason: Option<ErrorCode>,
    pub unsupported_capabilities: Vec<String>,
    /// A localization key, not raw authorization or credential diagnostics.
    pub explanation_key: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArguments,
    UnknownCommand,
    UnsupportedVersion,
    UnsupportedCapability,
    InvalidTarget,
    Unauthorized,
    Busy,
    Conflict,
    IdempotencyConflict,
    CursorExpired,
    Cancelled,
    NotFound,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryGuidance {
    Never,
    AfterRefresh,
    AfterReconciliation,
    SafeWithSameKey,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectReceipt {
    pub receipt_id: String,
    pub target: CommandTarget,
    pub revision: Option<String>,
    pub committed_effects: Vec<String>,
    pub durable: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandError {
    pub code: ErrorCode,
    pub message_key: String,
    pub retry: RetryGuidance,
    pub target: Option<CommandTarget>,
    pub scope: Option<String>,
    pub committed_effects: Vec<EffectReceipt>,
    pub recovery: Option<OperationHandle>,
    /// Service-specific facts the user needs to act, such as why nothing was
    /// applied. Never credentials or authorization diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationState {
    NotCancellable,
    Requested,
    AcknowledgedBeforeEffect,
    Cooperative,
    TooLate,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationHandle {
    pub schema_version: u16,
    pub authority: AuthorityId,
    pub operation_id: OperationId,
    pub cursor: u64,
    pub cancellation: CancellationState,
    pub lookup_key: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommandOutcome {
    Completed {
        data: serde_json::Value,
        receipts: Vec<EffectReceipt>,
        display_key: String,
    },
    Accepted {
        operation: OperationHandle,
        display_key: String,
    },
    CancelledBeforeEffect {
        display_key: String,
    },
    PartiallyApplied {
        receipts: Vec<EffectReceipt>,
        error: CommandError,
    },
    Conflict {
        error: CommandError,
    },
    Unsupported {
        error: CommandError,
    },
    Rejected {
        error: CommandError,
    },
    Failed {
        error: CommandError,
    },
}
impl CommandOutcome {
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Accepted { .. })
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationEvent {
    pub schema_version: u16,
    pub operation_id: OperationId,
    /// Strictly increasing per operation. Replays retain the original cursor.
    pub cursor: u64,
    pub body: OperationEventBody,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperationEventBody {
    Progress {
        completed: u64,
        total: Option<u64>,
        message_key: String,
    },
    Cancellation {
        state: CancellationState,
    },
    Terminal {
        outcome: CommandOutcome,
    },
}
/// Cursor expiry returns this snapshot instead of silently skipping missing events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationSnapshot {
    pub handle: OperationHandle,
    pub latest: Option<OperationEvent>,
    pub terminal: Option<CommandOutcome>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleIntent {
    DetachClient,
    ExitClient,
    StopOwnedWorkAndExit,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleReceipt {
    pub intent: LifecycleIntent,
    pub client_id: String,
    pub retained_operations: Vec<OperationHandle>,
    pub stopped_operations: Vec<OperationId>,
}
