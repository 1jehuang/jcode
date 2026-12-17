use super::*;

/// Sends a `poke` runtime command and waits for its matching result. Reader
/// ownership is required: non-matching events are logged and discarded.
pub(super) async fn exchange_poke_control(
    session: &DaemonSession,
    arg: Option<String>,
) -> Result<(u64, Value, String)> {
    let args = arg.into_iter().collect::<Vec<_>>();
    let id = session.next_id();
    session
        .send(&Request::RuntimeCommand {
            id,
            command: "poke".to_string(),
            args,
        })
        .await?;
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::RuntimeCommandResult {
                id: event_id,
                data,
                message,
                ..
            } if event_id == id => return Ok((id, data, message)),
            ServerEvent::Error {
                id: event_id,
                message,
                ..
            } if event_id == id => anyhow::bail!(message),
            ServerEvent::Notification { message, .. } => {
                crate::logging::warn(&format!(
                    "ACP poke exchange dropped notification: {message}"
                ));
            }
            other => {
                crate::logging::warn(&format!("ACP poke exchange dropped event: {other:?}"));
            }
        }
    }
}

impl AcpRuntime {
    /// A poke exchange on an idle session can hit a socket that died with a
    /// daemon restart. Retry only idempotent controls after reattaching.
    pub(super) async fn exchange_poke_control_reconnecting(
        &self,
        session: &DaemonSession,
        arg: Option<String>,
    ) -> Result<(u64, Value, String)> {
        match exchange_poke_control(session, arg.clone()).await {
            Err(err) if is_daemon_disconnect(&err) => {
                self.reconnect_session(session).await.with_context(|| {
                    format!("{err:#}; reattaching to the restarted daemon failed")
                })?;
                let retryable = arg
                    .as_deref()
                    .is_some_and(|arg| matches!(arg, "status" | "off" | "stop" | "pause"));
                if retryable {
                    exchange_poke_control(session, arg).await
                } else {
                    Err(err)
                }
            }
            other => other,
        }
    }

    pub(super) async fn run_poke_command(
        &self,
        rpc_id: Value,
        session: Arc<DaemonSession>,
        arg: Option<String>,
    ) -> Result<()> {
        session.cancel_requested.store(false, Ordering::SeqCst);
        let (prompt_id, data, message) =
            match self.exchange_poke_control_reconnecting(&session, arg).await {
                Ok(result) => result,
                Err(err) => {
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, format!("{err:#}"))
                        .await?;
                    cleanup_prompt_state(&session).await;
                    self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
                    return Ok(());
                }
            };

        self.write_notification(
            "session/update",
            json!({
                "sessionId": session.session_id,
                "update": agent_message_chunk(message),
            }),
        )
        .await?;

        if data.get("started").and_then(Value::as_bool) != Some(true) {
            self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
                .await?;
            cleanup_prompt_state(&session).await;
            self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
            return Ok(());
        }

        self.settle_poke_followup(&session, rpc_id, prompt_id).await
    }

    /// Stream a follow-up turn the daemon launched for a poke control under
    /// the same ACP request and daemon prompt ids.
    pub(super) async fn settle_poke_followup(
        &self,
        session: &DaemonSession,
        rpc_id: Value,
        prompt_id: u64,
    ) -> Result<()> {
        if session.cancel_requested.load(Ordering::SeqCst) {
            self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                .await?;
            cleanup_prompt_state(session).await;
            self.log_poke_drain_failure(Box::pin(self.drain_queued_poke_commands(session)).await);
            return Ok(());
        }
        *session.active_prompt_id.lock().await = Some(prompt_id);
        self.stream_turn_until_done(session, rpc_id, prompt_id)
            .await
    }

    pub(super) fn log_poke_drain_failure(&self, result: Result<()>) {
        if let Err(err) = result {
            crate::logging::warn(&format!(
                "ACP: settling queued poke controls failed: {err:#}"
            ));
        }
    }

    /// Replay controls queued while another prompt owned the session reader.
    pub(super) async fn drain_queued_poke_commands(&self, session: &DaemonSession) -> Result<()> {
        loop {
            let entry = session.queued_poke_commands.lock().await.pop_front();
            let Some((rpc_id, arg)) = entry else {
                return Ok(());
            };
            if session
                .prompt_running
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                session
                    .queued_poke_commands
                    .lock()
                    .await
                    .push_front((rpc_id, arg));
                return Ok(());
            }
            match self.exchange_poke_control_reconnecting(session, arg).await {
                Ok((prompt_id, data, message)) => {
                    self.write_notification(
                        "session/update",
                        json!({
                            "sessionId": session.session_id,
                            "update": agent_message_chunk(message),
                        }),
                    )
                    .await?;
                    if data.get("started").and_then(Value::as_bool) == Some(true) {
                        self.settle_poke_followup(session, rpc_id, prompt_id)
                            .await?;
                    } else {
                        self.write_result(
                            rpc_id,
                            prompt_response("end_turn", &TurnUsage::default()),
                        )
                        .await?;
                        cleanup_prompt_state(session).await;
                    }
                }
                Err(err) => {
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, format!("{err:#}"))
                        .await?;
                    cleanup_prompt_state(session).await;
                }
            }
        }
    }
}
