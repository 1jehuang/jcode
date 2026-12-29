use super::*;

/// Sends a `poke` runtime command and waits for its matching result. Reader
/// ownership is required: non-matching events are dropped.
pub(super) async fn exchange_poke_control(
    runtime: &AcpRuntime,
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
                id: reply_id,
                ref data,
                ref message,
                ..
            } => {
                if reply_id == id {
                    return Ok((id, data.clone(), message.clone()));
                }
                // Another poke control's reply arrived while this exchange
                // owned the reader; route it so its request still settles.
                if !runtime
                    .settle_mid_stream_poke_reply(session, reply_id, data.clone(), message.clone())
                    .await?
                {
                    crate::logging::warn(&format!(
                        "ACP poke exchange dropped event: id={reply_id}"
                    ));
                }
            }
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

/// True for a queued poke control that can start a follow-up turn once the
/// daemon is idle: bare `/poke`, `/poke continue`, and `/poke resume`. Such a
/// control must stay for the end-of-turn drain, the only route that can
/// stream a turn the daemon started for it.
pub(super) fn poke_arg_starts_turn(arg: Option<&str>) -> bool {
    matches!(arg, None | Some("continue") | Some("resume"))
}

/// True for a queued poke control that disables the loop, mirroring the
/// daemon's `control`: `off` and `stop` turn poke off outright and `pause`
/// suspends it. Forwarding such a control supersedes the older turn-starting
/// entries queued before it: replaying them would undo the stop the user
/// just made (greptile PRRT_kwDOQz8JRs7KJKUa). `status` is read-only and
/// supersedes nothing.
pub(super) fn poke_arg_disables_loop(arg: Option<&str>) -> bool {
    matches!(arg, Some("off") | Some("stop") | Some("pause"))
}

impl AcpRuntime {
    /// Reject every poke control still awaiting its daemon reply. Called
    /// when the connection to the ACP client is gone (session closed or
    /// replaced), so their requests cannot hang forever waiting for a reply
    /// that can no longer be routed.
    pub(super) async fn reject_pending_poke_replies(&self, session: &DaemonSession) {
        let pending: Vec<(u64, Value)> = {
            let mut replies = session.pending_poke_replies.lock().await;
            replies.drain().collect()
        };
        for (_daemon_id, rpc_id) in pending {
            let _ = self
                .write_error_value(
                    rpc_id,
                    JSONRPC_SERVER_ERROR,
                    "connection lost: poke reply cannot be delivered".to_string(),
                )
                .await;
        }
    }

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
        match exchange_poke_control(self, session, arg.clone()).await {
            Err(err) if is_daemon_disconnect(&err) => {
                self.reconnect_session(session).await.with_context(|| {
                    format!("{err:#}; reattaching to the restarted daemon failed")
                })?;
                let retryable = arg
                    .as_deref()
                    .is_some_and(|arg| matches!(arg, "status" | "off" | "stop" | "pause"));
                if retryable {
                    exchange_poke_control(self, session, arg).await
                } else {
                    Err(err)
                }
            }
            other => other,
        }
    }

    /// Stream a follow-up turn the daemon launched for a poke control, under
    /// the same rpc id and prompt id.
    pub(super) async fn settle_poke_followup(
        &self,
        session: &DaemonSession,
        rpc_id: Value,
        prompt_id: u64,
    ) -> Result<()> {
        // A `session/cancel` that arrived while the poke exchange owned
        // the reader is honoured by the stream: it keeps reading the
        // follow-up's remaining output until the daemon's terminal event,
        // then reports cancelled, so stale output cannot leak into the next
        // prompt. `cancel_requested` is reset by `run_prompt` for genuinely
        // new turns.
        *session.active_prompt_id.lock().await = Some(prompt_id);
        // The poke exchange already consumed the follow-up turn's Ack under
        // the same request id, and the daemon sends no second Ack: start the
        // stream with the outcome pre-acknowledged so token snapshots and
        // final usage are reported for the poke-started turn too.
        let outcome = TurnOutcome {
            acked: true,
            ..TurnOutcome::default()
        };
        self.stream_turn_until_done(session, rpc_id, prompt_id, outcome)
            .await
    }
}
