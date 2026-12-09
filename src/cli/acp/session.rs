//! One ACP session's daemon connection: state, read pump, request waiters.

use super::{AcpProfile, EventMapper, SessionUiState};
use crate::protocol::{Request, ServerEvent};
use crate::transport::{ReadHalf, WriteHalf};
use anyhow::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc};

type PumpedEvent = Result<ServerEvent, String>;

pub(super) struct DaemonSession {
    pub(super) session_id: String,
    /// Whole daemon events delivered by this session's read pump. The pump
    /// task owns the socket because `read_line` is not cancel-safe.
    events: Mutex<mpsc::Receiver<PumpedEvent>>,
    writer: Mutex<WriteHalf>,
    next_request_id: AtomicU64,
    pub(super) active_prompt_id: Mutex<Option<u64>>,
    pub(super) prompt_running: AtomicBool,
    /// Set by `session/cancel` while a prompt is running; scoped to that prompt.
    pub(super) cancel_requested: AtomicBool,
    pub(super) ui_state: Mutex<SessionUiState>,
    /// Workspace root reported by the ACP client, used to compose the
    /// project-local skill overlay for slash-skill resolution.
    pub(super) working_dir: Option<PathBuf>,
    /// Sticky skill selection, resent with every prompt. The daemon treats a
    /// missing `active_skill` as "clear the selection", mirroring the TUI.
    pub(super) active_skill: Mutex<Option<String>>,
    /// Persistent event mapper state for this session. Subagent announcements
    /// and deduplicated state patches must survive across prompts, so the
    /// mapper lives on the session rather than per turn.
    pub(super) mapper: std::sync::Mutex<EventMapper>,
    /// History-kind daemon events that arrived while no prompt was running.
    /// The ACP spec forbids message/tool updates outside a turn, but dropping
    /// them would silently discard conversation content (F-3), so they wait
    /// here and replay at the next turn start.
    pub(super) deferred_history: std::sync::Mutex<Vec<ServerEvent>>,
}

impl DaemonSession {
    pub(super) fn new(
        session_id: String,
        reader: ReadHalf,
        writer: WriteHalf,
        next_request_id: u64,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<PumpedEvent>(256);
        tokio::spawn(session_read_pump(BufReader::new(reader), tx));
        let mapper_session_id = session_id.clone();
        Self {
            session_id,
            events: Mutex::new(rx),
            writer: Mutex::new(writer),
            next_request_id: AtomicU64::new(next_request_id),
            active_prompt_id: Mutex::new(None),
            prompt_running: AtomicBool::new(false),
            cancel_requested: AtomicBool::new(false),
            ui_state: Mutex::new(SessionUiState::default()),
            working_dir: None,
            active_skill: Mutex::new(None),
            mapper: std::sync::Mutex::new(EventMapper::new(
                mapper_session_id,
                AcpProfile::Standard,
                false,
                false,
            )),
            deferred_history: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Configure the session's mapper after the profile and client
    /// capabilities are known. Safe to call again; the ACP profile and
    /// capability are fixed for the whole connection.
    pub(super) fn configure_mapper(
        self,
        profile: AcpProfile,
        notices_enabled: bool,
        subagents_supported: bool,
        compaction_enabled: bool,
        plan_supported: bool,
    ) -> Self {
        self.mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reconfigure(
                profile,
                notices_enabled,
                subagents_supported,
                compaction_enabled,
                plan_supported,
            );
        self
    }

    #[cfg(test)]
    pub(super) fn configure_mapper_for_tests(self, notices_enabled: bool) -> Self {
        self.mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reconfigure(AcpProfile::Standard, notices_enabled, false, false, false);
        self
    }

    /// Test-only: set every mapper knob in one call, mirroring the live
    /// `initialize` reconfiguration that happens once capabilities are known.
    #[cfg(test)]
    pub(super) fn reconfigure_mapper_for_tests(
        self,
        profile: AcpProfile,
        notices_enabled: bool,
        compaction_enabled: bool,
    ) -> Self {
        self.mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reconfigure(profile, notices_enabled, false, compaction_enabled, false);
        self
    }

    /// Adopt the daemon-assigned session id on the probe session used during
    /// subscribe/attach, keeping the read pump and request counter.
    pub(super) fn finalize(mut self, session_id: String) -> Self {
        self.mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_session_id(session_id.clone());
        self.session_id = session_id;
        self
    }

    pub(super) fn with_working_dir(self, working_dir: PathBuf) -> Self {
        self.mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_working_dir(working_dir.display().to_string());
        Self {
            working_dir: Some(working_dir),
            ..self
        }
    }

    pub(super) fn with_ui_state(self, state: SessionUiState) -> Self {
        Self {
            ui_state: Mutex::new(state),
            ..self
        }
    }

    pub(super) fn next_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) async fn send(&self, request: &Request) -> Result<()> {
        let mut json = serde_json::to_string(request)?;
        json.push('\n');
        let mut writer = self.writer.lock().await;
        writer.write_all(json.as_bytes()).await?;
        writer.flush().await?;
        Ok(())
    }

    pub(super) async fn read_event(&self) -> Result<ServerEvent> {
        match self.events.lock().await.recv().await {
            Some(Ok(event)) => Ok(event),
            Some(Err(err)) => anyhow::bail!(err),
            None => anyhow::bail!("Jcode daemon disconnected"),
        }
    }

    /// Non-blocking variant for the idle drain: `None` when no event is
    /// queued or another task holds the receiver.
    pub(super) fn try_read_event(&self) -> Option<ServerEvent> {
        let mut receiver = match self.events.try_lock() {
            Ok(receiver) => receiver,
            Err(_) => return None,
        };
        match receiver.try_recv() {
            Ok(Ok(event)) => Some(event),
            Ok(Err(err)) => {
                // The pump hit a decode or I/O failure while no prompt was
                // running; the next prompt's blocking read surfaces it.
                crate::logging::warn(&format!(
                    "Discarding Jcode daemon event received while idle: {err}"
                ));
                None
            }
            Err(_) => None,
        }
    }

    /// Structural check for conversation-content events without touching the
    /// mapper (map_event mutates dedup and tool bookkeeping, so calling it
    /// twice for one event would corrupt that state).
    ///
    /// Notifications and KV-cache misses become conversation text only for
    /// clients without the notices capability; a notices-capable client
    /// receives a notice, which is legal outside a turn and must not wait for
    /// the next prompt. MemoryInjected follows the same rule: with notices it
    /// maps to a legal notice (another client may run a turn on this session
    /// while we idle), and without them it degrades to an agent message chunk
    /// that must stay inside a turn.
    pub(super) fn event_carries_history(&self, event: &ServerEvent) -> bool {
        if matches!(
            event,
            ServerEvent::Notification { .. }
                | ServerEvent::KvCacheMiss { .. }
                | ServerEvent::MemoryInjected { .. }
        ) {
            return !self
                .mapper
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .notices_enabled();
        }
        // A Compaction the mapper downgrades to a plain agent message is
        // conversation text and must wait for the next prompt, like any
        // other chat turn; supported compaction updates stay forwardable
        // because they are session-level, not conversation history.
        if matches!(event, ServerEvent::Compaction { .. }) {
            return self
                .mapper
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .compaction_becomes_text();
        }
        matches!(
            event,
            ServerEvent::TextDelta { .. }
                | ServerEvent::TextReplace { .. }
                | ServerEvent::TextSuffixReplace { .. }
                | ServerEvent::ReasoningDelta { .. }
                | ServerEvent::GeneratedImage { .. }
                | ServerEvent::ToolStart { .. }
                | ServerEvent::ToolInput { .. }
                | ServerEvent::ToolExec { .. }
                | ServerEvent::ToolDone { .. }
                | ServerEvent::PeerUserMessage { .. }
                | ServerEvent::McpStatus { .. }
        )
    }
}

/// Owns one daemon connection's line reading. `read_line` is not
/// cancel-safe, so it must live in a task that is never cancelled mid-line;
/// consumers receive whole events through the channel. EOF closes the
/// channel, which surfaces to `read_event` as a disconnect.
async fn session_read_pump(mut reader: BufReader<ReadHalf>, tx: mpsc::Sender<PumpedEvent>) {
    let mut line = String::new();
    loop {
        line.clear();
        // On Windows the transport split means dropping the write half never
        // signals EOF to this read, so a dropped session would otherwise park
        // here until the daemon speaks next. `tx.closed()` resolves when all
        // receivers drop and ends the pump without touching the connection
        // semantics of a live session.
        let read = tokio::select! {
            biased;
            () = tx.closed() => return,
            read = reader.read_line(&mut line) => read,
        };
        let pumped: PumpedEvent = match read {
            Ok(0) => return,
            Ok(_) => match serde_json::from_str::<ServerEvent>(&line) {
                Ok(event) => Ok(crate::cli::commands::unwrap_turn_event(event)),
                Err(err) => Err(format!(
                    "failed to decode Jcode daemon event: {} ({err})",
                    line.trim_end(),
                )),
            },
            Err(err) => Err(err.to_string()),
        };
        // Decode and I/O failures fail only the pending read, matching the
        // inline reader this pump replaced; the connection stays up for the
        // next prompt. A dropped receiver ends the pump.
        if tx.send(pumped).await.is_err() {
            return;
        }
    }
}

/// Stdin counterpart of the session pumps: a dedicated task owns `read_line`
/// so the main loop's `select!` never cancels a read mid-line.
pub(super) async fn read_stdin_lines(
    mut reader: BufReader<tokio::io::Stdin>,
    tx: mpsc::Sender<Result<String, String>>,
) {
    let mut line = String::new();
    loop {
        line.clear();
        let pumped: Result<String, String> = match reader.read_line(&mut line).await {
            Ok(0) => return,
            Ok(_) => Ok(line.clone()),
            Err(err) => Err(err.to_string()),
        };
        if tx.send(pumped).await.is_err() {
            return;
        }
    }
}

pub(super) async fn cleanup_prompt_state(session: &DaemonSession) {
    {
        let mut active = session.active_prompt_id.lock().await;
        *active = None;
    }
    session.cancel_requested.store(false, Ordering::SeqCst);
    session.prompt_running.store(false, Ordering::SeqCst);
}

#[cfg_attr(not(all(unix, test)), expect(dead_code))]
pub(super) async fn wait_for_done(session: &DaemonSession, request_id: u64) -> Result<()> {
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::Done { id } if id == request_id => return Ok(()),
            ServerEvent::Error { id, message, .. } if id == request_id => anyhow::bail!(message),
            _ => {}
        }
    }
}

#[expect(dead_code)]
pub(super) async fn request_history(session: &DaemonSession) -> Result<ServerEvent> {
    let id = session.next_id();
    session.send(&Request::GetHistory { id }).await?;
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            event @ ServerEvent::History { id: event_id, .. } if event_id == id => {
                return Ok(event);
            }
            ServerEvent::Error {
                id: event_id,
                message,
                ..
            } if event_id == id => anyhow::bail!(message),
            _ => {}
        }
    }
}

#[expect(dead_code)]
pub(super) async fn request_model_catalog(session: &DaemonSession) -> Result<ServerEvent> {
    let id = session.next_id();
    session
        .send(&Request::GetModelCatalog {
            id,
            subscribe_usage_updates: false,
        })
        .await?;
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            event @ ServerEvent::History { id: event_id, .. } if event_id == id => {
                return Ok(event);
            }
            ServerEvent::Error {
                id: event_id,
                message,
                ..
            } if event_id == id => anyhow::bail!(message),
            _ => {}
        }
    }
}

pub(super) async fn wait_for_model_changed(session: &DaemonSession, request_id: u64) -> Result<()> {
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::ModelChanged {
                id,
                model,
                provider_name,
                error,
                ..
            } if id == request_id => {
                if let Some(error) = error {
                    anyhow::bail!(error);
                }
                let mut state = session.ui_state.lock().await;
                state.model = Some(model);
                if provider_name.is_some() {
                    state.provider_name = provider_name;
                }
                return Ok(());
            }
            ServerEvent::Error { id, message, .. } if id == request_id => {
                anyhow::bail!(message)
            }
            _ => {}
        }
    }
}

pub(super) async fn wait_for_effort_changed(
    session: &DaemonSession,
    request_id: u64,
) -> Result<()> {
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::ReasoningEffortChanged {
                id,
                effort,
                model,
                error,
            } if id == request_id => {
                if let Some(error) = error {
                    anyhow::bail!(error);
                }
                let mut state = session.ui_state.lock().await;
                state.reasoning_effort = effort;
                if let Some(model) = model {
                    state.model = Some(model);
                }
                return Ok(());
            }
            ServerEvent::Error { id, message, .. } if id == request_id => {
                anyhow::bail!(message)
            }
            _ => {}
        }
    }
}
