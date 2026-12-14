//! Server-sent events for a streaming turn response (`x-jcode-stream-turn: 1`).
//!
//! Wire format, one `data:` line per event:
//! - `{"type":"progress","text":"<delta>","input_tokens":N,"output_tokens":N}`
//!   plus `"events":[...]`, the new [`super::LiveTurnEvent`]s since the last frame
//! - `{"type":"end","status":"200 OK","body":"<the non-streaming response body>"}`
//!
//! The terminal `end` event carries exactly what a non-streaming turn would
//! have returned, so clients share one outcome parser for both transports.
use super::LiveTurnProgress;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

/// How often the in-process progress snapshot is checked for new text.
const TICK: Duration = Duration::from_millis(30);
/// Comment frames keep idle proxies from closing a turn that is running tools.
const KEEPALIVE: Duration = Duration::from_secs(15);

pub(super) struct Emitter {
    progress: Arc<StdMutex<LiveTurnProgress>>,
    seq: u64,
    sent_text: usize,
    sent_events: usize,
    tokens: (Option<u64>, Option<u64>),
    /// The client went away. The turn still runs to completion and persists.
    dead: bool,
}

impl Emitter {
    pub(super) fn new(progress: Arc<StdMutex<LiveTurnProgress>>) -> Self {
        Self {
            progress,
            seq: 0,
            sent_text: 0,
            sent_events: 0,
            tokens: (None, None),
            dead: false,
        }
    }

    /// Run `turn` to completion while streaming its live progress.
    pub(super) async fn drive<T>(
        &mut self,
        stream: &mut TcpStream,
        turn: impl std::future::Future<Output = T>,
    ) -> T {
        tokio::pin!(turn);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_write = tokio::time::Instant::now();
        loop {
            tokio::select! {
                biased;
                result = &mut turn => {
                    self.flush_progress(stream).await;
                    return result;
                }
                _ = tick.tick() => {
                    if self.flush_progress(stream).await {
                        last_write = tokio::time::Instant::now();
                    } else if last_write.elapsed() >= KEEPALIVE {
                        self.write(stream, b": keepalive\n\n").await;
                        last_write = tokio::time::Instant::now();
                    }
                }
            }
        }
    }

    /// Send the terminal event and close the response.
    pub(super) async fn finish(
        &mut self,
        stream: &mut TcpStream,
        status: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        let event = serde_json::json!({ "type": "end", "status": status, "body": body });
        self.write(stream, format!("data: {event}\n\n").as_bytes())
            .await;
        let _ = stream.shutdown().await;
        Ok(())
    }

    /// Emit new text and changed token counters. Returns whether it wrote.
    async fn flush_progress(&mut self, stream: &mut TcpStream) -> bool {
        let (delta, events, tokens) = {
            let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
            if p.seq == self.seq {
                return false;
            }
            self.seq = p.seq;
            let delta = p.text.get(self.sent_text..).unwrap_or_default().to_string();
            self.sent_text = p.text.len().max(self.sent_text);
            let events = p
                .events
                .get(self.sent_events..)
                .unwrap_or_default()
                .to_vec();
            self.sent_events = p.events.len().max(self.sent_events);
            (delta, events, (p.input_tokens, p.output_tokens))
        };
        let tokens_changed = tokens != self.tokens;
        if delta.is_empty() && events.is_empty() && !tokens_changed {
            return false;
        }
        self.tokens = tokens;
        let mut event = serde_json::json!({ "type": "progress" });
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
        self.write(stream, format!("data: {event}\n\n").as_bytes())
            .await;
        true
    }

    async fn write(&mut self, stream: &mut TcpStream, bytes: &[u8]) {
        if self.dead {
            return;
        }
        if stream.write_all(bytes).await.is_err() || stream.flush().await.is_err() {
            self.dead = true;
        }
    }
}
