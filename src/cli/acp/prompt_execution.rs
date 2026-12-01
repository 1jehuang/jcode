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
            .filter(|command| !(claude_code && matches!(command, Ok(AcpSlashCommand::Compact))))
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
        let prompt_id = session.next_id();
        if session.cancel_requested.load(Ordering::SeqCst) {
            self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                .await?;
            return Ok(());
        }
        *session
            .active_prompt_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(prompt_id);
        session
            .send(&Request::Message {
                id: prompt_id,
                jarvis_voice: false,
                content: text,
                images,
                system_reminder: planning.then(|| PLAN_MODE_REMINDER.to_string()),
                active_skill,
                no_reply: false,
            })
            .await?;
        let mut mapper = EventMapper::new(session.session_id.clone(), self.profile);
        let mut outcome = TurnOutcome::default();
        let mut usage = TurnUsage::default();
        // In plan mode the reply after the last tool call is the plan.
        let mut plan = String::new();
        self.open_steering(&session, prompt_id).await;
        loop {
            let event = session.read_event().await?;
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
            self.write_ext_notes(session.ext.observe(&session.session_id, &event))
                .await?;
            // Done ends the prompt only once steers are delivered (jcode_ext.rs).
            if self.observe_steering(&session, &event).await? {
                break;
            }
            outcome.observe(&event, prompt_id);
            match event {
                ServerEvent::Ack { .. } | ServerEvent::Done { .. } => {}
                ServerEvent::Interrupted
                | ServerEvent::TurnStopped { .. }
                | ServerEvent::ProviderGuardrail { .. } => {}
                ServerEvent::Error {
                    id,
                    message,
                    retry_after_secs,
                    server_resumes,
                } if self.owns_turn(&session, id).await => {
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
                ServerEvent::ToolApproval {
                    request_id,
                    tool_call_id,
                    tool_name,
                    input,
                } => {
                    self.answer_tool_approval(&session, request_id, tool_call_id, tool_name, input)
                        .await?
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
