//! Purpose: Typed compaction command with disjoint mode, threshold and focus grammar, model-relative threshold budgets and actual request-budget accounting over the existing CompactionManager.
//! Invariants: Admission reuses the trusted session-service context; a model switch or applied compaction changes the revision; providers without compaction and unwired focus or threshold overrides return Unsupported; a failed summary never advances the compacted view; retention uses the manager's tool-pair-safe cutoff.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/services.rs
//! ├── crates/jcode-base/src/compaction.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/provider/mod.rs
//! ├── crates/jcode-config-types/src/lib.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction_tests.rs
//! └── crates/jcode-app-core/src/session_commands/mod.rs

use super::services::{admit, error};
use super::*;
use crate::compaction::{CRITICAL_THRESHOLD, CompactionManager, MANUAL_COMPACT_MIN_THRESHOLD};
use crate::config::CompactionMode;
use crate::message::Message;
use crate::provider::Provider;
use std::sync::Arc;

pub const COMPACT_CAPABILITY: &str = "session.context.compact";
pub const CONTEXT_COMPACT: &str = "jcode.session.context.compact";

/// `mode`, `threshold` and `focus` are separate arguments; at most one may be
/// given, so a focus text can never be read as a mode or threshold.
pub fn compaction_descriptors() -> Vec<CommandDescriptor> {
    let arg = |name: &str, kind| ArgumentSpec {
        name: name.into(),
        kind,
        required: false,
        repeated: false,
    };
    let modes = ["status", "reactive", "proactive", "semantic"];
    vec![CommandDescriptor {
        schema_version: COMMAND_SCHEMA_VERSION,
        id: CommandId(CONTEXT_COMPACT.into()),
        owner: "session.services".into(),
        handler: "session_commands.compaction".into(),
        canonical: "/session compact".into(),
        aliases: vec![],
        arguments: vec![
            arg(
                "mode",
                ArgumentKind::Enum(modes.iter().map(|m| (*m).into()).collect()),
            ),
            arg("threshold", ArgumentKind::String),
            arg("focus", ArgumentKind::String),
        ],
        visibility: Visibility::Internal,
        effect: EffectClass::Mutation,
        targets: vec![TargetKind::Session],
        setting_scopes: vec![SettingScope::Session],
        busy: BusyPolicy::Immediate,
        cancellation: CancellationModel::None,
        required_capabilities: vec![COMPACT_CAPABILITY.into()],
        help_key: format!("{CONTEXT_COMPACT}.help"),
        error_schema: "command.error.v1".into(),
        compatibility: CompatibilityDisposition::Harmonized,
    }]
}

/// Requested threshold as the user wrote it, kept apart from its effective value.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RequestedThreshold {
    Fraction(f32),
    Tokens(usize),
}

/// Threshold grammar: `NN%` (1..=100), `N`, `Nk` or `Nm` tokens. Nothing else.
pub fn parse_threshold(text: &str) -> Option<RequestedThreshold> {
    let t = text.trim().to_ascii_lowercase();
    if let Some(pct) = t.strip_suffix('%') {
        let value: f32 = pct.trim().parse().ok()?;
        return (value > 0.0 && value <= 100.0)
            .then(|| RequestedThreshold::Fraction(value / 100.0));
    }
    let (digits, scale) = match t.as_bytes().last()? {
        b'k' => (&t[..t.len() - 1], 1_000),
        b'm' => (&t[..t.len() - 1], 1_000_000),
        _ => (t.as_str(), 1),
    };
    let value: usize = digits.parse().ok()?;
    let tokens = value.checked_mul(scale)?;
    (tokens > 0).then_some(RequestedThreshold::Tokens(tokens))
}

/// Requested and effective thresholds for one context limit. Rebuild with
/// `for_model` whenever the model (and so the context limit) changes.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct ThresholdBudget {
    pub requested: RequestedThreshold,
    pub context_limit: usize,
    pub effective_tokens: usize,
    pub clamped: bool,
}

impl ThresholdBudget {
    pub fn new(requested: RequestedThreshold, context_limit: usize) -> Self {
        let floor = (context_limit as f32 * MANUAL_COMPACT_MIN_THRESHOLD) as usize;
        let ceiling = (context_limit as f32 * CRITICAL_THRESHOLD) as usize;
        let raw = match requested {
            RequestedThreshold::Fraction(f) => (context_limit as f32 * f) as usize,
            RequestedThreshold::Tokens(t) => t,
        };
        let effective_tokens = raw.clamp(floor, ceiling.max(floor));
        Self {
            requested,
            context_limit,
            effective_tokens,
            clamped: effective_tokens != raw,
        }
    }

    pub fn for_model(&self, context_limit: usize) -> Self {
        Self::new(self.requested, context_limit)
    }
}

/// Actual request budget: what the next request sends, from the manager's view.
pub fn request_budget(manager: &CompactionManager, messages: &[Message]) -> serde_json::Value {
    let stats = manager.stats_with(messages);
    serde_json::json!({
        "context_limit": manager.token_budget(),
        "effective_tokens": stats.effective_tokens,
        "estimated_tokens": stats.token_estimate,
        "usage": stats.context_usage,
        "active_messages": stats.active_messages,
        "compacted_messages": manager.compacted_count(),
        "has_summary": stats.has_summary,
        "compacting": stats.is_compacting,
    })
}

/// Binds an invocation to this session, compaction state and model; a model
/// switch or applied compaction makes an older `expected_revision` conflict.
pub fn compaction_revision(session_id: &str, manager: &CompactionManager, model: &str) -> String {
    format!(
        "compaction-v1:{session_id}:{}:{model}",
        manager.compacted_count()
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum CompactIntent {
    Run { focus: Option<String> },
    ModeStatus,
    SetMode(CompactionMode),
    SetThreshold(RequestedThreshold),
}

/// Legacy slash text after `/compact`. Unknown words are rejected, never
/// treated as focus text; focus needs the explicit `focus` keyword.
pub fn parse_compact_text(rest: &str) -> Result<CompactIntent, &'static str> {
    let rest = rest.trim();
    let (head, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let tail = tail.trim();
    match head {
        "" => Ok(CompactIntent::Run { focus: None }),
        "mode" if tail.is_empty() || tail == "status" => Ok(CompactIntent::ModeStatus),
        "mode" => CompactionMode::parse(tail)
            .map(CompactIntent::SetMode)
            .ok_or("command.session.compact.invalid_mode"),
        "threshold" => parse_threshold(tail)
            .map(CompactIntent::SetThreshold)
            .ok_or("command.session.compact.invalid_threshold"),
        "focus" if !tail.is_empty() => Ok(CompactIntent::Run {
            focus: Some(tail.into()),
        }),
        _ => Err("command.session.compact.invalid_arguments"),
    }
}

fn intent(invocation: &CommandInvocation) -> Result<CompactIntent, &'static str> {
    let get = |name| invocation.arguments.get(name).and_then(|v| v.first());
    match (get("mode"), get("threshold"), get("focus")) {
        (None, None, None) => Ok(CompactIntent::Run { focus: None }),
        (Some(ArgumentValue::Enum(m)), None, None) if m == "status" => {
            Ok(CompactIntent::ModeStatus)
        }
        (Some(ArgumentValue::Enum(m)), None, None) => CompactionMode::parse(m)
            .map(CompactIntent::SetMode)
            .ok_or("command.session.compact.invalid_mode"),
        (None, Some(ArgumentValue::String(t)), None) => parse_threshold(t)
            .map(CompactIntent::SetThreshold)
            .ok_or("command.session.compact.invalid_threshold"),
        (None, None, Some(ArgumentValue::String(f))) if !f.trim().is_empty() => {
            Ok(CompactIntent::Run {
                focus: Some(f.trim().into()),
            })
        }
        _ => Err("command.session.compact.invalid_arguments"),
    }
}

/// Runs under the caller's session lock and compaction write lock. A started
/// summary is applied later by the manager; a failed summary leaves the
/// current request state untouched (see `CompactionManager::check_and_apply_compaction_with`).
pub fn execute_compact(
    session_id: &str,
    manager: &mut CompactionManager,
    provider: Arc<dyn Provider>,
    messages: &[Message],
    invocation: &CommandInvocation,
    trusted: &MetadataAuthorityContext<'_>,
) -> CommandOutcome {
    let target = CommandTarget::Session {
        authority: trusted.owning_authority.clone(),
        session: SessionId(session_id.into()),
    };
    let revision = compaction_revision(session_id, manager, &provider.model());
    if let Err(outcome) = admit(
        invocation,
        compaction_descriptors(),
        CONTEXT_COMPACT,
        trusted,
        &target,
        Some(&revision),
    ) {
        return outcome;
    }
    let err = |code, key: &str, retry| error(code, key, retry, &target, trusted.request_scope);
    let unsupported = |key: &str| CommandOutcome::Unsupported {
        error: err(ErrorCode::UnsupportedCapability, key, RetryGuidance::Never),
    };
    let receipt = |effect: &str| EffectReceipt {
        receipt_id: format!("compact:{}", invocation.invocation_id.0),
        target: target.clone(),
        revision: Some(revision.clone()),
        committed_effects: vec![effect.into()],
        durable: false,
    };
    let intent = match intent(invocation) {
        Ok(intent) => intent,
        Err(key) => {
            return CommandOutcome::Rejected {
                error: err(ErrorCode::InvalidArguments, key, RetryGuidance::Never),
            };
        }
    };
    match intent {
        CompactIntent::ModeStatus => CommandOutcome::Completed {
            data: serde_json::json!({ "mode": manager.mode().as_str() }),
            receipts: vec![],
            display_key: "command.session.compact.mode".into(),
        },
        CompactIntent::SetMode(mode) => {
            manager.set_mode(mode.clone());
            CommandOutcome::Completed {
                data: serde_json::json!({ "mode": mode.as_str() }),
                receipts: vec![receipt("compaction.mode")],
                display_key: "command.session.compact.mode_set".into(),
            }
        }
        // The manager has no per-session threshold override to write into.
        CompactIntent::SetThreshold(_) => unsupported("command.session.compact.threshold_unwired"),
        CompactIntent::Run { .. } if !provider.supports_compaction() => {
            unsupported("command.session.compact.provider_unsupported")
        }
        // Summary generation takes no focus input yet; refuse rather than ignore it.
        CompactIntent::Run { focus: Some(_) } => {
            unsupported("command.session.compact.focus_unwired")
        }
        CompactIntent::Run { focus: None } => {
            let budget = request_budget(manager, messages);
            match manager.force_compact_with(messages, provider) {
                Ok(()) => CommandOutcome::Completed {
                    data: serde_json::json!({ "budget": budget }),
                    receipts: vec![receipt("compaction.started")],
                    display_key: "command.session.compact.started".into(),
                },
                // Raw reasons stay in logs; the budget explains "too low"/"too few".
                Err(_) => CommandOutcome::Rejected {
                    error: err(
                        ErrorCode::Conflict,
                        "command.session.compact.not_applicable",
                        RetryGuidance::AfterRefresh,
                    ),
                },
            }
        }
    }
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;
