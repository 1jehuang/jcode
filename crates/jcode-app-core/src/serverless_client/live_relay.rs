use super::ServerlessGatewayProvider;
use crate::message::StreamEvent;
use jcode_serverless::gateway::LiveTurnProgress;
use tokio::sync::mpsc;

#[cfg(test)]
#[path = "live_relay_tests.rs"]
mod tests;

pub(super) type ProgressSender = mpsc::Sender<Progress>;

pub(super) fn served_oauth_label(account_key: &str) -> Option<String> {
    let (family, _) = account_key.split_once(':')?;
    if !matches!(family, "openai" | "claude") {
        return None;
    }
    let method = ServerlessGatewayProvider::pool_key_to_api_method(account_key);
    jcode_provider_core::oauth_account_label(&method).map(str::to_owned)
}

/// Apply identity at consumption, not in the producer task: a queued later
/// switch (including the terminal receipt) must not overtake an earlier one.
/// A worker-bound provider owns its own identity, independent of the gateway.
pub(super) fn serving_stream(
    provider: &ServerlessGatewayProvider,
    family: &str,
    rx: mpsc::Receiver<anyhow::Result<StreamEvent>>,
) -> crate::provider::EventStream {
    use tokio_stream::StreamExt;
    let family = family.to_owned();
    let slot = provider.served_account.clone();
    let execution = provider.execution.clone();
    let generation = execution.generation();
    let byok = provider.inference.is_none();
    let mut confirmed = false;
    Box::pin(
        tokio_stream::wrappers::ReceiverStream::new(rx).filter_map(move |item| {
            match &item {
                Ok(StreamEvent::ServingAccount { account_key }) => {
                    if !byok
                        || jcode_serverless::gateway::account_oauth_mode(&family, account_key)
                            .is_err()
                        || (account_key.contains(':') && served_oauth_label(account_key).is_none())
                    {
                        return None;
                    }
                    let mut current = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if execution.generation() != generation
                        || (confirmed && current.as_ref() == Some(account_key))
                    {
                        return None;
                    }
                    *current = Some(account_key.clone());
                    confirmed = true;
                }
                Ok(StreamEvent::MessageEnd { .. }) if byok && !confirmed => {
                    // A legacy gateway may return no identity at all.
                    let mut current = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if execution.generation() == generation {
                        *current = None;
                    }
                }
                _ => {}
            }
            Some(item)
        }),
    )
}

// Backpressure the reader rather than queueing a turn's worth of tool output
// while the relay is busy mirroring a card or waiting on a slow consumer.
pub(super) fn progress_channel() -> (ProgressSender, mpsc::Receiver<Progress>) {
    mpsc::channel(8)
}

#[derive(Clone, Copy, Default)]
pub(super) struct ProgressOffset {
    events: usize,
    text: usize,
}

impl ProgressOffset {
    // The SSE response starts at zero, even if polling already rendered a
    // prefix. Keep its absolute positions, not the history behind them.
    pub(super) fn delta(&mut self, frame: LiveTurnProgress, workers_changed: bool) -> Progress {
        let start = *self;
        self.events += frame.events.len();
        self.text += frame.text.len();
        Progress::Delta {
            start,
            frame,
            workers_changed,
        }
    }
}

pub(super) enum Progress {
    Snapshot(LiveTurnProgress),
    Delta {
        start: ProgressOffset,
        frame: LiveTurnProgress,
        workers_changed: bool,
    },
    Connection(crate::message::ConnectionPhase, &'static str),
    Handoff,
}

/// Turns gateway live progress into local stream events, rendering the remote
/// agent loop (text, reasoning, tool calls, tool results) like a local turn.
#[derive(Default)]
pub(super) struct LiveRelay {
    /// Polling may have overtaken an older SSE change on the same leg.
    account_seq: Option<u64>,
    preview_shown: bool,
    workers: Option<crate::serverless_todos::WorkerSnapshot>,
    worker_live: std::collections::BTreeMap<String, crate::protocol::SwarmLiveStatus>,
    /// Text forwarded from the legacy `text` field, before any event arrived.
    legacy_text: String,
    /// Live events already handled.
    events_seen: usize,
    /// Text received through events, including text already shown via `legacy_text`.
    event_text_len: usize,
    /// Assistant text shown since the last tool call. The gateway's final
    /// reply is the last assistant message, so it must extend this segment.
    segment: String,
    /// Whether any text was shown at all.
    pub(super) shown_any: bool,
}

impl LiveRelay {
    pub(super) fn progress(&mut self, progress: Progress, local_session: &str) -> Vec<StreamEvent> {
        let (start, p, workers_changed) = match progress {
            // Status changes must not reset cumulative stream offsets.
            Progress::Connection(phase, detail) => {
                return vec![
                    StreamEvent::ConnectionPhase { phase },
                    StreamEvent::StatusDetail {
                        detail: detail.into(),
                    },
                ];
            }
            Progress::Handoff => {
                // Reset offsets after all previous snapshots, but keep per-turn notices.
                *self = Self {
                    preview_shown: self.preview_shown,
                    ..Self::default()
                };
                return Vec::new();
            }
            // Polling and receipt recovery always return the complete prefix.
            Progress::Snapshot(p) => (ProgressOffset::default(), p, true),
            Progress::Delta {
                start,
                frame,
                workers_changed,
            } => (start, frame, workers_changed),
        };
        let (input_tokens, output_tokens) = (p.input_tokens, p.output_tokens);
        let mut events = self.advance(start, p, workers_changed, local_session);
        if input_tokens.is_some() || output_tokens.is_some() {
            events.push(StreamEvent::TokenUsage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            });
        }
        events
    }

    fn advance(
        &mut self,
        start: ProgressOffset,
        p: LiveTurnProgress,
        workers_changed: bool,
        local_session: &str,
    ) -> Vec<StreamEvent> {
        use jcode_serverless::gateway::LiveTurnEvent as L;
        let mut out = Vec::new();
        if let Some(account_key) = p.served_account
            && self.account_seq.is_none_or(|seq| p.seq > seq)
        {
            self.account_seq = Some(p.seq);
            out.push(StreamEvent::ServingAccount { account_key });
        }
        // Missing means unchanged on SSE, whereas an empty map clears it.
        if workers_changed {
            self.worker_live = p.worker_live;
        }
        if p.silent_video_preview && !self.preview_shown {
            self.preview_shown = true;
            out.push(StreamEvent::StatusDetail {
                detail: crate::message::video::PREVIEW.to_owned(),
            });
        }
        if self.events_seen == 0 && p.events.is_empty() {
            // Older gateway: only cumulative text is available.
            if let Some(overlap) = self.legacy_text.get(start.text..)
                && let Some(delta) = p.text.strip_prefix(overlap)
                && !delta.is_empty()
            {
                self.legacy_text.push_str(delta);
                self.push_text(delta.to_string(), &mut out);
            }
            return out;
        }
        let skip = self.events_seen.saturating_sub(start.events);
        for event in p.events.into_iter().skip(skip) {
            self.events_seen += 1;
            match event {
                L::Retrying {
                    attempt,
                    max,
                    delay_ms,
                } => {
                    out.push(StreamEvent::ConnectionPhase {
                        phase: crate::message::ConnectionPhase::Retrying { attempt, max },
                    });
                    out.push(StreamEvent::StatusDetail {
                        detail: format!(
                            "Retrying inference {attempt}/{max} in {}s",
                            delay_ms.div_ceil(1000)
                        ),
                    });
                }
                L::RetryRollback { attempt, max } => {
                    // Cumulative text offsets stay monotone across attempts.
                    // Only the current uncommitted answer is replaced.
                    self.segment.clear();
                    out.push(StreamEvent::RetryRollback { attempt, max });
                }
                L::Text { text } => {
                    // Drop the part already shown through the legacy field.
                    let start = self.event_text_len;
                    self.event_text_len += text.len();
                    let skip = self.legacy_text.len().saturating_sub(start).min(text.len());
                    if let Some(delta) = text.get(skip..)
                        && !delta.is_empty()
                    {
                        self.push_text(delta.to_string(), &mut out);
                    }
                }
                L::Reasoning { text } => out.push(StreamEvent::ThinkingDelta(text)),
                L::ReasoningDone { duration_secs } => out.push(StreamEvent::ThinkingDone {
                    duration_secs: duration_secs.unwrap_or(0.0),
                }),
                L::ToolStart { id, name } => {
                    self.segment.clear();
                    out.push(StreamEvent::ToolUseStart { id, name });
                }
                L::ToolInput {
                    id: Some(id),
                    delta,
                } => out.push(StreamEvent::ToolInputDeltaFor { id, delta }),
                L::ToolInput { id: None, delta } => out.push(StreamEvent::ToolInputDelta(delta)),
                L::ToolExec { id } => out.push(StreamEvent::ToolUseEndFor { id }),
                L::ToolDone {
                    id,
                    output,
                    is_error,
                } => out.push(StreamEvent::ToolResult {
                    tool_use_id: id,
                    content: output,
                    is_error,
                }),
                L::Todos { payload } => {
                    self.workers =
                        crate::serverless_todos::apply(local_session, &payload, &self.worker_live)
                            .unwrap_or_else(|error| {
                                crate::logging::warn(&format!(
                                    "Cannot mirror gateway todos: {error}"
                                ));
                                None
                            });
                }
                L::Interleaved {
                    content,
                    client_ids,
                } => {
                    self.segment.clear();
                    out.push(StreamEvent::SoftInterruptRelayed {
                        content,
                        client_ids,
                    });
                }
            }
        }
        if workers_changed && let Some(workers) = &mut self.workers {
            workers.update_live(&self.worker_live);
        }
        out
    }

    fn push_text(&mut self, delta: String, out: &mut Vec<crate::message::StreamEvent>) {
        self.segment.push_str(&delta);
        self.shown_any = true;
        out.push(crate::message::StreamEvent::TextDelta(delta));
    }

    /// The part of the final reply not yet shown live.
    pub(super) fn final_rest(&mut self, reply: String) -> String {
        if !self.shown_any {
            return reply;
        }
        if let Some(rest) = reply.strip_prefix(self.segment.as_str()) {
            return rest.to_string();
        }
        if self.segment.trim() == reply.trim() {
            return String::new();
        }
        // The final reply diverged from the live text (e.g. a retry); append
        // it rather than lose content.
        format!("\n\n{reply}")
    }
}
