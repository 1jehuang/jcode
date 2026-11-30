//! Purpose: Accumulate ACP turn usage and derive terminal stop reasons.
//! Invariants: Usage snapshots are deduplicated per call and cancellation wins over other terminal outcomes.
//! Outbound module/file tree:
//! src/cli/acp/turn_state.rs
//! ├── src/cli/acp.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/turn_state.rs
//! └── src/cli/acp.rs
use super::*;
#[derive(Debug, Default)]
pub(super) struct TurnUsage {
    pub(super) reported: bool,
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cached_read_tokens: Option<u64>,
    pub(super) cached_write_tokens: Option<u64>,
    call_snapshot: (u64, u64, Option<u64>, Option<u64>),
}
impl TurnUsage {
    pub(super) fn begin_call(&mut self) {
        self.call_snapshot = (0, 0, None, None);
    }
    pub(super) fn observe_snapshot(
        &mut self,
        input: u64,
        output: u64,
        read: Option<u64>,
        write: Option<u64>,
    ) {
        let old = self.call_snapshot;
        self.add(
            input.saturating_sub(old.0),
            output.saturating_sub(old.1),
            read.map(|v| v.saturating_sub(old.2.unwrap_or(0))),
            write.map(|v| v.saturating_sub(old.3.unwrap_or(0))),
        );
        self.call_snapshot = (
            input.max(old.0),
            output.max(old.1),
            read.map(|v| v.max(old.2.unwrap_or(0))).or(old.2),
            write.map(|v| v.max(old.3.unwrap_or(0))).or(old.3),
        );
    }
    pub(super) fn add(&mut self, input: u64, output: u64, read: Option<u64>, write: Option<u64>) {
        self.reported = true;
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
        for (total, value) in [
            (&mut self.cached_read_tokens, read),
            (&mut self.cached_write_tokens, write),
        ] {
            if let Some(v) = value {
                *total = Some(total.unwrap_or(0).saturating_add(v));
            }
        }
    }
    fn to_acp(&self) -> Option<Value> {
        if !self.reported {
            return None;
        }
        let total = self
            .input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_read_tokens.unwrap_or(0))
            .saturating_add(self.cached_write_tokens.unwrap_or(0));
        let mut value = json!({"totalTokens":total,"inputTokens":self.input_tokens,"outputTokens":self.output_tokens});
        let object = value.as_object_mut().unwrap();
        if let Some(v) = self.cached_read_tokens {
            object.insert("cachedReadTokens".into(), json!(v));
        }
        if let Some(v) = self.cached_write_tokens {
            object.insert("cachedWriteTokens".into(), json!(v));
        }
        Some(value)
    }
}
#[derive(Debug, Default)]
pub(super) struct TurnOutcome {
    acked: bool,
    interrupted: bool,
    terminal: Option<&'static str>,
}
impl TurnOutcome {
    pub(super) fn observe(&mut self, event: &ServerEvent, prompt_id: u64) {
        match event {
            ServerEvent::Ack { id } if *id == prompt_id => self.acked = true,
            ServerEvent::Interrupted if self.acked => self.interrupted = true,
            ServerEvent::KvCacheRequest { .. } | ServerEvent::RetryRollback { .. } => {
                self.terminal = None
            }
            ServerEvent::TurnStopped {
                reason,
                message,
                provider_stop_reason,
            } => match reason {
                crate::protocol::TurnStopReason::LimitReached => {
                    let raw = provider_stop_reason.as_deref().unwrap_or_default();
                    let lower = message.to_ascii_lowercase();
                    self.terminal = Some(
                        if raw.contains("turn_requests")
                            || lower.contains("request limit")
                            || lower.contains("max turn")
                        {
                            "max_turn_requests"
                        } else {
                            "max_tokens"
                        },
                    );
                }
                crate::protocol::TurnStopReason::ProviderGuardrail => {
                    self.terminal = Some("refusal")
                }
                crate::protocol::TurnStopReason::Interrupted if self.acked => {
                    self.interrupted = true
                }
                _ => {}
            },
            ServerEvent::ProviderGuardrail { stop_reason, .. } => {
                if stop_reason.as_deref().is_some_and(is_refusal) {
                    self.terminal = Some("refusal");
                }
            }
            _ => {}
        }
    }
    pub(super) fn stop_reason(&self, cancelled: bool) -> &'static str {
        if cancelled || self.interrupted {
            "cancelled"
        } else {
            self.terminal.unwrap_or("end_turn")
        }
    }
}
fn is_refusal(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    [
        "refusal",
        "content_filter",
        "safety",
        "blocked",
        "prohibited",
        "guardrail",
    ]
    .iter()
    .any(|v| reason.contains(v))
}
pub(super) fn prompt_response(stop: &str, usage: &TurnUsage) -> Value {
    let mut value = json!({"stopReason":stop});
    if let Some(usage) = usage.to_acp() {
        value.as_object_mut().unwrap().insert("usage".into(), usage);
    }
    value
}
