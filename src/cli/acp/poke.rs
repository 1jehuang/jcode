use super::*;

/// Sends a `poke` runtime command and waits for its matching result. Reader
/// ownership is required: non-matching events are dropped.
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
            // This reader-owner window spans the whole poke exchange, so any
            // event not addressed to our request id would otherwise vanish
            // silently (e.g. bg-task notifications between turns).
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
    /// daemon restart, the same way `with_reconnect` handles other slash
    /// commands. On a disconnect, reattach the session (the daemon preserves
    /// sessions across restarts), then report the original failure: a bare
    /// `/poke` or `/poke continue` may already have started a follow-up turn
    /// on the daemon side before the connection dropped, so only the
    /// idempotent controls (`status`, `off`, `stop`, `pause`) are retried.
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

    /// Stream a follow-up turn the daemon launched for a poke control, under
    /// the same rpc id and prompt id. A `session/cancel` that arrived while the
    /// poke exchange owned the reader is preserved here: the daemon already saw
    /// the cancel, so the pending turn reports cancelled instead of wiping the
    /// user's request. The flag stays cleared for genuinely new turns, where
    /// `run_prompt` resets it before sending the prompt.
    pub(super) async fn settle_poke_followup(
        &self,
        session: &DaemonSession,
        rpc_id: Value,
        prompt_id: u64,
    ) -> Result<()> {
        if session.cancel_requested.load(Ordering::SeqCst) {
            crate::logging::info("ACP: honouring a cancel that arrived during the poke exchange");
            self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                .await?;
            cleanup_prompt_state(session).await;
            let _ = Box::pin(self.drain_queued_poke_commands(session)).await;
            return Ok(());
        }
        *session.active_prompt_id.lock().await = Some(prompt_id);
        self.stream_turn_until_done(session, rpc_id, prompt_id)
            .await
    }
}
