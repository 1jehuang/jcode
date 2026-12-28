//! Lock-independent projection of the events consumed by an opened worker.
//! This does not read Agent while its turn mutex is held, or invent transport
//! information from a provider name.
use crate::protocol::{ServerEvent, SwarmLiveStatus};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

static LIVE: LazyLock<Mutex<HashMap<String, Projection>>> = LazyLock::new(Mutex::default);
static CHANGED: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

pub(super) fn subscribe_changes() -> tokio::sync::watch::Receiver<u64> {
    CHANGED.subscribe()
}

struct Projection {
    value: SwarmLiveStatus,
    started: Instant,
    ended: Option<Instant>,
    streaming_started: Option<Instant>,
    streaming_elapsed: Duration,
    total_output: u64,
    prior_output: u64,
    turn_incomplete: bool,
    call_incomplete: bool,
    tool_inputs: HashMap<String, String>,
    last_tool_id: Option<String>,
    interruption_reason: Option<String>,
}

impl Projection {
    fn new(now: Instant) -> Self {
        Self {
            value: SwarmLiveStatus {
                phase: "sending".into(),
                ..Default::default()
            },
            started: now,
            ended: None,
            streaming_started: None,
            streaming_elapsed: Duration::ZERO,
            total_output: 0,
            prior_output: 0,
            turn_incomplete: false,
            call_incomplete: false,
            tool_inputs: HashMap::new(),
            last_tool_id: None,
            interruption_reason: None,
        }
    }

    fn pause(&mut self, now: Instant) {
        if let Some(start) = self.streaming_started.take() {
            self.streaming_elapsed += now.saturating_duration_since(start);
        }
    }

    fn stream(&mut self, phase: &str, now: Instant) {
        if self.value.phase != phase {
            phase.clone_into(&mut self.value.phase);
        }
        self.value.stream_message_ended = false;
        self.streaming_started.get_or_insert(now);
    }

    fn begin_call(&mut self) {
        // Late counters may repair a missing/partial report up to this point.
        self.turn_incomplete |= self.call_incomplete;
        self.call_incomplete = false;
        self.prior_output = self.total_output;
        self.value.input_tokens = None;
        self.value.output_tokens = None;
        self.value.output_tps_milli = None;
    }

    fn observe_usage(
        &mut self,
        input: Option<u64>,
        output: Option<u64>,
        partial: bool,
        now: Instant,
    ) {
        self.value.input_tokens = input;
        let unchanged = self.value.output_tokens == output && !self.call_incomplete;
        self.value.output_tokens = output;
        // The current call can be corrected downward or withdrawn. Preserve
        // the finalized calls and replace just this contribution.
        let total = self.prior_output.checked_add(output.unwrap_or(0));
        self.total_output = total.unwrap_or(self.prior_output);
        self.call_incomplete = partial || output.is_none() || total.is_none();
        if self.turn_incomplete || self.call_incomplete {
            self.value.output_tps_milli = None;
            return;
        }
        if unchanged && self.value.output_tps_milli.is_some() {
            return;
        }
        let elapsed = self.streaming_elapsed
            + self
                .streaming_started
                .map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
        self.value.output_tps_milli = (elapsed.as_secs_f64() > 0.1 && self.total_output > 0)
            .then(|| (self.total_output as f64 * 1000.0 / elapsed.as_secs_f64()) as u64);
    }

    fn observe(&mut self, event: &ServerEvent, now: Instant) {
        let event = match event {
            ServerEvent::TurnEvent { event, .. } => event.as_ref(),
            event => event,
        };
        match event {
            ServerEvent::ConnectionType { connection, .. } => {
                self.value.connection_type = Some(connection.clone())
            }
            ServerEvent::StatusDetail { detail } => self.value.status_detail = Some(detail.clone()),
            ServerEvent::ConnectionPhase { phase } => {
                if phase == "streaming" {
                    self.streaming_started.get_or_insert(now);
                    self.value.phase = "streaming".into();
                } else {
                    self.pause(now);
                    self.value.phase = "connecting".into();
                }
                self.value.connection_phase = Some(phase.clone());
                self.value.stream_message_ended = false;
            }
            ServerEvent::ToolStart { id, .. } => {
                self.tool_inputs.insert(id.clone(), String::new());
                self.last_tool_id = Some(id.clone());
                self.value.phase = "streaming".into();
                self.streaming_started.get_or_insert(now);
            }
            ServerEvent::ToolInput { id, delta } => {
                if let Some(id) = id.as_ref().or(self.last_tool_id.as_ref()) {
                    let input = self.tool_inputs.entry(id.clone()).or_default();
                    // Only retain a small bounded input for the display intent.
                    if input.len().saturating_add(delta.len()) <= 65536 {
                        input.push_str(delta);
                    }
                }
            }
            ServerEvent::TextDelta { .. } => self.stream("streaming", now),
            ServerEvent::ReasoningDelta { .. } => self.stream("thinking", now),
            ServerEvent::TokenUsage {
                input,
                output,
                response_only,
                prompt_tokens,
                pricing,
                ..
            } => {
                if !response_only && prompt_tokens.is_none() && pricing.is_none() {
                    // Legacy IPC can send one side at a time with placeholder
                    // zeros. Only marked snapshots can withdraw an observation.
                    if *input != 0 || *output != 0 {
                        let input = self.value.input_tokens.max((*input != 0).then_some(*input));
                        let output = self
                            .value
                            .output_tokens
                            .max((*output != 0).then_some(*output));
                        self.observe_usage(input, output, input.is_none(), now);
                    }
                    return;
                }
                let partial = *pricing == Some(crate::protocol::UsagePricingStatus::Partial);
                self.turn_incomplete |= *response_only;
                self.observe_usage(
                    prompt_tokens.or((!partial || *input != 0).then_some(*input)),
                    (!partial || *output != 0).then_some(*output),
                    partial,
                    now,
                );
            }
            ServerEvent::ToolCall { name, input, .. } => {
                self.value.tool_name = Some(name.clone());
                self.value.tool_intent = input
                    .get("intent")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
            }
            ServerEvent::ToolExec { id, name } => {
                self.pause(now);
                self.value.phase = "running_tool".into();
                self.value.tool_name = Some(name.clone());
                self.value.tool_intent = self
                    .tool_inputs
                    .remove(id)
                    .and_then(|s| match serde_json::from_str::<serde_json::Value>(&s) {
                        Ok(value) => Some(value),
                        Err(error) => {
                            crate::logging::debug(&format!(
                                "Live tool intent unavailable for {id}: {error}"
                            ));
                            None
                        }
                    })
                    .and_then(|v| v.get("intent").and_then(|s| s.as_str()).map(str::to_owned));
            }
            ServerEvent::ToolDone { .. } => {
                self.value.tool_name = None;
                self.value.tool_intent = None;
                self.value.phase = "sending".into();
            }
            ServerEvent::MessageEnd { .. } => {
                self.pause(now);
                self.call_incomplete |= self.value.output_tokens.is_none();
                self.value.stream_message_ended = true;
                // Provider stop tokens describe one response, not why the
                // worker is idle/stopped. Only lifecycle/interrupt reasons
                // belong in the user-facing stop explanation.
            }
            ServerEvent::KvCacheRequest { .. } => {
                self.pause(now);
                self.begin_call();
            }
            ServerEvent::RetryRollback { .. } => {
                self.pause(now);
                self.value.phase = "connecting".into();
                self.begin_call();
            }
            ServerEvent::TurnStopped { message, .. } => {
                self.interruption_reason = Some(message.clone());
                self.value.stop_reason = Some(message.clone());
            }
            ServerEvent::Interrupted => {
                self.interruption_reason = Some("Interrupted by user".into());
                self.value.stop_reason = self.interruption_reason.clone();
            }
            _ => {}
        }
    }

    fn snapshot(&self, now: Instant) -> SwarmLiveStatus {
        let mut value = self.value.clone();
        value.elapsed_ms = self
            .ended
            .unwrap_or(now)
            .saturating_duration_since(self.started)
            .as_millis()
            .min(u64::MAX as u128) as u64;
        value
    }
}

/// A headless worker owns its projection. Unlike an opened session it has no
/// daemon event stream, and must not register in the global session map.
pub(crate) struct CaptureStatus(Mutex<Projection>);

impl CaptureStatus {
    pub(crate) fn new() -> Self {
        Self(Mutex::new(Projection::new(Instant::now())))
    }

    pub(crate) fn request(&self) {
        let mut p = self.0.lock().unwrap_or_else(|e| e.into_inner());
        p.pause(Instant::now());
        p.begin_call();
        p.value.phase = "sending".into();
        p.value.connection_phase = None;
        p.value.stream_message_ended = false;
    }

    /// The agent merges raw fragments and knows the active transport. Do not
    /// independently reinterpret native zeros, cache buckets or mirror scope.
    pub(crate) fn usage(
        &self,
        input: Option<u64>,
        output: Option<u64>,
        partial: bool,
        mirror: bool,
    ) {
        let mut p = self.0.lock().unwrap_or_else(|e| e.into_inner());
        p.turn_incomplete |= mirror;
        p.observe_usage(input, output, partial, Instant::now());
    }

    pub(crate) fn observe(&self, event: &crate::message::StreamEvent) {
        use crate::message::StreamEvent as E;
        let mut p = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match event {
            E::ThinkingStart | E::ThinkingDelta(_) => p.stream("thinking", now),
            E::TextDelta(_) | E::ToolUseStart { .. } => p.stream("streaming", now),
            E::ConnectionPhase { phase } => p.observe(
                &ServerEvent::ConnectionPhase {
                    phase: phase.to_string(),
                },
                now,
            ),
            E::RetryRollback { attempt, max } => {
                p.observe(
                    &ServerEvent::RetryRollback {
                        attempt: *attempt,
                        max: *max,
                    },
                    now,
                );
                p.value.connection_phase = None;
            }
            E::MessageEnd { .. } => {
                p.pause(now);
                p.call_incomplete |= p.value.output_tokens.is_none();
                // The tool bus supplies the actual running tool, if any.
                p.value.phase = "running".into();
            }
            _ => {}
        }
    }

    pub(crate) fn snapshot(&self) -> SwarmLiveStatus {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(Instant::now())
    }
}

pub(super) fn begin(session_id: &str) {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session_id.into(), Projection::new(Instant::now()));
}

pub(super) fn observe(session_id: &str, event: &ServerEvent) {
    if let Some(p) = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(session_id)
    {
        let previous = p.value.clone();
        let final_phase = p.ended.map(|ended| (ended, p.value.phase.clone()));
        p.observe(event, Instant::now());
        // The forwarding task can drain trailing usage after the lifecycle
        // completed. Keep those counts without reviving a stopped spinner.
        if let Some((ended, phase)) = final_phase {
            p.pause(ended);
            p.value.phase = phase;
        }
        if previous != p.value {
            CHANGED.send_modify(|generation| *generation = generation.wrapping_add(1));
        }
    }
}

pub(super) fn finish(session_id: &str, status: &str, reason: Option<&str>) {
    if let Some(p) = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(session_id)
    {
        let now = Instant::now();
        p.pause(now);
        p.ended.get_or_insert(now);
        p.value.phase = status.into();
        p.value.tool_name = None;
        p.value.tool_intent = None;
        if let Some(reason) = reason.filter(|reason| !reason.trim().is_empty()) {
            p.value.stop_reason = Some(reason.into());
        } else {
            p.value.stop_reason = Some(p.interruption_reason.clone().unwrap_or_else(|| {
                match status {
                    "ready" | "idle" => "Waiting for work",
                    "done" | "completed" => "Completed",
                    "stopped" => "Stopped",
                    "failed" | "crashed" => "Failed",
                    "cancelled" => "Cancelled",
                    "blocked" | "waiting" => "Waiting",
                    _ => status,
                }
                .into()
            }));
        }
    }
}

pub(super) fn snapshot(session_id: &str) -> Option<SwarmLiveStatus> {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .map(|p| p.snapshot(Instant::now()))
}

pub(super) fn forget(session_id: &str) {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ServerEvent {
        serde_json::from_value(serde_json::json!({
            "type":"kv_cache_request", "system_static_hash":0, "tools_hash":0,
            "messages_hash":0, "message_count":0, "tool_count":0
        }))
        .unwrap()
    }

    #[test]
    fn live_status_lifecycle_reasons_do_not_leak_provider_stop_tokens() {
        let id = "lifecycle-reason-regression";
        for token in ["tool_use", "end_turn"] {
            begin(id);
            observe(
                id,
                &ServerEvent::MessageEnd {
                    stop_reason: Some(token.into()),
                },
            );
            finish(id, "ready", None);
            assert_eq!(
                snapshot(id).unwrap().stop_reason.as_deref(),
                Some("Waiting for work")
            );
            finish(id, "stopped", None);
            assert_eq!(
                snapshot(id).unwrap().stop_reason.as_deref(),
                Some("Stopped")
            );
        }
        begin(id);
        observe(id, &ServerEvent::Interrupted);
        finish(id, "stopped", None);
        assert_eq!(
            snapshot(id).unwrap().stop_reason.as_deref(),
            Some("Interrupted by user")
        );
        finish(id, "stopped", Some("Owner cancelled the deployment"));
        assert_eq!(
            snapshot(id).unwrap().stop_reason.as_deref(),
            Some("Owner cancelled the deployment")
        );
        forget(id);
    }

    #[test]
    fn live_status_response_only_replaces_counts_without_turn_throughput() {
        use crate::protocol::UsagePricingStatus::{Metered, Partial};

        let start = Instant::now();
        let mut p = Projection::new(start);
        p.stream("streaming", start);
        let now = start + Duration::from_secs(1);
        let usage = |response_only, input, output, pricing| ServerEvent::TokenUsage {
            response_only,
            input,
            output,
            prompt_tokens: (pricing != Partial).then_some(input),
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            pricing: Some(pricing),
            effective_budget: None,
        };
        let measured = Metered { nanos: 42 };
        p.observe(&usage(false, 100, 10, measured), now);
        assert_eq!(p.value.output_tps_milli, Some(10_000));
        p.observe(&request(), now);
        assert_eq!(p.value.input_tokens, None);
        assert_eq!(p.value.output_tokens, None);
        assert_eq!(p.value.output_tps_milli, None);

        p.observe(&usage(true, 12, 3, measured), now);
        assert_eq!(p.value.input_tokens, Some(12));
        assert_eq!(p.value.output_tokens, Some(3));
        assert_eq!(p.value.output_tps_milli, None);
        p.observe(&usage(true, 0, 0, Partial), now);
        assert_eq!(p.value.input_tokens, None);
        assert_eq!(p.value.output_tokens, None);
        p.observe(&usage(true, 0, 0, Metered { nanos: 0 }), now);
        assert_eq!(p.value.input_tokens, Some(0));
        assert_eq!(p.value.output_tokens, Some(0));

        // A subsequent local call cannot recover the missing remote rounds.
        p.observe(&request(), now);
        p.observe(&usage(false, 30, 2, measured), now);
        assert_eq!(p.value.output_tokens, Some(2));
        assert_eq!(p.value.output_tps_milli, None);
    }

    #[test]
    fn live_status_capture_replaces_snapshots_only_within_one_call() {
        let capture = CaptureStatus::new();
        capture.usage(Some(20), None, true, false);
        capture.usage(Some(20), Some(3), false, false);
        assert_eq!(capture.snapshot().input_tokens, Some(20));
        assert_eq!(capture.snapshot().output_tokens, Some(3));
        capture.request();
        assert_eq!(capture.snapshot().input_tokens, None);
        assert_eq!(capture.snapshot().output_tokens, None);
        capture.usage(None, Some(1), true, false);
        assert_eq!(capture.snapshot().input_tokens, None);
        assert_eq!(capture.snapshot().output_tokens, Some(1));
    }

    #[test]
    fn live_status_sparse_legacy_usage_does_not_rewind_or_decay() {
        let start = Instant::now();
        let mut p = Projection::new(start);
        p.stream("streaming", start);
        let usage = |input, output| ServerEvent::TokenUsage {
            input,
            output,
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            effective_budget: None,
        };
        p.observe(&usage(0, 0), start);
        assert_eq!(p.value.output_tokens, None);
        p.observe(&usage(100, 20), start + Duration::from_secs(1));
        for (input, output) in [(0, 0), (100, 10), (100, 20)] {
            p.observe(&usage(input, output), start + Duration::from_secs(2));
            assert_eq!(p.value.output_tokens, Some(20));
            assert_eq!(p.value.output_tps_milli, Some(20_000));
        }
        p.observe(&usage(0, 25), start + Duration::from_secs(2));
        assert_eq!(p.value.input_tokens, Some(100));
        assert_eq!(p.value.output_tokens, Some(25));
        assert_eq!(p.value.output_tps_milli, Some(12_500));
    }

    #[test]
    fn live_status_usage_gaps_can_only_be_repaired_before_the_next_request() {
        use crate::protocol::UsagePricingStatus::{Partial, Unpriced};
        let start = Instant::now();
        let now = start + Duration::from_secs(1);
        let usage = |output, pricing| ServerEvent::TokenUsage {
            input: 0,
            output,
            response_only: false,
            prompt_tokens: None,
            pricing: Some(pricing),
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            effective_budget: None,
        };
        for early in [None, Some(0), Some(5)] {
            for repair in [false, true] {
                let mut p = Projection::new(start);
                p.stream("streaming", start);
                if let Some(output) = early {
                    p.observe(&usage(output, Partial), now);
                    assert_eq!(p.value.output_tps_milli, None);
                }
                p.observe(&ServerEvent::MessageEnd { stop_reason: None }, now);
                if repair {
                    p.observe(&usage(4, Unpriced), now);
                    assert_eq!(p.value.output_tps_milli, Some(4_000));
                }
                p.observe(&request(), now);
                p.stream("streaming", now);
                p.observe(&usage(6, Unpriced), now + Duration::from_secs(1));
                assert_eq!(p.value.output_tokens, Some(6));
                assert_eq!(p.value.output_tps_milli, repair.then_some(5_000));
            }
        }
    }

    #[test]
    fn live_status_usage_resets_only_on_request_or_retry() {
        let now = Instant::now();
        let mut p = Projection::new(now);
        let usage = |output| ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: Some(150),
            input: 100,
            output,
            cache_read_input: Some(50),
            cache_creation_input: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
        };
        p.observe(&request(), now);
        p.observe(&usage(20), now);
        assert_eq!(p.value.input_tokens, Some(150));
        p.observe(&usage(10), now);
        assert_eq!(p.total_output, 10);
        p.observe(
            &ServerEvent::ConnectionPhase {
                phase: "connecting".into(),
            },
            now,
        );
        p.observe(
            &ServerEvent::ToolDone {
                id: "native".into(),
                name: "search".into(),
                output: String::new(),
                error: None,
            },
            now,
        );
        p.observe(&usage(20), now);
        assert_eq!(p.total_output, 20);
        p.observe(&request(), now);
        p.observe(&usage(5), now);
        assert_eq!(p.total_output, 25);
        p.observe(&usage(2), now);
        assert_eq!(p.total_output, 22);
        p.observe(&usage(5), now);
        p.observe(&ServerEvent::RetryRollback { attempt: 1, max: 2 }, now);
        p.observe(&usage(5), now);
        assert_eq!(p.total_output, 30);
    }

    #[test]
    fn live_status_projects_counts_and_excludes_tool_time_from_tps() {
        let start = Instant::now();
        let mut p = Projection::new(start);
        p.observe(
            &ServerEvent::ConnectionType {
                cache: None,
                connection: "websocket".into(),
            },
            start,
        );
        p.observe(
            &ServerEvent::ConnectionPhase {
                phase: "streaming".into(),
            },
            start,
        );
        p.observe(
            &ServerEvent::TokenUsage {
                response_only: false,
                prompt_tokens: None,
                input: 1200,
                output: 20,
                cache_read_input: Some(900),
                cache_creation_input: None,
                pricing: None,
                cache_write_ttls: None,
                effective_budget: None,
            },
            start + Duration::from_secs(2),
        );
        assert_eq!(p.value.output_tps_milli, Some(10000));
        assert_eq!(p.value.input_tokens, Some(1200)); // Not input + cache + output.
        p.observe(
            &ServerEvent::TokenUsage {
                response_only: false,
                prompt_tokens: None,
                input: 1200,
                output: 20,
                cache_read_input: None,
                cache_creation_input: None,
                pricing: None,
                cache_write_ttls: None,
                effective_budget: None,
            },
            start + Duration::from_secs(2),
        );
        assert_eq!(p.total_output, 20); // Duplicate final usage isn't counted twice.
        p.observe(
            &ServerEvent::MessageEnd {
                stop_reason: Some("tool_use".into()),
            },
            start + Duration::from_secs(2),
        );
        p.observe(
            &ServerEvent::TokenUsage {
                response_only: false,
                prompt_tokens: None,
                input: 1200,
                output: 20,
                cache_read_input: None,
                cache_creation_input: None,
                pricing: None,
                cache_write_ttls: None,
                effective_budget: None,
            },
            start + Duration::from_secs(2),
        );
        assert_eq!(p.total_output, 20); // MessageEnd precedes the final usage event.
        p.observe(
            &ServerEvent::ToolStart {
                id: "t".into(),
                name: "bash".into(),
            },
            start + Duration::from_secs(2),
        );
        p.observe(
            &ServerEvent::ToolInput {
                id: Some("t".into()),
                delta: r#"{"intent":"Run tests"}"#.into(),
            },
            start + Duration::from_secs(2),
        );
        p.observe(
            &ServerEvent::ToolExec {
                id: "t".into(),
                name: "bash".into(),
            },
            start + Duration::from_secs(2),
        );
        assert_eq!(p.value.tool_intent.as_deref(), Some("Run tests"));
        p.observe(
            &ServerEvent::ToolDone {
                id: "t".into(),
                name: "bash".into(),
                output: "ok".into(),
                error: None,
            },
            start + Duration::from_secs(102),
        );
        p.observe(&request(), start + Duration::from_secs(102));
        p.observe(
            &ServerEvent::ConnectionPhase {
                phase: "streaming".into(),
            },
            start + Duration::from_secs(102),
        );
        p.observe(
            &ServerEvent::TokenUsage {
                response_only: false,
                prompt_tokens: None,
                input: 1300,
                output: 10,
                cache_read_input: None,
                cache_creation_input: None,
                pricing: None,
                cache_write_ttls: None,
                effective_budget: None,
            },
            start + Duration::from_secs(103),
        );
        assert_eq!(p.value.output_tps_milli, Some(10000));
        assert_eq!(
            p.snapshot(start + Duration::from_secs(103)).elapsed_ms,
            103000
        );
        assert_eq!(p.value.connection_type.as_deref(), Some("websocket"));
    }

    #[test]
    fn live_status_new_turn_has_no_invented_or_stale_telemetry() {
        let p = Projection::new(Instant::now());
        assert_eq!(p.value.input_tokens, None);
        assert_eq!(p.value.output_tokens, None);
        assert_eq!(p.value.connection_type, None);
        assert_eq!(p.value.output_tps_milli, None);
        assert_eq!(p.value.tool_intent, None);
    }
}
