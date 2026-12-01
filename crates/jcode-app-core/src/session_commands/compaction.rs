//! Purpose: Typed compaction command with disjoint mode, threshold and focus grammar, focused manual summaries, model-relative threshold budgets, actual request-budget accounting over the existing CompactionManager and shared client text for its outcomes.
//! Invariants: Admission reuses the trusted session-service context; a held compaction lock is a Busy outcome; a model switch or applied compaction changes the revision; providers without compaction and unwired threshold overrides return Unsupported; focus text is bounded and reaches the summary only as user text; a failed run keeps its reason and budget in the error detail and never advances the compacted view; retention uses the manager's tool-pair-safe cutoff.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/services.rs
//! ├── crates/jcode-base/src/compaction.rs
//! ├── crates/jcode-base/src/id.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/provider/mod.rs
//! ├── crates/jcode-config-types/src/lib.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! └── external: tokio [runtime]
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
        "total_turns": stats.total_turns,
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

/// Longest `/compact <instructions>` text accepted; longer text is rejected, never cut.
pub const MAX_FOCUS_CHARS: usize = 2_000;

/// Slash text after `/compact`. `mode` and `threshold` own their leading word;
/// any other text is the summary focus, as in Claude Code's `/compact <instructions>`.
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
        _ => Ok(CompactIntent::Run {
            focus: Some(rest.into()),
        }),
    }
}

/// Typed invocation for a parsed intent, bound to the trusted caller and session.
pub fn compact_invocation(
    session_id: &str,
    intent: &CompactIntent,
    trusted: &MetadataAuthorityContext<'_>,
) -> CommandInvocation {
    let argument = match intent {
        CompactIntent::Run { focus: None } => None,
        CompactIntent::Run { focus: Some(f) } => Some(("focus", ArgumentValue::String(f.clone()))),
        CompactIntent::ModeStatus => Some(("mode", ArgumentValue::Enum("status".into()))),
        CompactIntent::SetMode(m) => Some(("mode", ArgumentValue::Enum(m.as_str().into()))),
        CompactIntent::SetThreshold(t) => Some((
            "threshold",
            ArgumentValue::String(match t {
                RequestedThreshold::Fraction(f) => format!("{}%", f * 100.0),
                RequestedThreshold::Tokens(n) => n.to_string(),
            }),
        )),
    };
    CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId(crate::id::new_id("compact")),
        command_id: CommandId(CONTEXT_COMPACT.into()),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: argument
            .into_iter()
            .map(|(name, value)| (name.into(), vec![value]))
            .collect(),
        target: CommandTarget::Session {
            authority: trusted.owning_authority.clone(),
            session: SessionId(session_id.into()),
        },
        expected_revision: None,
        caller_identity: trusted.caller_identity.into(),
        capabilities: trusted.capabilities.to_vec(),
        request_scope: trusted.request_scope.into(),
        idempotency: None,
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
        (None, None, Some(ArgumentValue::String(f)))
            if f.trim().chars().count() > MAX_FOCUS_CHARS =>
        {
            Err("command.session.compact.focus_too_long")
        }
        (None, None, Some(ArgumentValue::String(f))) if !f.trim().is_empty() => {
            Ok(CompactIntent::Run {
                focus: Some(f.trim().into()),
            })
        }
        _ => Err("command.session.compact.invalid_arguments"),
    }
}

/// Takes the compaction write lock itself so a held lock is a distinct Busy
/// outcome. A started summary is applied later by the manager; a failed
/// summary leaves the current request state untouched (see
/// `CompactionManager::check_and_apply_compaction_with`).
pub fn execute_compact(
    session_id: &str,
    compaction: &tokio::sync::RwLock<CompactionManager>,
    provider: Arc<dyn Provider>,
    messages: &[Message],
    invocation: &CommandInvocation,
    trusted: &MetadataAuthorityContext<'_>,
) -> CommandOutcome {
    let target = CommandTarget::Session {
        authority: trusted.owning_authority.clone(),
        session: SessionId(session_id.into()),
    };
    let err = |code, key: &str, retry| error(code, key, retry, &target, trusted.request_scope);
    let Ok(mut manager) = compaction.try_write() else {
        return CommandOutcome::Rejected {
            error: err(
                ErrorCode::Busy,
                "command.session.compact.busy",
                RetryGuidance::AfterRefresh,
            ),
        };
    };
    let revision = compaction_revision(session_id, &manager, &provider.model());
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
        CompactIntent::Run { focus } => {
            // Captured before the run, as the status block always showed it.
            let budget = request_budget(&manager, messages);
            match manager.force_compact_focused_with(messages, provider, focus.clone()) {
                Ok(()) => CommandOutcome::Completed {
                    data: serde_json::json!({ "budget": budget, "focus": focus }),
                    receipts: vec![receipt("compaction.started")],
                    display_key: "command.session.compact.started".into(),
                },
                Err(reason) => CommandOutcome::Rejected {
                    error: CommandError {
                        detail: Some(serde_json::json!({ "reason": reason, "budget": budget })),
                        ..err(
                            ErrorCode::Conflict,
                            "command.session.compact.not_applicable",
                            RetryGuidance::AfterRefresh,
                        )
                    },
                },
            }
        }
    }
}

/// Status bullets for a `budget` object, shared by every client renderer.
pub fn compact_status_lines(budget: &serde_json::Value) -> String {
    let n = |key: &str| budget[key].as_u64().unwrap_or(0);
    let yes_no = |key: &str, yes: &str| {
        if budget[key].as_bool() == Some(true) {
            yes.to_owned()
        } else {
            "no".to_owned()
        }
    };
    format!(
        "• Messages: {} (active), {} (total history)\n\
         • Token usage: ~{}k (estimate ~{}k) / {}k ({:.1}%)\n\
         • Has summary: {}\n\
         • Compacting: {}",
        n("active_messages"),
        n("total_turns"),
        n("effective_tokens") / 1000,
        n("estimated_tokens") / 1000,
        n("context_limit") / 1000,
        budget["usage"].as_f64().unwrap_or(0.0) * 100.0,
        yes_no("has_summary", "yes"),
        yes_no("compacting", "in progress..."),
    )
}

/// User text for an outcome key that carries no status block.
pub fn compact_notice(key: &str) -> String {
    match key {
        "command.session.compact.provider_unsupported" => {
            "Manual compaction is not available for this provider.".into()
        }
        "command.session.compact.threshold_unwired" => {
            "A per-session compaction threshold is not supported yet; nothing was changed.".into()
        }
        "command.session.compact.busy" => "⚠ Cannot access compaction manager (lock held)".into(),
        "command.session.compact.invalid_mode" => {
            "Usage: /compact mode <reactive|proactive|semantic>".into()
        }
        "command.session.compact.invalid_threshold" => {
            "Usage: /compact threshold <NN%|N|Nk|Nm> (per-session thresholds are not supported yet)"
                .into()
        }
        "command.session.compact.focus_too_long" => format!(
            "Compaction instructions are too long (at most {MAX_FOCUS_CHARS} characters); nothing was compacted."
        ),
        _ => format!("Compaction was not started ({key})."),
    }
}

/// Fixed trusted context for tests outside this module that drive a compaction route.
#[cfg(test)]
pub(crate) fn test_compact_context() -> MetadataAuthorityContext<'static> {
    static AUTHORITY: std::sync::LazyLock<AuthorityId> =
        std::sync::LazyLock::new(|| AuthorityId("test-authority".into()));
    static CAPABILITIES: std::sync::LazyLock<[String; 1]> =
        std::sync::LazyLock::new(|| [COMPACT_CAPABILITY.to_owned()]);
    MetadataAuthorityContext {
        owning_authority: &AUTHORITY,
        caller_identity: "test-caller",
        capabilities: &*CAPABILITIES,
        request_scope: "test-caller",
    }
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;
