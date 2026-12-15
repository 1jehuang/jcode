/// Turns gateway live progress into local stream events, rendering the remote
/// agent loop (text, reasoning, tool calls, tool results) like a local turn.
#[derive(Default)]
pub(super) struct LiveRelay {
    preview_shown: bool,
    workers: Option<crate::serverless_todos::WorkerSnapshot>,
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
    pub(super) fn progress(
        &mut self,
        progress: super::Progress,
        local_session: &str,
    ) -> Vec<crate::message::StreamEvent> {
        use super::Progress;
        use crate::message::StreamEvent;
        match progress {
            // Status changes must not reset cumulative stream offsets.
            Progress::Connection(phase, detail) => vec![
                StreamEvent::ConnectionPhase { phase },
                StreamEvent::StatusDetail {
                    detail: detail.into(),
                },
            ],
            Progress::Handoff => {
                // Reset offsets after all previous snapshots, but keep per-turn notices.
                *self = Self {
                    preview_shown: self.preview_shown,
                    ..Self::default()
                };
                Vec::new()
            }
            Progress::Snapshot(p) => {
                let mut events = self.advance(&p, local_session);
                if p.input_tokens.is_some() || p.output_tokens.is_some() {
                    events.push(StreamEvent::TokenUsage {
                        input_tokens: p.input_tokens,
                        output_tokens: p.output_tokens,
                        cache_read_input_tokens: None,
                        cache_creation_input_tokens: None,
                    });
                }
                events
            }
        }
    }

    pub(super) fn advance(
        &mut self,
        p: &jcode_serverless::gateway::LiveTurnProgress,
        local_session: &str,
    ) -> Vec<crate::message::StreamEvent> {
        use crate::message::StreamEvent;
        use jcode_serverless::gateway::LiveTurnEvent as L;
        let mut out = Vec::new();
        if p.silent_video_preview && !self.preview_shown {
            self.preview_shown = true;
            out.push(StreamEvent::StatusDetail {
                detail: crate::message::video::PREVIEW.to_owned(),
            });
        }
        if self.events_seen == 0 && p.events.is_empty() {
            // Older gateway: only cumulative text is available.
            if p.text.len() > self.legacy_text.len()
                && p.text.starts_with(self.legacy_text.as_str())
                && p.text.is_char_boundary(self.legacy_text.len())
            {
                let delta = p.text[self.legacy_text.len()..].to_string();
                self.legacy_text.push_str(&delta);
                self.push_text(delta, &mut out);
            }
            return out;
        }
        for event in p.events.iter().skip(self.events_seen) {
            self.events_seen += 1;
            match event.clone() {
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
                        crate::serverless_todos::apply(local_session, &payload, &p.worker_live)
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
        if let Some(workers) = &mut self.workers {
            workers.update_live(&p.worker_live);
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
