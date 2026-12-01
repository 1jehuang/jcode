//! Purpose: Own ACP daemon session framing and bounded request writes.
//! Invariants: Partial incoming frames and deferred events survive cancelled control waits.
//! Outbound module/file tree:
//! src/cli/acp/session_wire.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! ├── external: tokio [runtime]
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! └── src/cli/commands.rs
//! Inbound consuming file tree:
//! src/cli/acp/session_wire.rs
//! └── src/cli/acp/control_routes.rs
use super::*;

impl DaemonSession {
    pub(super) fn new(
        session_id: String,
        reader: ReadHalf,
        writer: WriteHalf,
        next_request_id: u64,
    ) -> Self {
        Self {
            session_id,
            reader: Mutex::new(BufReader::new(reader)),
            wire_frame: Mutex::new(Vec::new()),
            writer: Mutex::new(writer),
            next_request_id: AtomicU64::new(next_request_id),
            active_prompt_id: std::sync::Mutex::new(None),
            deferred: Default::default(),
            control_owner: Mutex::new(()),
            cancel_notify: tokio::sync::Notify::new(),
            control_timeout: control::CONTROL_TIMEOUT,
            prompt_running: AtomicBool::new(false),
            cancel_requested: AtomicBool::new(false),
            ui_state: Mutex::new(SessionUiState::default()),
            working_dir: None,
            active_skill: Mutex::new(None),
            reader_handoff: tokio::sync::Notify::new(),
            idle_reader: Mutex::new(()),
            always_allowed: Default::default(),
            prompt_queued: AtomicBool::new(false),
            own_turn: Default::default(),
            catalog_fetch: Default::default(),
            ext: Default::default(),
            mcp_servers: Default::default(),
        }
    }

    pub(super) fn with_working_dir(self, working_dir: PathBuf) -> Self {
        Self {
            working_dir: Some(working_dir),
            ..self
        }
    }

    pub(super) fn skills(&self) -> crate::skill::SkillRegistry {
        crate::skill::SkillRegistry::load_for_working_dir(self.working_dir.as_deref())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn with_ui_state(self, state: SessionUiState) -> Self {
        Self {
            ui_state: Mutex::new(state),
            ..self
        }
    }

    pub(super) fn next_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn set_active_prompt(&self, id: u64) {
        *self
            .active_prompt_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(id);
    }

    /// Record the daemon turn a prompt sent. Returns the previous one if its
    /// end was never seen (its prompt stopped early; it may still run).
    pub(super) fn begin_own_turn(&self, id: u64) -> Option<u64> {
        self.own_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(id)
            .filter(|previous| *previous != id)
    }

    pub(super) fn end_own_turn(&self) {
        *self.own_turn.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Between prompts: the turn an early-stopped prompt left running ended.
    pub(super) fn observe_own_turn_end(&self, event: &ServerEvent) {
        let (ServerEvent::Done { id } | ServerEvent::Error { id, .. }) = event else {
            return;
        };
        let mut own = self.own_turn.lock().unwrap_or_else(|e| e.into_inner());
        if *own == Some(*id) {
            *own = None;
        }
    }

    /// Ask for the full catalog without waiting; the reply comes back as an event.
    /// One fetch at a time, unless the last went unanswered past the control timeout.
    pub(super) async fn fetch_model_catalog(&self) {
        let id = {
            let mut fetch = self.catalog_fetch.lock().unwrap_or_else(|e| e.into_inner());
            if fetch.is_some_and(|(_, at)| at.elapsed() < self.control_timeout) {
                return;
            }
            let id = self.next_id();
            *fetch = Some((id, tokio::time::Instant::now()));
            id
        };
        let request = Request::GetModelCatalog {
            id,
            subscribe_usage_updates: false,
        };
        if let Err(error) = self.send(&request).await {
            self.take_catalog_fetch(id);
            crate::logging::warn(&format!("ACP model catalog refresh not sent: {error:#}"));
        }
    }

    /// Whether `id` answers the pending catalog fetch; clears it if so.
    pub(super) fn take_catalog_fetch(&self, id: u64) -> bool {
        let mut fetch = self.catalog_fetch.lock().unwrap_or_else(|e| e.into_inner());
        let answered = fetch.is_some_and(|(pending, _)| pending == id);
        if answered {
            *fetch = None;
        }
        answered
    }

    pub(super) async fn send(&self, request: &Request) -> Result<()> {
        let mut json = serde_json::to_string(request)?;
        json.push('\n');
        tokio::time::timeout(self.control_timeout, async {
            if !matches!(
                request,
                Request::Cancel { .. } | Request::CancelSoftInterrupts { .. }
            ) && self.cancel_requested.load(Ordering::SeqCst)
            {
                anyhow::bail!("ACP request cancelled before send");
            }
            // A reserved session reads its own replies: stop the between-turn reader first.
            if self.prompt_running.load(Ordering::SeqCst) {
                self.reader_handoff.notify_waiters();
                drop(self.idle_reader.lock().await);
            }
            let mut writer = self.writer.lock().await;
            writer.write_all(json.as_bytes()).await?;
            writer.flush().await?;
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("ACP daemon write timed out; execution outcome may be unknown")??;
        Ok(())
    }

    pub(super) async fn read_event(&self) -> Result<ServerEvent> {
        if let Some(event) = self
            .deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
        {
            return Ok(event);
        }
        let mut line = self.wire_frame.lock().await;
        let mut reader = self.reader.lock().await;
        let n = reader.read_until(b'\n', &mut *line).await?;
        let line = String::from_utf8(std::mem::take(&mut *line))?;
        if n == 0 {
            anyhow::bail!("Jcode daemon disconnected");
        }
        let event = serde_json::from_str(&line)
            .with_context(|| format!("failed to decode Jcode daemon event: {}", line.trim_end()))?;
        Ok(super::super::commands::unwrap_turn_event(event))
    }
}
