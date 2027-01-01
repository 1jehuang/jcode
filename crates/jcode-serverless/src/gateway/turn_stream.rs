//! Negotiated Form or legacy SSE response to `x-jcode-stream-turn: 1`.
//!
//! Legacy format, one `data:` line per event:
//! - `{"type":"progress","text":"<delta>","input_tokens":N,"output_tokens":N}`
//!   plus `"events":[...]`, the new [`super::LiveTurnEvent`]s since the last frame
//! - `{"type":"end","status":"200 OK","body":"<the non-streaming response body>"}`
//!
//! The terminal `end` event carries exactly what a non-streaming turn would
//! have returned, so clients share one outcome parser for both transports.
use super::LiveTurnEvent;
use super::cancellation::LiveProgress;
use jcode_form_wire::{self as wire, Format, Tag};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

/// Only batch while progress is arriving. There is no idle frame timer.
const FRAME_INTERVAL: Duration = Duration::from_millis(30);
// Limit interactive traffic to one write per tick, not one write per token.
const FORM_INTERVAL: Duration = Duration::from_millis(8);
/// Comment frames keep idle proxies from closing a turn that is running tools.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// `drive` polls execution and cancellation on the same task as the viewer.
/// Only delivery can time out, never the turn or a dispatched tool.
const WRITE_LIMIT: Duration = Duration::from_secs(5);

pub(super) struct Emitter {
    format: Format,
    progress: Arc<LiveProgress>,
    seq: u64,
    runtime: Option<Box<super::upgrade::Notice>>,
    sent_text: usize,
    sent_events: usize,
    tokens: (Option<u64>, Option<u64>),
    session_api_cost: Option<jcode_provider_core::SessionApiCost>,
    execution_machine: Option<String>,
    environments: Option<Vec<jcode_provider_core::ExecutionEnvironment>>,
    worker_live: BTreeMap<String, jcode_protocol::SwarmLiveStatus>,
    sent_vault_sync: bool,
    sent_commit: bool,
    sent_preview: bool,
    sent_omission: bool,
    /// The client went away. The turn still runs to completion and persists.
    dead: bool,
}

impl Emitter {
    #[cfg(test)]
    pub(super) fn new(progress: Arc<LiveProgress>) -> Self {
        Self::with_format(progress, Format::Sse)
    }

    pub(super) fn with_format(progress: Arc<LiveProgress>, format: Format) -> Self {
        progress.snapshot().serving_updates.pending = Some(Default::default());
        Self {
            format,
            progress,
            seq: 0,
            runtime: None,
            sent_text: 0,
            sent_events: 0,
            tokens: (None, None),
            session_api_cost: None,
            execution_machine: None,
            environments: None,
            worker_live: BTreeMap::new(),
            sent_vault_sync: false,
            sent_commit: false,
            sent_preview: false,
            sent_omission: false,
            dead: false,
        }
    }

    /// Run `turn` to completion while streaming its live progress.
    pub(super) async fn drive<T>(
        &mut self,
        stream: &mut (impl AsyncWrite + Unpin),
        turn: impl std::future::Future<Output = T>,
    ) -> T {
        tokio::pin!(turn);
        use tokio::time::{Instant, sleep_until};
        let progress = self.progress.clone();
        let interval = match self.format {
            Format::Sse => FRAME_INTERVAL,
            Format::Form => FORM_INTERVAL,
        };
        let mut next_frame = Instant::now();
        let mut heartbeat = next_frame + KEEPALIVE;
        loop {
            tokio::select! {
                biased;
                result = &mut turn => {
                    self.flush_progress(stream).await;
                    return result;
                }
                _ = async {
                    progress.changed.notified().await;
                    if next_frame > Instant::now() { sleep_until(next_frame).await; }
                }, if !self.dead => {
                    if self.flush_progress(stream).await {
                        let now = Instant::now();
                        next_frame = now + interval;
                        heartbeat = now + KEEPALIVE;
                    }
                }
                _ = sleep_until(heartbeat), if !self.dead => {
                    match self.format {
                        Format::Sse => self.write(stream, b": keepalive\n\n").await,
                        Format::Form => match wire::encode_header(Tag::Heartbeat, 0) {
                            Ok(header) => self.write(stream, &header).await,
                            Err(_) => self.fail_delivery(stream).await,
                        },
                    }
                    heartbeat = Instant::now() + KEEPALIVE;
                }
            }
        }
    }

    /// Send the terminal event and close the response.
    pub(super) async fn finish(
        &mut self,
        stream: &mut (impl AsyncWrite + Unpin),
        status: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        if self.dead {
            return Ok(());
        }
        let bytes = match self.format {
            Format::Sse => {
                let event = serde_json::json!({ "type": "end", "status": status, "body": body });
                format!("data: {event}\n\n").into_bytes()
            }
            Format::Form => match wire::end(status, body) {
                Ok(bytes) => bytes,
                Err(_) => {
                    self.fail_delivery(stream).await;
                    return Ok(());
                }
            },
        };
        self.write(stream, &bytes).await;
        if !self.dead {
            Self::shutdown(stream).await;
        }
        Ok(())
    }

    /// Emit new text and changed token counters. Returns whether it wrote.
    async fn flush_progress(&mut self, stream: &mut (impl AsyncWrite + Unpin)) -> bool {
        match self.progress_frames() {
            Ok(Some(frames)) => {
                self.write(stream, &frames).await;
                true
            }
            Ok(None) => false,
            Err(_) => {
                // The cursors have advanced. Do not send an incomplete batch.
                self.fail_delivery(stream).await;
                false
            }
        }
    }

    fn progress_frames(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.dead {
            return Ok(None);
        }
        let (
            delta,
            events,
            tokens,
            session_api_cost,
            workers_changed,
            sync,
            committed,
            preview,
            omission,
            speech,
            mut identities,
            runtime_changed,
            machine_changed,
            environments_changed,
        ) = {
            let mut p = self.progress.snapshot();
            if p.seq == self.seq {
                return Ok(None);
            }
            self.seq = p.seq;
            let runtime_changed = p.runtime != self.runtime;
            if runtime_changed {
                self.runtime.clone_from(&p.runtime);
            }
            let delta = p.text.get(self.sent_text..).unwrap_or_default().to_string();
            self.sent_text = p.text.len().max(self.sent_text);
            let events = p
                .events
                .get(self.sent_events..)
                .unwrap_or_default()
                .to_vec();
            self.sent_events = p.events.len().max(self.sent_events);
            let changed = self.worker_live != p.worker_live;
            if changed {
                self.worker_live.clone_from(&p.worker_live);
            }
            let sync = p.vault_sync_requested && !self.sent_vault_sync;
            let identities = std::mem::take(p.serving_updates.pending.get_or_insert_default());
            let environments_changed = self.environments != p.execution_environments;
            if environments_changed {
                self.environments.clone_from(&p.execution_environments);
            }
            let machine_changed = self.execution_machine != p.execution_machine;
            if machine_changed {
                self.execution_machine.clone_from(&p.execution_machine);
            }
            (
                delta,
                events,
                (p.input_tokens, p.output_tokens),
                p.session_api_cost,
                changed,
                sync,
                p.committed && !self.sent_commit,
                p.silent_video_preview && !self.sent_preview,
                p.video_preview_omitted && !self.sent_omission,
                std::mem::take(&mut p.pending_speech),
                identities,
                runtime_changed,
                machine_changed,
                environments_changed,
            )
        };
        let tokens_changed = tokens != self.tokens;
        let changed_cost = session_api_cost.filter(|_| self.session_api_cost != session_api_cost);
        self.session_api_cost = session_api_cost;
        let sparse = changed_cost.is_none()
            && !workers_changed
            && !sync
            && !committed
            && !preview
            && !omission
            && speech.is_empty()
            && identities.is_empty()
            && !runtime_changed
            && !machine_changed
            && !environments_changed;
        if sparse && delta.is_empty() && events.is_empty() && !tokens_changed {
            return Ok(None);
        }
        self.tokens = tokens;
        // The event count and byte offset are independent on resume. Never
        // coalesce adjacent text events or synthesize a missing legacy string.
        if self.format == Format::Form
            && wire::compact(sparse, tokens_changed, exact_delta(&delta, &events))
        {
            return compact_frames(&delta, &events).map(Some);
        }
        // Initial polling can get ahead of buffered SSE frames. Preserve each
        // intermediate rotation's sequence, but share one write deadline across
        // the whole tick rather than granting a new one for every rotation.
        let mut frames = Vec::new();
        let mut event = if let Some(latest) = identities.pop_back() {
            for identity in identities {
                let mut frame = serde_json::json!(identity);
                frame["type"] = "progress".into();
                self.structured(&mut frames, &frame)?;
            }
            let mut event = serde_json::json!(latest);
            event["seq"] = self.seq.into();
            event
        } else {
            serde_json::json!({})
        };
        event["type"] = "progress".into();
        if !speech.is_empty() {
            event["mobile_speech"] = speech.into();
            event["seq"] = self.seq.into();
        }
        if let Some(cost) = changed_cost {
            event["session_api_cost"] = serde_json::json!(cost);
            event["seq"] = self.seq.into();
        }
        if environments_changed {
            event["execution_environments"] = serde_json::json!(&self.environments);
            event["seq"] = self.seq.into();
        }
        if runtime_changed {
            event["runtime"] = serde_json::json!(&self.runtime);
            event["seq"] = self.seq.into();
        }
        if machine_changed {
            event["execution_machine"] = serde_json::json!(&self.execution_machine);
            event["seq"] = self.seq.into();
        }
        if sync {
            // Old relays ignore additive fields. No remote-supplied account,
            // credential, provider or endpoint is ever sent in this signal.
            event["vault_sync_requested"] = true.into();
            self.sent_vault_sync = true;
        }
        if committed {
            event["committed"] = true.into();
            self.sent_commit = true;
        }
        if preview {
            event["silent_video_preview"] = true.into();
            self.sent_preview = true;
        }
        if omission {
            event["video_preview_omitted"] = true.into();
            self.sent_omission = true;
        }
        if workers_changed {
            // Empty is an explicit clear. Missing means unchanged.
            event["worker_live"] = serde_json::json!(&self.worker_live);
        }
        if !delta.is_empty() {
            event["text"] = delta.into();
        }
        if !events.is_empty() {
            event["events"] = serde_json::to_value(events).unwrap_or_default();
        }
        if let Some(input) = tokens.0 {
            event["input_tokens"] = input.into();
        }
        if let Some(output) = tokens.1 {
            event["output_tokens"] = output.into();
        }
        self.structured(&mut frames, &event)?;
        Ok(Some(frames))
    }

    fn structured(&self, out: &mut Vec<u8>, event: &serde_json::Value) -> io::Result<()> {
        match self.format {
            Format::Sse => {
                out.extend_from_slice(b"data: ");
                serde_json::to_writer(&mut *out, event)?;
                out.extend_from_slice(b"\n\n");
            }
            Format::Form => {
                let pos = out.len();
                out.resize(pos + wire::HEADER_LEN, 0);
                serde_json::to_writer(&mut *out, event)?;
                let header =
                    wire::encode_header(Tag::Progress, out.len() - pos - wire::HEADER_LEN)?;
                out[pos..pos + wire::HEADER_LEN].copy_from_slice(&header);
            }
        }
        Ok(())
    }

    async fn write(&mut self, stream: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) {
        if self.dead {
            return;
        }
        let delivery = timeout(WRITE_LIMIT, async {
            stream.write_all(bytes).await?;
            stream.flush().await
        })
        .await;
        if !matches!(delivery, Ok(Ok(()))) {
            // A prefix may already be on the wire. Never retry or append an
            // end event to it. Wake the reader without waiting for the turn.
            self.fail_delivery(stream).await;
        }
    }

    async fn fail_delivery(&mut self, stream: &mut (impl AsyncWrite + Unpin)) {
        self.dead = true;
        self.progress.response_failed();
        Self::shutdown(stream).await;
    }

    async fn shutdown(stream: &mut (impl AsyncWrite + Unpin)) {
        // The response has already finished or failed. Closing the transport
        // is best-effort and must not change the turn's outcome.
        if !matches!(timeout(WRITE_LIMIT, stream.shutdown()).await, Ok(Ok(()))) {
            super::oplog::log("gateway event stream shutdown incomplete");
        }
    }
}

fn exact_delta(delta: &str, events: &[LiveTurnEvent]) -> bool {
    if events.is_empty() {
        return !delta.is_empty();
    }
    let mut rest = delta;
    for event in events {
        match event {
            LiveTurnEvent::Text { text } if !delta.is_empty() => {
                let Some(tail) = rest.strip_prefix(text) else {
                    return false;
                };
                rest = tail;
            }
            LiveTurnEvent::Text { .. } | LiveTurnEvent::Reasoning { .. } => {}
            _ => return false,
        }
    }
    rest.is_empty()
}

fn compact_frames(delta: &str, events: &[LiveTurnEvent]) -> io::Result<Vec<u8>> {
    let mut frames = Vec::with_capacity(delta.len() + wire::HEADER_LEN * events.len().max(1));
    if events.is_empty() {
        wire::append(&mut frames, Tag::Plain, delta.as_bytes())?;
    }
    for event in events {
        let (tag, text) = match event {
            LiveTurnEvent::Text { text } if delta.is_empty() => (Tag::TextEvent, text),
            LiveTurnEvent::Text { text } => (Tag::Text, text),
            LiveTurnEvent::Reasoning { text } => (Tag::Reasoning, text),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        wire::append(&mut frames, tag, text.as_bytes())?;
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{
        cancellation::with_live_progress, live_worker_reporter, report_live_usage,
    };
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;

    #[test]
    fn mobile_speech_is_ordered_bounded_and_never_replayed() {
        for format in [Format::Sse, Format::Form] {
            let p = Arc::new(LiveProgress::default());
            let mut emitter = Emitter::with_format(p.clone(), format);
            p.update(|snapshot| {
                for text in ["", " \n", "x\0y", &"a".repeat(2001), &"界".repeat(1500)] {
                    assert!(!snapshot.queue_speech(text));
                }
                for i in 0..16 {
                    assert!(snapshot.queue_speech(&format!("Reply {i}")));
                }
                assert!(!snapshot.queue_speech("over capacity"));
                assert!(!serde_json::to_string(snapshot).unwrap().contains("Reply"));
            });
            let frames = emitter.progress_frames().unwrap().unwrap();
            let body = match format {
                Format::Sse => frames.strip_prefix(b"data: ").unwrap(),
                Format::Form => {
                    let (tag, len) = wire::decode_header(
                        frames[..wire::HEADER_LEN].try_into().unwrap(),
                        wire::Channel::Turn,
                        frames.len(),
                    )
                    .unwrap();
                    assert_eq!(tag, Tag::Progress);
                    assert_eq!(len, frames.len() - wire::HEADER_LEN);
                    &frames[wire::HEADER_LEN..]
                }
            };
            let frame: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(frame["seq"], 16);
            assert_eq!(frame["mobile_speech"][0], "Reply 0");
            assert_eq!(frame["mobile_speech"][15], "Reply 15");
            assert!(frame.get("events").is_none());
            assert!(emitter.progress_frames().unwrap().is_none());
            assert!(Emitter::new(p.clone()).progress_frames().unwrap().is_none());
            p.response_failed();
            assert!(!p.snapshot().queue_speech("late"));
        }
    }

    #[tokio::test]
    async fn preview_notices_are_independent_and_coalesce_on_reconnect() {
        fn frame(emitter: &mut Emitter) -> serde_json::Value {
            let frames = emitter.progress_frames().unwrap().unwrap();
            serde_json::from_slice(frames.strip_prefix(b"data: ").unwrap()).unwrap()
        }
        let p = Arc::new(LiveProgress::default());
        let mut emitter = Emitter::new(p.clone());
        with_live_progress(p.clone(), async {
            let report = crate::gateway::cancellation::live_video_preview_reporter().unwrap();
            report(true);
            assert_eq!(
                frame(&mut emitter),
                serde_json::json!({"type":"progress", "video_preview_omitted":true})
            );
            report(false);
            assert_eq!(
                frame(&mut emitter),
                serde_json::json!({"type":"progress", "silent_video_preview":true})
            );
            report(true);
            assert!(emitter.progress_frames().unwrap().is_none());
        })
        .await;
        let mut reconnect = Emitter::new(p.clone());
        assert_eq!(
            frame(&mut reconnect),
            serde_json::json!({"type":"progress", "silent_video_preview":true, "video_preview_omitted":true})
        );
        p.update(|snapshot| snapshot.seq += 1);
        assert!(reconnect.progress_frames().unwrap().is_none());
        assert!(!p.snapshot().observed_work());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_viewer_cannot_hold_the_turn_or_its_receipt() {
        use crate::gateway::LiveTurnProgress;
        for heartbeat in [false, true] {
            let p = Arc::new(LiveProgress::default());
            let mut emitter = Emitter::new(p.clone());
            // A partial frame followed by a silent peer, not a clean EOF.
            let (mut stream, mut peer) = tokio::io::duplex(1);
            let (lost, mut observed) = tokio::sync::mpsc::unbounded_channel();
            let turn = with_live_progress(p.clone(), async {
                LiveTurnProgress::on_delivery_loss(move || {
                    lost.send(()).unwrap();
                });
                if !heartbeat {
                    report_live_usage(Some(3), None);
                }
                observed.recv().await.unwrap();
                assert!(observed.try_recv().is_err());
                report_live_usage(Some(7), Some(1));
                "same execution"
            });
            let result = tokio::time::timeout(KEEPALIVE * 2, emitter.drive(&mut stream, turn))
                .await
                .expect("viewer stalled execution");
            assert_eq!(result, "same execution");
            assert!(p.snapshot().delivery_lost);
            assert_eq!(p.snapshot().input_tokens, Some(7));
            let mut bytes = Vec::new();
            timeout(WRITE_LIMIT, peer.read_to_end(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(bytes.len(), 1, "never append to a partial SSE frame");
            emitter.finish(&mut stream, "200 OK", result).await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_frame_cannot_hold_an_already_finished_turn() {
        let progress = Arc::new(LiveProgress::default());
        let mut emitter = Emitter::new(progress.clone());
        let (mut stream, mut peer) = tokio::io::duplex(1);
        let result = emitter.drive(&mut stream, async { "done" }).await;
        assert!(!progress.snapshot().delivery_lost);
        timeout(KEEPALIVE, emitter.finish(&mut stream, "200 OK", result))
            .await
            .unwrap()
            .unwrap();
        assert!(progress.snapshot().delivery_lost);
        let mut bytes = Vec::new();
        timeout(WRITE_LIMIT, peer.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b"d");
    }

    #[tokio::test(start_paused = true)]
    async fn unchanged_counters_do_not_wake_stream_and_bursts_coalesce() {
        let progress = Arc::new(LiveProgress::default());
        with_live_progress(progress.clone(), async {
            report_live_usage(Some(10), None);
            report_live_usage(Some(10), Some(1));
            report_live_usage(Some(10), Some(2));
            let start = tokio::time::Instant::now();
            tokio::time::timeout(Duration::ZERO, progress.changed.notified())
                .await
                .unwrap();
            assert_eq!(start.elapsed(), Duration::ZERO);
            assert_eq!(progress.snapshot().seq, 3);
            report_live_usage(Some(10), Some(2));
            assert!(
                tokio::time::timeout(KEEPALIVE, progress.changed.notified())
                    .await
                    .is_err()
            );
        })
        .await;
    }

    #[tokio::test]
    async fn idle_stream_keeps_heartbeat_and_flushes_final_burst_before_end() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut reader = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut stream, _) = listener.accept().await.unwrap();
        let progress = Arc::new(LiveProgress::default());
        let mut emitter = Emitter::new(progress.clone());
        tokio::time::pause();
        let turn = with_live_progress(progress, async {
            let text = crate::gateway::live_text_reporter().unwrap();
            tokio::time::sleep(KEEPALIVE + Duration::from_secs(1)).await;
            text("immediate");
            tokio::task::yield_now().await;
            text("terminal");
        });
        emitter.drive(&mut stream, turn).await;
        emitter.finish(&mut stream, "200 OK", "done").await.unwrap();
        tokio::time::resume();
        let mut body = String::new();
        reader.read_to_string(&mut body).await.unwrap();
        let lines: Vec<_> = body.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 4, "{body}");
        assert_eq!(lines[0], ": keepalive");
        assert!(lines[1].contains("immediate"));
        assert!(lines[2].contains("terminal"));
        assert!(lines[3].contains("\"end\""));
    }

    #[tokio::test]
    async fn serving_account_streams_without_text_and_only_for_the_coordinator() {
        use crate::gateway::{live_serving_reporter, report_live_served_account};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut reader = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut stream, _) = listener.accept().await.unwrap();
        let p = Arc::new(LiveProgress::default());
        let mut emitter = Emitter::new(p.clone());
        let route = |key: &str| jcode_provider_core::VaultAccountRoute {
            account_key: key.into(),
            provider: "openai".into(),
            slot: "private-slot".into(),
            ..Default::default()
        };
        with_live_progress(p.clone(), async {
            report_live_served_account(&route("openai:work"));
            assert!(emitter.flush_progress(&mut stream).await);
            report_live_served_account(&route("openai:work"));
            tokio::spawn(async move { report_live_served_account(&route("openai:worker")) })
                .await
                .unwrap();
            assert!(!emitter.flush_progress(&mut stream).await);
            // A -> B -> A before even one tick. The model can also be
            // refined by response metadata before or after that tick.
            let b = live_serving_reporter(Some(&route("openai-api")), Some("gpt-alias")).unwrap();
            b("gpt-actual-b");
            let a = live_serving_reporter(Some(&route("openai:work")), Some("gpt-a")).unwrap();
            b("stale-b");
            assert!(emitter.flush_progress(&mut stream).await);
            a("gpt-a");
            assert!(!emitter.flush_progress(&mut stream).await);
            a("gpt-actual-a");
            assert!(emitter.flush_progress(&mut stream).await);
        })
        .await;
        stream.shutdown().await.unwrap();
        let mut wire = String::new();
        reader.read_to_string(&mut wire).await.unwrap();
        let frames: Vec<serde_json::Value> = wire
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            frames,
            [
                serde_json::json!({"type":"progress","served_account":"openai:work","seq":1}),
                serde_json::json!({"type":"progress","served_account":"openai-api","served_model":"gpt-actual-b","seq":3}),
                serde_json::json!({"type":"progress","served_account":"openai:work","served_model":"gpt-a","seq":4}),
                serde_json::json!({"type":"progress","served_account":"openai:work","served_model":"gpt-actual-a","seq":5}),
            ]
        );
        let snapshot = p.snapshot();
        assert_eq!(snapshot.served_account.as_deref(), Some("openai:work"));
        assert_eq!(snapshot.served_model.as_deref(), Some("gpt-actual-a"));
        assert!(!snapshot.observed_work());
        assert!(snapshot.events.is_empty());
    }

    #[tokio::test]
    async fn failed_stream_write_marks_only_local_delivery_state() {
        use crate::gateway::LiveTurnProgress;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _reader = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut stream, _) = listener.accept().await.unwrap();
        let p = Arc::new(LiveProgress::default());
        let mut emitter = Emitter::new(p.clone());
        let losses = Arc::new(AtomicUsize::new(0));
        with_live_progress(p.clone(), async {
            let lost = losses.clone();
            LiveTurnProgress::on_delivery_loss(move || {
                lost.fetch_add(1, Ordering::SeqCst);
            });
        })
        .await;
        assert_eq!(losses.load(Ordering::SeqCst), 0);
        stream.shutdown().await.unwrap();
        emitter.write(&mut stream, b": keepalive\n\n").await;
        emitter.write(&mut stream, b": keepalive\n\n").await;
        assert_eq!(losses.load(Ordering::SeqCst), 1);
        let progress = p.snapshot();
        assert!(progress.delivery_lost);
        assert!(!progress.observed_work());
        assert_eq!(
            serde_json::to_value(&*progress).unwrap(),
            serde_json::json!({"seq": 0})
        );
    }

    #[tokio::test]
    async fn failed_initial_flush_is_visible_to_a_late_executor() {
        let p = Arc::new(LiveProgress::default());
        p.response_failed();
        let progress = Arc::downgrade(&p);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        with_live_progress(p.clone(), async {
            crate::gateway::LiveTurnProgress::on_delivery_loss(move || {
                let lost = progress.upgrade().unwrap().snapshot().delivery_lost;
                tx.send(lost).unwrap();
            });
        })
        .await;
        assert!(rx.try_recv().unwrap());
        assert!(!p.snapshot().observed_work());
    }

    #[tokio::test]
    async fn worker_live_is_replaceable_and_not_replayed_as_coordinator_work() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut reader = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut stream, _) = listener.accept().await.unwrap();
        let p = Arc::new(LiveProgress::default());
        let mut emitter = Emitter::new(p.clone());
        with_live_progress(p.clone(), async {
            let report = live_worker_reporter().unwrap();
            let live = BTreeMap::from([(
                "worker".into(),
                jcode_protocol::SwarmLiveStatus {
                    phase: "thinking".into(),
                    output_tokens: Some(22),
                    ..Default::default()
                },
            )]);
            report(live.clone());
            assert!(emitter.flush_progress(&mut stream).await);
            report(live);
            assert!(!emitter.flush_progress(&mut stream).await);
            assert!(!p.snapshot().observed_work());
            report_live_usage(Some(10), Some(2));
            assert!(emitter.flush_progress(&mut stream).await);
            report(BTreeMap::new());
            assert!(emitter.flush_progress(&mut stream).await);
        })
        .await;
        stream.shutdown().await.unwrap();
        let mut wire = String::new();
        reader.read_to_string(&mut wire).await.unwrap();
        let frames: Vec<serde_json::Value> = wire
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["worker_live"]["worker"]["output_tokens"], 22);
        assert!(frames[0].get("output_tokens").is_none());
        assert!(frames[1].get("worker_live").is_none());
        assert_eq!(frames[2]["worker_live"], serde_json::json!({}));
        let p = p.snapshot();
        assert!(p.events.is_empty() && p.worker_live.is_empty());
        assert_eq!(p.seq, 3);
    }
}

#[cfg(test)]
mod wire_tests;
