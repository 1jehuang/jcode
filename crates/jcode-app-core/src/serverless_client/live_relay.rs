use super::ServerlessGatewayProvider;
use super::inference::{LocalResponse, WorkerRoute};
use crate::message::StreamEvent;
use jcode_serverless::gateway::{LiveTurnProgress, ResponseUsage};
use tokio::sync::{mpsc, oneshot, watch};

#[cfg(test)]
#[path = "live_relay_tests.rs"]
mod tests;

pub(super) type ProgressSender = mpsc::Sender<Progress>;

/// Ordered local controls, not provider events. A handoff or new worker RPC
/// can invalidate display observations without rolling back committed output.
#[derive(Debug)]
pub(super) enum RelayItem {
    Event(anyhow::Result<StreamEvent>),
    Reset,
    Terminal { account: bool, model: bool },
}

#[derive(Default)]
pub(super) struct ServingState {
    pub account: Option<String>,
    pub model: Option<String>,
    pub auth_method: Option<jcode_provider_core::ServingAuth>,
    pub started: bool,
    // A route change (including away and back) or another call in this same
    // session invalidates queued receipts without changing the worker.
    epoch: u64,
}

impl ServingState {
    fn begin_call(&mut self) -> u64 {
        self.reset();
        self.started = true;
        self.epoch
    }

    pub(super) fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.started = false;
        self.clear_identity();
    }

    fn clear_identity(&mut self) {
        self.model = None;
        self.auth_method = None;
        self.account = None;
    }
}

impl ServerlessGatewayProvider {
    pub(super) fn lock_serving(&self) -> std::sync::MutexGuard<'_, ServingState> {
        self.serving.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Both progress and the terminal receipt carry the same ordered identity.
/// An account switch invalidates its previous model before the new one arrives.
pub(super) fn identity_events(
    account: Option<String>,
    model: Option<String>,
) -> impl Iterator<Item = StreamEvent> {
    account
        .map(|account_key| StreamEvent::ServingAccount { account_key })
        .into_iter()
        .chain(model.map(|model| StreamEvent::ResolvedModel { model }))
}

pub(super) fn served_oauth_label(account_key: &str) -> Option<String> {
    let (family, _) = account_key.split_once(':')?;
    if !matches!(family, "openai" | "claude") {
        return None;
    }
    let method = ServerlessGatewayProvider::pool_key_to_api_method(account_key);
    jcode_provider_core::oauth_account_label(&method).map(str::to_owned)
}

fn valid_account(family: &str, account_key: &str) -> bool {
    jcode_serverless::gateway::account_oauth_mode(family, account_key).is_ok()
        && (!account_key.contains(':') || served_oauth_label(account_key).is_some())
}

fn valid_model(family: &str, model: &str) -> bool {
    jcode_serverless::gateway::valid_served_model(model)
        && super::exact_route::compatible(family, None, model)
}

pub(super) async fn finish(
    tx: &mpsc::Sender<RelayItem>,
    reply: super::handoff::FinishedTurn,
    family: &str,
    streamed: &std::sync::Mutex<LiveRelay>,
    binding: Option<(
        super::inference::Binding,
        oneshot::Sender<Option<LocalResponse>>,
    )>,
) {
    let usage = if let Some((binding, measured)) = binding {
        if measured.send(binding.take_response()).is_err() {
            return;
        }
        None
    } else {
        let usage = reply.native_usage(family);
        let terminal = RelayItem::Terminal {
            account: reply
                .served_account
                .as_deref()
                .is_some_and(|key| valid_account(family, key)),
            model: reply
                .served_model
                .as_deref()
                .is_some_and(|m| valid_model(family, m)),
        };
        if tx.send(terminal).await.is_err() {
            return;
        }
        for event in identity_events(reply.served_account, reply.served_model) {
            if tx.send(RelayItem::Event(Ok(event))).await.is_err() {
                return;
            }
        }
        usage
    };
    let rest = streamed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .final_rest(reply.response);
    for event in (!rest.is_empty())
        .then_some(StreamEvent::TextDelta(rest))
        .into_iter()
        .chain(usage_events(usage))
        .chain([StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".into()),
        }])
    {
        if tx.send(RelayItem::Event(Ok(event))).await.is_err() {
            return;
        }
    }
}

/// Only observations from the successful terminal can become TokenUsage.
/// Keep absent fields absent, even if the live preview had both counters.
fn usage_events(usage: Option<ResponseUsage>) -> impl Iterator<Item = StreamEvent> {
    usage.filter(|u| !u.is_empty()).into_iter().flat_map(|u| {
        u.input_includes_cache
            .map(StreamEvent::InputIncludesCache)
            .into_iter()
            .chain([StreamEvent::TokenUsage {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                cache_read_input_tokens: u.cache_read_input_tokens,
                cache_creation_input_tokens: u.cache_creation_input_tokens,
            }])
    })
}

/// Only local model observations may enter a delegated turn. Drop both live
/// and terminal gateway identity claims before merging the two sources.
pub(super) fn worker_stream(
    provider: &ServerlessGatewayProvider,
    mut rx: mpsc::Receiver<RelayItem>,
) -> (
    crate::provider::EventStream,
    watch::Sender<WorkerRoute>,
    oneshot::Sender<Option<LocalResponse>>,
) {
    use RelayItem::Event;
    let (usage_tx, mut usage_rx) = oneshot::channel::<Option<LocalResponse>>();
    let (tx, mut routes) = watch::channel(WorkerRoute::default());
    let events = async_stream::stream! {
        let mut last = WorkerRoute::default();
        loop {
            let event = tokio::select! {
                biased;
                Ok(()) = routes.changed() => {
                    let route = routes.borrow_and_update().clone();
                    let new_call = route.call != last.call;
                    if new_call || (last.accepted.is_some() && route.accepted.is_none()) {
                        yield RelayItem::Reset;
                    }
                    if (new_call || route.accepted != last.accepted)
                        && let Some((model, auth_method)) = route.accepted.clone() {
                        yield Event(Ok(StreamEvent::ServingRoute { model, auth_method }));
                    }
                    if (new_call || route.resolved != last.resolved)
                        && let Some(model) = route.resolved.clone() {
                        yield Event(Ok(StreamEvent::ResolvedModel { model }));
                    }
                    if (new_call || route.upstream != last.upstream)
                        && let Some(provider) = route.upstream.clone() {
                        yield Event(Ok(StreamEvent::UpstreamProvider { provider }));
                    }
                    last = route;
                    continue;
                }
                event = rx.recv() => match event {
                    Some(Event(Ok(StreamEvent::ResolvedModel { .. } | StreamEvent::ServingAccount { .. }
                        | StreamEvent::UpstreamProvider { .. } | StreamEvent::ServingRoute { .. }
                        | StreamEvent::InputIncludesCache(_) | StreamEvent::TokenUsage { .. }
                        | StreamEvent::MeteredCost(_)))) | Some(RelayItem::Terminal { .. }) => {
                        continue;
                    }
                    Some(event) => event,
                    None => break,
                },
            };
            if matches!(event, RelayItem::Reset | Event(Ok(StreamEvent::RetryRollback { .. }))) {
                // The watch can overtake a delayed rollback on the gateway
                // stream. Reapply the current local route after that barrier.
                last = WorkerRoute::default();
                routes.mark_changed();
            }
            if matches!(event, Event(Ok(StreamEvent::MessageEnd { .. }))) {
                // Sent before MessageEnd on a separate in-process path. Never
                // wait on a worker after the turn or accept a gateway claim.
                if let Ok(Some(response)) = usage_rx.try_recv() {
                    for nanos in response.receipts {
                        yield Event(Ok(StreamEvent::MeteredCost(nanos)));
                    }
                    for measured in usage_events(Some(response.counters)) {
                        yield Event(Ok(measured));
                    }
                }
            }
            yield event;
        }
    };
    (serving_events(provider, None, events), tx, usage_tx)
}

pub(super) fn serving_stream(
    provider: &ServerlessGatewayProvider,
    family: &str,
    rx: mpsc::Receiver<RelayItem>,
) -> crate::provider::EventStream {
    serving_events(
        provider,
        Some(family),
        tokio_stream::wrappers::ReceiverStream::new(rx),
    )
}

fn serving_events(
    provider: &ServerlessGatewayProvider,
    gateway_family: Option<&str>,
    events: impl futures::Stream<Item = RelayItem> + Send + 'static,
) -> crate::provider::EventStream {
    use tokio_stream::StreamExt;
    // The stream was bound when the turn started. Neither the daemon launch
    // mode nor a later picker switch can change which receipts it may trust.
    let local = gateway_family.is_none();
    let family = gateway_family.unwrap_or("").to_owned();
    let slot = provider.serving.clone();
    let execution = provider.execution.clone();
    let generation = execution.generation();
    let epoch = provider.lock_serving().begin_call();
    let byok = matches!(family.as_str(), "openai" | "anthropic");
    let mut confirmed_account = false;
    let mut confirmed_model = false;
    Box::pin(
        // Apply identity at consumption, not in the producer task: a queued later
        // switch (including the terminal receipt) must not overtake an earlier one.
        events.filter_map(move |item| {
            let current = || {
                let state = slot.lock().unwrap_or_else(|e| e.into_inner());
                (state.epoch == epoch && execution.generation() == generation).then_some(state)
            };
            let item = match item {
                RelayItem::Event(event) => event,
                RelayItem::Reset => {
                    current()?.clear_identity();
                    confirmed_model = false;
                    confirmed_account = false;
                    return None;
                }
                RelayItem::Terminal { account, model } => {
                    // A missing terminal field is not a continuation of a
                    // progress observation, even when the model is unchanged.
                    let mut state = current()?;
                    if !account {
                        confirmed_model &= !confirmed_account;
                        confirmed_account = false;
                        state.account = None;
                    }
                    if !model {
                        confirmed_model = false;
                        state.model = None;
                    }
                    return None;
                }
            };
            match &item {
                Ok(StreamEvent::RetryRollback { .. }) => {
                    current()?.clear_identity();
                    confirmed_model = false;
                    confirmed_account = false;
                }
                Ok(StreamEvent::ServingRoute { model, auth_method }) if local => {
                    let mut state = current()?;
                    state.model = Some(model.clone());
                    state.auth_method = Some(*auth_method);
                    confirmed_model = false;
                }
                Ok(StreamEvent::UpstreamProvider { .. }) if local => drop(current()?),
                Ok(StreamEvent::MeteredCost(_)) if !local => return None,
                Ok(
                    StreamEvent::InputIncludesCache(_)
                    | StreamEvent::TokenUsage { .. }
                    | StreamEvent::MeteredCost(_),
                ) => drop(current()?),
                Ok(StreamEvent::ServingAccount { account_key }) => {
                    if !byok || !valid_account(&family, account_key) {
                        return None;
                    }
                    let mut state = current()?;
                    if confirmed_account && state.account.as_ref() == Some(account_key) {
                        return None;
                    }
                    if state.account.as_ref() != Some(account_key) {
                        state.model = None;
                    }
                    state.account = Some(account_key.clone());
                    confirmed_account = true;
                }
                Ok(StreamEvent::ResolvedModel { model }) => {
                    if !(local && jcode_serverless::gateway::valid_served_model(model)
                        || byok && valid_model(&family, model))
                    {
                        return None;
                    }
                    let mut state = current()?;
                    if confirmed_model && state.model.as_ref() == Some(model) {
                        return None;
                    }
                    if !confirmed_account {
                        // Do not associate a model-only receipt with an old
                        // turn's credential while waiting for MessageEnd.
                        state.account = None;
                    }
                    state.model = Some(model.clone());
                    confirmed_model = true;
                }
                Ok(StreamEvent::MessageEnd { .. }) if byok && !confirmed_account => {
                    // A legacy vault may return a model without an account.
                    if let Some(mut state) = current() {
                        state.account = None;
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
    // The wire cursor counts even newer display events we cannot render.
    skipped: usize,
}

impl ProgressOffset {
    pub(super) fn skip_event(&mut self) {
        self.skipped += 1;
    }

    pub(super) fn request_header(self) -> Option<String> {
        let events = self.events + self.skipped;
        (events != 0 || self.text != 0).then(|| format!("{events}:{}", self.text))
    }

    // A legacy owner can return a full snapshot even when we requested a
    // suffix. It replaces, rather than extends, our absolute position.
    pub(super) fn snapshot(&mut self, frame: LiveTurnProgress) -> Progress {
        *self = Self {
            events: frame.events.len(),
            text: frame.text.len(),
            skipped: 0,
        };
        Progress::Snapshot(frame)
    }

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
    runtime_seq: Option<u64>,
    /// A poll or a recovery snapshot can overtake buffered SSE. The gateway
    /// sends a coherent account/model pair whenever either field changes.
    identity_seq: Option<u64>,
    preview_shown: bool,
    omission_shown: bool,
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
                    omission_shown: self.omission_shown,
                    ..Self::default()
                };
                return Vec::new();
            }
            // Legacy polls and unprojected receipts include the complete prefix.
            Progress::Snapshot(p) => (ProgressOffset::default(), p, true),
            Progress::Delta {
                start,
                frame,
                workers_changed,
            } => (start, frame, workers_changed),
        };
        // Progress includes adjusted context and byte-derived estimates. Keep
        // them on the progress surface, never in provider settlement. Even a
        // complete-looking legacy snapshot may belong to an earlier request.
        self.advance(start, p, workers_changed, local_session)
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
        // Even a newer snapshot with no identity can overtake a buffered
        // receipt. Unsequenced legacy text deltas have no such ordering.
        if (p.seq != 0 || p.served_account.is_some() || p.served_model.is_some())
            && self.identity_seq.is_none_or(|seq| p.seq > seq)
        {
            self.identity_seq = Some(p.seq);
            out.extend(identity_events(p.served_account, p.served_model));
        }
        // Missing means unchanged on SSE, whereas an empty map clears it.
        if let Some(notice) = &p.runtime
            && self.runtime_seq.is_none_or(|seq| p.seq > seq)
            && let Some(detail) = super::upgrade::detail(notice)
        {
            self.runtime_seq = Some(p.seq);
            out.push(StreamEvent::StatusDetail { detail });
        }
        if workers_changed {
            self.worker_live = p.worker_live;
        }
        if p.silent_video_preview && !self.preview_shown {
            self.preview_shown = true;
            out.push(StreamEvent::StatusDetail {
                detail: crate::message::video::PREVIEW.to_owned(),
            });
        }
        if p.video_preview_omitted && !self.omission_shown {
            self.omission_shown = true;
            out.push(StreamEvent::StatusDetail {
                detail: crate::message::video::PREVIEW_OMITTED.to_owned(),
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
                    display_role,
                    client_ids,
                } => {
                    self.segment.clear();
                    out.push(StreamEvent::SoftInterruptRelayed {
                        content,
                        display_role,
                        client_ids,
                        local_attachments: Default::default(),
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
