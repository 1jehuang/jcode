use super::*;

impl RemoteConnection {
    /// Ask the server to truncate the active session to a 1-based message index.
    pub async fn rewind(&mut self, message_index: usize) -> Result<u64> {
        let id = self.next_request_id;
        let request = Request::Rewind { id, message_index };
        self.next_request_id += 1;

        // The server responds by sending a fresh History payload for the same
        // session. Allow that payload to replace the current display state even
        // though this connection has already completed its initial bootstrap.
        self.has_loaded_history = false;
        self.send_request(request).await?;
        Ok(id)
    }

    /// Ask the server to undo the most recent rewind for the active session.
    pub async fn rewind_undo(&mut self) -> Result<u64> {
        let id = self.next_request_id;
        self.next_request_id += 1;

        // The server responds by sending a fresh History payload for the same
        // session. Allow that payload to replace the current display state.
        self.has_loaded_history = false;
        self.send_request(Request::RewindUndo { id }).await?;
        Ok(id)
    }

    pub fn supports_rewind_checkpoints(&self) -> bool {
        self.server_accepts_rewind
    }

    pub async fn list_rewind_checkpoints(&mut self) -> Result<u64> {
        anyhow::ensure!(
            self.server_accepts_rewind,
            "Server does not support checkpoint rewind"
        );
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.send_request(Request::ListRewindCheckpoints { id })
            .await?;
        Ok(id)
    }

    pub async fn rewind_checkpoint(
        &mut self,
        checkpoint_id: String,
        mode: crate::protocol::RewindMode,
    ) -> Result<u64> {
        anyhow::ensure!(
            self.server_accepts_rewind,
            "Server does not support checkpoint rewind"
        );
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.send_request(Request::RewindCheckpoint {
            id,
            checkpoint_id,
            mode,
        })
        .await?;
        if mode.restores_conversation() {
            self.has_loaded_history = false;
        }
        Ok(id)
    }
}

#[cfg(test)]
#[path = "backend_rewind_tests.rs"]
mod tests;
