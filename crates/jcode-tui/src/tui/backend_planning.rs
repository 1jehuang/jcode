//! Acknowledged planning transitions for the attached runtime session.
//! Inbound: remote /plan. Outbound: typed Request and bounded wire-event buffering.
use super::*;

#[cfg(test)]
#[path = "backend_planning_tests.rs"]
mod tests;

impl RemoteConnection {
    /// A lost response is an unknown transition outcome. Never launch a prompt
    /// or retry the mutation automatically after this method returns an error.
    pub async fn set_planning_mode_and_wait(&mut self, enabled: bool) -> Result<()> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        let expected_session = self.session_id.clone();
        anyhow::ensure!(
            expected_session.is_some(),
            "Planning requires an attached session"
        );
        tokio::time::timeout(Duration::from_secs(30), async {
            self.send_request(Request::SetPlanningMode { id, enabled }).await?;
            let mut deferred_bytes = self.deferred_events.iter().try_fold(0usize, |total, event| -> Result<usize> {
                Ok(total.saturating_add(serde_json::to_vec(event)?.len()))
            })?;
            loop {
                match self.next_wire_event().await {
                    RemoteRead::Event(ServerEvent::Done { id: reply }) if reply == id => {
                        anyhow::ensure!(self.session_id == expected_session, "Session changed while planning mode was being acknowledged");
                        return Ok(());
                    }
                    RemoteRead::Event(ServerEvent::Error { id: reply, message, .. }) if reply == id => {
                        anyhow::bail!("Planning mode was rejected: {message}");
                    }
                    RemoteRead::Event(event) => {
                        // Bound count and serialized memory. Preserve the event
                        // that reaches the cap so ordinary event handling can resume.
                        let bytes = serde_json::to_vec(&event)?.len();
                        deferred_bytes = deferred_bytes.saturating_add(bytes);
                        self.deferred_events.push_back(event);
                        anyhow::ensure!(self.deferred_events.len() <= 256 && deferred_bytes <= 16 * 1024 * 1024,
                            "Planning acknowledgement interrupted by event backlog. Mode outcome is unknown; no planning prompt was sent");
                    }
                    RemoteRead::Disconnected(reason) => anyhow::bail!("Planning acknowledgement lost: {reason:?}. Mode outcome is unknown; no planning prompt was sent"),
                }
            }
        }).await.map_err(|_| anyhow::anyhow!("Planning acknowledgement timed out. Mode outcome is unknown; no planning prompt was sent"))?
    }
}
