//! Purpose: Execute ACP prompts and project daemon turn events to client updates.
//! Invariants: Daemon request IDs own terminal responses and caller guards release prompt admission.
//! Outbound module/file tree:
//! src/cli/acp/prompt_execution.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/prompt_execution.rs
//! └── src/cli/acp.rs
use super::*;
impl AcpRuntime {
    #[cfg(test)]
    pub(super) async fn run_prompt(
        &self,
        rpc_id: Value,
        session: Arc<DaemonSession>,
        text: String,
        images: Vec<(String, String)>,
        explicit_skill: Option<String>,
    ) -> Result<()> {
        let _guard = control::PromptGuard(Arc::clone(&session));
        self.run_prompt_inner(rpc_id, session, text, images, explicit_skill)
            .await
    }
    pub(super) async fn run_prompt_inner(
        &self,
        rpc_id: Value,
        session: Arc<DaemonSession>,
        text: String,
        images: Vec<(String, String)>,
        explicit_skill: Option<String>,
    ) -> Result<()> {
        // Claude Code compacts its own transcript when `/compact` reaches it as a prompt.
        let claude_code = matches!(
            session.ui_state.lock().await.provider_name.as_deref(),
            Some("Claude Code" | "claude-code")
        );
        if let Some(command) = parse_acp_slash_command(&text)
            .filter(|command| !(claude_code && matches!(command, Ok(AcpSlashCommand::Compact(_)))))
        {
            let response = match command {
                Ok(command) => self.run_session_command(&session, command).await,
                Err(error) => Err(error),
            };
            if session.cancel_requested.load(Ordering::SeqCst) {
                self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                    .await?;
                return Ok(());
            }
            self.write_notification(
                "session/update",
                json!({"sessionId":session.session_id,"update":agent_message_chunk(response?)}),
            )
            .await?;
            self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
                .await?;
            return Ok(());
        }
        let mut text = text;
        let skills = session.skills();
        let selected = match explicit_skill {
            Some(name) => Some(name),
            None => match resolve_acp_skill_invocation(&skills, &text) {
                Some((name, prompt)) => {
                    text = prompt.unwrap_or_default();
                    Some(name)
                }
                None => None,
            },
        };
        if let Some(name) = selected {
            let Some(skill) = skills.get(&name) else {
                self.write_error_value(
                    rpc_id,
                    JSONRPC_INVALID_PARAMS,
                    format!("Unknown skill: {name}"),
                )
                .await?;
                return Ok(());
            };
            let notice = format!("Activated skill: {} - {}", skill.name, skill.description);
            *session.active_skill.lock().await = Some(name);
            self.write_notification("session/update",json!({"sessionId":session.session_id,"update":agent_message_chunk(format!("{notice}\n\n"))})).await?;
            if text.trim().is_empty() && images.is_empty() {
                self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
                    .await?;
                return Ok(());
            }
        }
        let active_skill = session.active_skill.lock().await.clone();
        let planning = session.ui_state.lock().await.planning_mode;
        let mut prompt_id = session.next_id();
        if session.cancel_requested.load(Ordering::SeqCst) {
            self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                .await?;
            return Ok(());
        }
        let message = |id| Request::Message {
            id,
            jarvis_voice: false,
            content: text.clone(),
            images: images.clone(),
            system_reminder: planning.then(|| PLAN_MODE_REMINDER.to_string()),
            active_skill: active_skill.clone(),
            no_reply: false,
        };
        // An earlier prompt here stopped before its turn ended: never queue behind that.
        let behind_own_turn = session.begin_own_turn(prompt_id).is_some();
        session.set_active_prompt(prompt_id);
        session.send(&message(prompt_id)).await?;
        let mut queue = PromptQueue::default();
        let mut mapper = EventMapper::new(session.session_id.clone(), self.profile);
        let mut outcome = TurnOutcome::default();
        let mut usage = TurnUsage::default();
        // In plan mode the reply after the last tool call is the plan.
        let mut plan = String::new();
        self.open_steering(&session, prompt_id).await;
        loop {
            let event = match queue.retry_at {
                None => session.read_event().await?,
                Some(at) => match wait_queued(&session, at).await? {
                    Queued::Event(event) => *event,
                    Queued::Retry => {
                        let next = session.next_id();
                        self.retry_turn(&session, prompt_id, next).await;
                        prompt_id = next;
                        session.begin_own_turn(next);
                        session.set_active_prompt(next);
                        (outcome, usage) = Default::default();
                        plan.clear();
                        queue.retry_at = None;
                        // From here a cancel must reach the daemon: this send may start the turn.
                        session.prompt_queued.store(false, Ordering::SeqCst);
                        match session.send(&message(next)).await {
                            Ok(()) => continue,
                            Err(_) if session.cancel_requested.load(Ordering::SeqCst) => {}
                            Err(error) => return Err(error),
                        }
                        return self.end_queued_cancelled(&session, rpc_id).await;
                    }
                    Queued::Cancelled => return self.end_queued_cancelled(&session, rpc_id).await,
                },
            };
            if planning {
                match &event {
                    ServerEvent::TextDelta { text } => plan.push_str(text),
                    ServerEvent::TextReplace { text } => plan.clone_from(text),
                    ServerEvent::ToolStart { .. } => plan.clear(),
                    _ => {}
                }
            }
            if self.profile.is_extended() {
                self.write_jcode_extension_event(&session.session_id, &event)
                    .await?;
            }
            // Done ends the prompt only once steers are delivered (jcode_ext.rs);
            // their notes and injections go out through forward_daemon_event.
            if self.observe_steering(&session, &event).await? {
                break;
            }
            outcome.observe(&event, prompt_id);
            // Turn ends and provider calls are handled below, not mapped.
            mapper.observe_boundary(&event);
            match event {
                // The turn we wait behind ended (or failed): send ours now.
                ServerEvent::Done { .. }
                | ServerEvent::Interrupted
                | ServerEvent::TurnStopped { .. }
                | ServerEvent::Error { .. }
                    if queue.retry_at.is_some() =>
                {
                    queue.retry_at = Some(tokio::time::Instant::now());
                }
                ServerEvent::Ack { .. } | ServerEvent::Done { .. } => {}
                ServerEvent::Interrupted
                | ServerEvent::TurnStopped { .. }
                | ServerEvent::ProviderGuardrail { .. } => {}
                // The daemon is in a turn it started itself (a woken background
                // task, a worker's report). Queue behind it, like Claude Code.
                ServerEvent::Error { id, message, .. }
                    if id == prompt_id
                        && message == DAEMON_BUSY
                        && !behind_own_turn
                        && !session.cancel_requested.load(Ordering::SeqCst) =>
                {
                    session.prompt_queued.store(true, Ordering::SeqCst);
                    let wait = queue.backoff();
                    crate::logging::info(&format!(
                        "ACP: prompt {id} waits behind a turn session {} started itself; retry in {wait:?}",
                        session.session_id
                    ));
                    queue.retry_at = Some(tokio::time::Instant::now() + wait);
                }
                ServerEvent::Error {
                    id,
                    message,
                    retry_after_secs,
                    server_resumes,
                } if self.owns_turn(&session, id).await => {
                    session.end_own_turn();
                    self.close_steering(&session).await?;
                    if session.cancel_requested.load(Ordering::SeqCst) {
                        self.write_result(rpc_id, prompt_response("cancelled", &usage))
                            .await?;
                    } else {
                        let mut error = json!({"code":JSONRPC_SERVER_ERROR,"message":message});
                        if let Some(data) =
                            jcode_ext::rate_limit_data(retry_after_secs, server_resumes)
                        {
                            error["data"] = data;
                        }
                        self.write_value(json!({"jsonrpc":"2.0","id":rpc_id,"error":error}))
                            .await?;
                    }
                    self.push_account_usage(&session.session_id);
                    return Ok(());
                }
                ServerEvent::KvCacheRequest { .. } | ServerEvent::RetryRollback { .. } => {
                    usage.begin_call()
                }
                other => {
                    if let ServerEvent::TokenUsage {
                        input,
                        output,
                        cache_read_input,
                        cache_creation_input,
                        ..
                    } = &other
                    {
                        usage.observe_snapshot(
                            *input,
                            *output,
                            *cache_read_input,
                            *cache_creation_input,
                        );
                    }
                    self.forward_daemon_event(&session, &mut mapper, other)
                        .await?;
                }
            }
        }
        session.end_own_turn();
        let stop = outcome.stop_reason(session.cancel_requested.load(Ordering::SeqCst));
        if stop == "end_turn" && !plan.trim().is_empty() {
            // T3 Code shows a markdown plan_update as the proposed plan.
            let plan = json!({"type":"markdown","planId":format!("jcode-plan-{prompt_id}"),"content":plan.trim()});
            self.write_notification(
                "session/update",
                json!({"sessionId":session.session_id,"update":{"sessionUpdate":"plan_update","plan":plan}}),
            )
            .await?;
        }
        self.write_result(rpc_id, prompt_response(stop, &usage))
            .await?;
        self.push_account_usage(&session.session_id);
        Ok(())
    }
}

/// The daemon's answer to a message while its session is in another turn.
const DAEMON_BUSY: &str = "Already processing a message";

/// A prompt waiting behind a turn the daemon started itself.
#[derive(Default)]
struct PromptQueue {
    /// When to send the message again; `None` while it is not queued.
    retry_at: Option<tokio::time::Instant>,
    attempts: u32,
}
impl PromptQueue {
    /// 250 ms, then doubling to 2 s. A resend waits in the daemon until the
    /// running turn lets go, so this only spaces out the rejections.
    fn backoff(&mut self) -> std::time::Duration {
        let millis = (250u64 << self.attempts.min(3)).min(2000);
        self.attempts += 1;
        std::time::Duration::from_millis(millis)
    }
}

enum Queued {
    Event(Box<ServerEvent>),
    Retry,
    Cancelled,
}

/// While queued, events of the running turn still stream to the client.
async fn wait_queued(session: &DaemonSession, retry_at: tokio::time::Instant) -> Result<Queued> {
    let cancelled = session.cancel_notify.notified();
    tokio::pin!(cancelled);
    cancelled.as_mut().enable();
    if session.cancel_requested.load(Ordering::SeqCst) {
        return Ok(Queued::Cancelled);
    }
    // Dropping a pending read is safe: a partial frame stays in `wire_frame`.
    tokio::select! {
        biased;
        _ = &mut cancelled => Ok(Queued::Cancelled),
        _ = tokio::time::sleep_until(retry_at) => Ok(Queued::Retry),
        event = session.read_event() => Ok(Queued::Event(Box::new(event?))),
    }
}

impl AcpRuntime {
    /// A queued prompt was cancelled before the daemon ran it: nothing to stop there.
    async fn end_queued_cancelled(&self, session: &DaemonSession, rpc_id: Value) -> Result<()> {
        session.end_own_turn();
        self.close_steering(session).await?;
        self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
            .await
    }
}
