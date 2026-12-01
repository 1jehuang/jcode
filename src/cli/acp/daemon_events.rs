//! Purpose: Forward daemon events to the client during prompts and between them.
//! Invariants: Only one reader holds the daemon socket; a reserved session reads its own replies.
//! Outbound module/file tree:
//! src/cli/acp/daemon_events.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/client_requests.rs
//! ├── src/cli/acp/event_mapper.rs
//! ├── external: serde_json [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/daemon_events.rs
//! ├── src/cli/acp/prompt_execution.rs
//! ├── src/cli/acp/session_catalog.rs
//! └── src/cli/acp/session_endpoints.rs
use super::*;

/// How often an idle reader checks that its session is still the attached one.
const IDLE_RECHECK: std::time::Duration = std::time::Duration::from_secs(2);
/// A restarting daemon is usually back within seconds; give it about two minutes.
const REATTACH_ATTEMPTS: usize = 60;
const REATTACH_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);

/// EOF or a reset socket from the daemon, as opposed to a client-side write failure.
fn daemon_connection_lost(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("Jcode daemon disconnected")
        || error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::UnexpectedEof
                )
            })
        })
}

impl AcpRuntime {
    /// Send one daemon event to the client as ACP session updates.
    pub(super) async fn forward_daemon_event(
        &self,
        session: &Arc<DaemonSession>,
        mapper: &mut EventMapper,
        event: ServerEvent,
    ) -> Result<()> {
        let id = &session.session_id;
        session.observe_own_turn_end(&event);
        // `_jcode/*` notes ride the same path, so they also flow between turns.
        self.write_ext_notes(session.ext.observe(id, &event))
            .await?;
        self.report_injected_steers(session, &event).await?;
        match event {
            ServerEvent::TokenUsage {
                input,
                cache_read_input,
                cache_creation_input,
                ..
            } => {
                let (provider, limit) = {
                    let state = session.ui_state.lock().await;
                    (
                        state.provider_name.clone().unwrap_or_default(),
                        state.context_limit(),
                    )
                };
                let used = crate::compaction::effective_context_tokens_from_usage(
                    &provider,
                    input,
                    cache_read_input,
                    cache_creation_input,
                );
                self.write_notification("session/update",json!({"sessionId":id,"update":{"sessionUpdate":"usage_update","used":used,"size":limit}})).await
            }
            event @ (ServerEvent::ModelChanged { .. }
            | ServerEvent::AvailableModelsUpdated { .. }) => {
                // The daemon strips routes from catalogs too large to broadcast, so fetch them.
                let slim = matches!(&event, ServerEvent::AvailableModelsUpdated {
                    available_models,
                    available_model_routes,
                    ..
                } if available_model_routes.is_empty() && !available_models.is_empty());
                if session.ui_state.lock().await.apply_model_event(&event) {
                    self.write_config_option_update(session).await?;
                }
                if slim {
                    session.fetch_model_catalog().await;
                }
                Ok(())
            }
            ServerEvent::History {
                id: reply,
                available_models,
                available_model_routes,
                ..
            } if session.take_catalog_fetch(reply) => {
                // Only the catalog: a model switch made since the fetch must stand.
                {
                    let mut state = session.ui_state.lock().await;
                    state.available_models = available_models;
                    state.available_model_routes = available_model_routes;
                }
                self.write_config_option_update(session).await
            }
            ServerEvent::Error {
                id: reply, message, ..
            } if session.take_catalog_fetch(reply) => {
                crate::logging::warn(&format!("ACP model catalog refresh failed: {message}"));
                Ok(())
            }
            ServerEvent::AskUser {
                request_id,
                questions,
                ..
            } => {
                self.answer_ask_user(Arc::clone(session), request_id, questions);
                Ok(())
            }
            ServerEvent::ToolApproval {
                request_id,
                tool_call_id,
                tool_name,
                input,
            } => {
                self.answer_tool_approval(
                    Arc::clone(session),
                    request_id,
                    tool_call_id,
                    tool_name,
                    input,
                );
                Ok(())
            }
            event => {
                if matches!(event, ServerEvent::Compaction { .. }) {
                    let compaction = self.client.finish_compaction(id);
                    self.write_compaction_update(id, &compaction, "completed")
                        .await?;
                }
                for update in mapper.map_event(event) {
                    self.write_notification(
                        "session/update",
                        json!({"sessionId":id,"update":update}),
                    )
                    .await?;
                }
                Ok(())
            }
        }
    }

    pub(super) async fn write_compaction_update(
        &self,
        session_id: &str,
        compaction_id: &str,
        status: &str,
    ) -> Result<()> {
        if !self.client.takes_compaction_updates() {
            return Ok(());
        }
        self.write_notification("session/update",json!({"sessionId":session_id,"update":{"sessionUpdate":"compaction_update","compactionId":compaction_id,"status":status}})).await
    }

    /// Start jcode's summary compaction. It finishes in the background; the
    /// `Compaction` event that applies it reports `completed` under the same id.
    pub(super) async fn start_compaction(
        &self,
        session: &DaemonSession,
        focus: Option<String>,
    ) -> Result<String> {
        let id = session.next_id();
        session.send(&Request::Compact { id, focus }).await?;
        let reply = control::wait(
            session,
            id,
            |event| matches!(event, ServerEvent::CompactResult { id: reply, .. } if *reply == id),
        )
        .await?;
        let ServerEvent::CompactResult {
            message, success, ..
        } = reply
        else {
            unreachable!("control::wait only accepts the compact result")
        };
        if success {
            let compaction = self.client.begin_compaction(&session.session_id);
            self.write_compaction_update(&session.session_id, &compaction, "in_progress")
                .await?;
        }
        Ok(message)
    }

    /// Read the daemon while no prompt or control owns the session, so events
    /// between turns (a background task finishing) reach the client as they
    /// happen instead of inside the next prompt's reply.
    pub(super) fn spawn_idle_events(&self, session: Arc<DaemonSession>) {
        let runtime = self.clone();
        tokio::spawn(async move {
            if let Err(error) = runtime.read_idle_events(Arc::clone(&session)).await {
                crate::logging::warn(&format!("ACP idle event reader stopped: {error:#}"));
                if daemon_connection_lost(&error) {
                    runtime.reattach_after_daemon_loss(session).await;
                }
            }
        });
    }

    /// The daemon restarted or crashed under this session. Attach it to the next
    /// daemon, so the client's later requests do not fail on a dead socket
    /// (T3 Code otherwise shows them as a sign-in error).
    async fn reattach_after_daemon_loss(&self, old: Arc<DaemonSession>) {
        let Some(cwd) = old.working_dir.clone() else {
            return;
        };
        for _ in 0..REATTACH_ATTEMPTS {
            if !self.is_attached(&old).await {
                return; // closed or replaced by the client meanwhile
            }
            match self
                .attach_existing_session(
                    old.session_id.clone(),
                    cwd.clone(),
                    false,
                    old.mcp_servers.clone(),
                )
                .await
            {
                Ok(session) => {
                    let planning = permission::enable_tool_approval(&session).await;
                    session.ui_state.lock().await.planning_mode = planning;
                    *session
                        .always_allowed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = old
                        .always_allowed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let session = Arc::new(session);
                    {
                        let mut sessions = self.sessions.lock().await;
                        if !sessions
                            .get(&old.session_id)
                            .is_some_and(|current| Arc::ptr_eq(current, &old))
                        {
                            return;
                        }
                        sessions.insert(session.session_id.clone(), Arc::clone(&session));
                    }
                    crate::logging::info(&format!(
                        "ACP session {} reattached after the daemon went away",
                        session.session_id
                    ));
                    self.spawn_idle_events(session);
                    return;
                }
                Err(error) => {
                    crate::logging::warn(&format!(
                        "ACP session {} reattach failed, retrying: {error:#}",
                        old.session_id
                    ));
                    tokio::time::sleep(REATTACH_BACKOFF).await;
                }
            }
        }
    }

    async fn is_attached(&self, session: &Arc<DaemonSession>) -> bool {
        self.sessions
            .lock()
            .await
            .get(&session.session_id)
            .is_some_and(|current| Arc::ptr_eq(current, session))
    }

    async fn read_idle_events(&self, session: Arc<DaemonSession>) -> Result<()> {
        let mut mapper = EventMapper::new(session.session_id.clone(), self.profile);
        loop {
            // Enabled before the checks below, so a handoff between them still wakes us.
            let handoff = session.reader_handoff.notified();
            tokio::pin!(handoff);
            handoff.as_mut().enable();
            if !self.is_attached(&session).await {
                return Ok(());
            }
            if session.prompt_running.load(Ordering::SeqCst) {
                tokio::select! {
                    _ = &mut handoff => {}
                    _ = tokio::time::sleep(IDLE_RECHECK) => {}
                }
                continue;
            }
            let reading = session.idle_reader.lock().await;
            if session.prompt_running.load(Ordering::SeqCst) {
                continue;
            }
            // Dropping a pending read is safe: a partial frame stays in `wire_frame`.
            let event = tokio::select! {
                biased;
                _ = &mut handoff => continue,
                _ = tokio::time::sleep(IDLE_RECHECK) => continue,
                event = session.read_event() => event?,
            };
            drop(reading);
            if !self.is_attached(&session).await {
                return Ok(());
            }
            if self.profile.is_extended() {
                self.write_jcode_extension_event(&session.session_id, &event)
                    .await?;
            }
            self.forward_daemon_event(&session, &mut mapper, event)
                .await?;
        }
    }
}
