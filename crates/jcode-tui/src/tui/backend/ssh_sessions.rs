//! Transport helpers for SSH session controls. IDs are opaque server values.
use super::*;

impl RemoteConnection {
    pub(super) async fn verify_ssh_ready(&mut self, deadline: Duration) -> Result<()> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        tokio::time::timeout(deadline, async {
            self.send_request(Request::Ping { id }).await?;
            // Before Subscribe, only our Pong is valid. Bound the frame and
            // preserve bytes buffered after its newline for the event reader.
            let mut frame = Vec::new();
            loop {
                let available = self.reader.fill_buf().await?;
                if available.is_empty() {
                    anyhow::bail!("SSH transport closed before the remote daemon was ready");
                }
                let newline = available.iter().position(|byte| *byte == b'\n');
                let count = newline.map_or(available.len(), |index| index + 1);
                if frame.len() + count > 8192 {
                    anyhow::bail!("SSH readiness reply exceeds 8192 bytes");
                }
                frame.extend_from_slice(&available[..count]);
                self.reader.consume(count);
                if newline.is_some() {
                    break;
                }
            }
            match serde_json::from_slice::<ServerEvent>(&frame)? {
                ServerEvent::Pong {
                    id: reply_id,
                    native_ssh_protocol: Some(1),
                    ..
                } if reply_id == id => Ok(()),
                _ => anyhow::bail!("invalid SSH daemon readiness reply"),
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("SSH daemon readiness timed out"))?
    }

    /// Switch the existing SSH connection, without consulting a local session file.
    /// Returning the request ID lets navigation roll back on a rejected resume.
    pub async fn resume_ssh_session(&mut self, session_id: &str) -> Result<u64> {
        let id = self.next_request_id;
        self.resume_session(session_id).await?;
        Ok(id)
    }

    /// A deliberate catch-up replay must not be discarded as bootstrap duplication.
    pub async fn refresh_ssh_history(&mut self) -> Result<u64> {
        let id = self.request_history().await?;
        self.has_loaded_history = false;
        Ok(id)
    }
}
