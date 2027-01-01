//! Keep reading the daemon socket while no ACP request is consuming it.
//!
//! The daemon pushes swarm snapshots, notifications and todo updates to every
//! attached client, including between prompts. Without a reader those events
//! pile up in the daemon's unbounded per-client queue. The idle drain maps
//! what it can onto session updates and discards the rest. Any request that
//! reads daemon responses first takes a [`ForegroundGuard`], which pauses the
//! drain so it can never consume a response meant for that request.

use super::*;
use std::sync::Weak;
use std::sync::atomic::AtomicUsize;
use tokio::sync::Notify;

#[derive(Debug, Default)]
pub(super) struct IdleDrain {
    /// Requests currently reading daemon events in the foreground.
    foreground: AtomicUsize,
    /// Wakes the drain so it releases the reader for a foreground request.
    foreground_wanted: Notify,
    /// Wakes the drain after a foreground request finished.
    foreground_released: Notify,
    started: AtomicBool,
    closed: AtomicBool,
    /// Session state shared by the prompt and idle event mappers.
    pub(super) activity: Arc<std::sync::Mutex<SessionActivity>>,
    /// Request ids of outbound `decision_response` messages whose `Done` is
    /// only an acknowledgment, never a turn end.
    pub(super) decision_ack_ids: Mutex<HashSet<u64>>,
}

impl IdleDrain {
    fn foreground_active(&self) -> bool {
        self.foreground.load(Ordering::SeqCst) > 0
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Stop the drain for a session that is closed or replaced.
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.foreground_wanted.notify_one();
        self.foreground_released.notify_one();
    }
}

/// Exclusive use of the daemon event stream for one foreground request.
pub(super) struct ForegroundGuard<'a> {
    drain: &'a IdleDrain,
}

impl Drop for ForegroundGuard<'_> {
    fn drop(&mut self) {
        self.drain.foreground.fetch_sub(1, Ordering::SeqCst);
        self.drain.foreground_released.notify_one();
    }
}

impl DaemonSession {
    /// Pause the idle drain before sending a request whose response is read
    /// from the event stream. Waiting for the reader lock once guarantees the
    /// drain has let go of the socket before the request goes out.
    pub(super) async fn foreground(&self) -> ForegroundGuard<'_> {
        self.idle.foreground.fetch_add(1, Ordering::SeqCst);
        self.idle.foreground_wanted.notify_one();
        drop(self.reader.lock().await);
        ForegroundGuard { drain: &self.idle }
    }
}

impl AcpRuntime {
    pub(super) fn client_capabilities(&self) -> AcpClientCapabilities {
        *self
            .client_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn event_mapper(&self, session: &DaemonSession) -> EventMapper {
        EventMapper::new(session.session_id.clone(), self.profile)
            .with_client_capabilities(self.client_capabilities())
            .with_activity(session.idle.activity.clone())
    }

    /// Register a session with the runtime and start draining its socket.
    pub(super) async fn register_session(&self, session: DaemonSession) {
        let session = Arc::new(session);
        self.start_idle_drain(&session);
        if let Some(previous) = self
            .sessions
            .lock()
            .await
            .insert(session.session_id.clone(), session)
        {
            previous.idle.close();
        }
    }

    pub(super) fn start_idle_drain(&self, session: &Arc<DaemonSession>) {
        if session.idle.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let runtime = self.clone();
        let session = Arc::downgrade(session);
        tokio::spawn(async move { runtime.run_idle_drain(session).await });
    }

    async fn run_idle_drain(&self, session: Weak<DaemonSession>) {
        let mut mapper = None;
        let mut eof_retired = false;
        loop {
            let Some(session) = session.upgrade() else {
                return;
            };
            let drain = &session.idle;
            if drain.is_closed() {
                // The session is gone: its forwarded questions can never be
                // answered, so retire their waiters before leaving.
                self.cancel_pending_requests(&session.session_id).await;
                return;
            }
            if drain.foreground_active() {
                drain.foreground_released.notified().await;
                continue;
            }
            let has_data = {
                let mut reader = session.reader.lock().await;
                if drain.foreground_active() || drain.is_closed() {
                    continue;
                }
                // `fill_buf` is cancel safe: yielding to a foreground request
                // never loses a partially received event.
                tokio::select! {
                    biased;
                    _ = drain.foreground_wanted.notified() => continue,
                    filled = reader.fill_buf() => filled.is_ok_and(|buffer| !buffer.is_empty()),
                }
            };
            // A request that queued up for the reader meanwhile owns the next
            // event. Its request is not sent yet, so this event is not its reply.
            if has_data && !drain.foreground_active() {
                match session.read_event().await {
                    Ok(event) => {
                        let mapper = mapper.get_or_insert_with(|| self.event_mapper(&session));
                        eof_retired = false;
                        if let Err(err) = self.write_idle_event(&session, mapper, event).await {
                            crate::logging::warn(&format!(
                                "ACP: stopping idle drain for {}: {err:#}",
                                session.session_id
                            ));
                            return;
                        }
                        continue;
                    }
                    Err(err) if err.downcast_ref::<serde_json::Error>().is_some() => continue,
                    Err(_) => {}
                }
            } else if has_data {
                continue;
            }
            // The socket is closed. A later request reconnects or reports the
            // failure, so wait for it instead of spinning on EOF. A question
            // forwarded while the socket was alive can never be answered now,
            // so retire it once instead of leaving its waiter behind.
            if !eof_retired {
                eof_retired = true;
                self.cancel_pending_requests(&session.session_id).await;
            }
            tokio::select! {
                _ = drain.foreground_released.notified() => {}
                _ = drain.foreground_wanted.notified() => {}
            }
        }
    }

    pub(super) async fn write_idle_event(
        &self,
        session: &Arc<DaemonSession>,
        mapper: &mut EventMapper,
        event: ServerEvent,
    ) -> Result<()> {
        if self.profile.is_extended() {
            self.write_jcode_extension_event(&session.session_id, &event)
                .await?;
        }
        // Idle-forwarded elicitations would outlive their tool or turn: the
        // prompt loop retires them on the same events, and a client that never
        // answers would otherwise keep the spawned waiter and its pending entry
        // alive for the rest of the session. The daemon also answers our own
        // `decision_response` with a bare `Done { id }`, which acknowledges the
        // answer instead of ending a turn: dismissing pending forms there would
        // dismiss a question that is already waiting.
        match &event {
            ServerEvent::ToolDone { id, .. } => {
                self.cancel_pending_requests_for_tool(&session.session_id, id)
                    .await;
            }
            ServerEvent::Done { id } => {
                if !session.idle.decision_ack_ids.lock().await.remove(id) {
                    self.cancel_pending_requests(&session.session_id).await;
                }
            }
            _ => {}
        }
        // A background task can wake an attached session between prompts, when
        // this drain owns the reader. `EventMapper` has no decision form to
        // send, so the event would be dropped and `ask_user` would wait out its
        // timeout. Forward it the same way the prompt loop does.
        if let ServerEvent::DecisionRequest {
            request_id,
            question,
            tool_call_id,
            options,
        } = event
        {
            self.clone()
                .spawn_decision_request(session, request_id, question, tool_call_id, options)
                .await;
            return Ok(());
        }
        let updates = mapper.map_event_routed(event);
        self.write_routed_updates(&session.session_id, updates)
            .await
    }

    /// Write mapped updates, addressing nested subagent updates to the child
    /// session that owns them.
    pub(super) async fn write_routed_updates(
        &self,
        session_id: &str,
        updates: Vec<RoutedUpdate>,
    ) -> Result<()> {
        for RoutedUpdate {
            session_id: target,
            update,
        } in updates
        {
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": target.as_deref().unwrap_or(session_id),
                    "update": update,
                }),
            )
            .await?;
        }
        Ok(())
    }
}
