//! Cursor-preserving live progress and pending result snapshots.
use super::*;

impl LiveProgress {
    // Always read the same leg we verified. Even a handoff with the same UUID
    // must not inherit a previous leg's pending reads or delivery state.
    pub(in crate::gateway) async fn respond_progress(
        &self,
        stream: &mut TcpStream,
        probe: bool,
    ) -> Result<()> {
        let progress = if probe {
            // An EOF on the worker doesn't replace the SSE. Return the replay
            // fence and proof of life without history, inbox or worker cards.
            let p = self.snapshot();
            LiveTurnProgress {
                seq: p.seq,
                committed: p.observed_work(),
                ..Default::default()
            }
        } else {
            self.snapshot().clone()
        };
        progress.write_snapshot(stream, "200 OK", "").await
    }

    /// Only /result replaces the original response stream.
    pub(in crate::gateway) fn result_progress(
        &self,
        after: Option<(usize, usize)>,
    ) -> (LiveTurnProgress, bool) {
        let mut p = self.snapshot();
        p.delivery_lost = true;
        p.result_snapshot(after)
    }
}

impl LiveTurnProgress {
    /// A worker starting or finishing a tool republishes the whole plan. Keep
    /// the new card at the tail so even a relay past the old one sees it.
    /// Deleting the old slot would shift SSE and /result cursors and absolute
    /// tool receipt indices. Empty text consumes one slot and zero text bytes
    /// on existing relays. They count it as work, so never synthesize it on
    /// a preflight-only turn. Worker dispatch sets committed before activity.
    pub(super) fn supersede_card(&mut self) {
        if self.observed_work()
            && let Some(previous) = self
                .events
                .iter_mut()
                .rev()
                .find(|e| matches!(e, LiveTurnEvent::Todos { .. }))
        {
            *previous = LiveTurnEvent::Text {
                text: String::new(),
            };
        }
    }

    /// Both the passive /progress and pending /result paths can carry a full
    /// snapshot. Release its event buffers before any network wait. A stalled
    /// reader must not pin the response indefinitely or cancel the executor.
    pub(in crate::gateway) async fn write_snapshot(
        self,
        stream: &mut (impl tokio::io::AsyncWrite + Unpin),
        status: &str,
        headers: &str,
    ) -> Result<()> {
        use tokio::time::timeout;
        let body = serde_json::to_vec(&self)?;
        drop(self);
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        // Match the relay's five-second idle and two-minute total read limits.
        let idle = Duration::from_secs(5);
        timeout(Duration::from_secs(120), async {
            timeout(idle, stream.write_all(head.as_bytes())).await??;
            let mut rest = body.as_slice();
            while !rest.is_empty() {
                let n = timeout(idle, stream.write(rest)).await??;
                anyhow::ensure!(n != 0, "snapshot reader closed");
                rest = &rest[n..];
            }
            timeout(idle, stream.flush()).await??;
            Ok(())
        })
        .await?
    }
}
