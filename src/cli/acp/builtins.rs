//! Purpose: Execute ACP builtin model, catalog and reasoning commands.
//! Invariants: Builtins use structured daemon controls and preserve skill invocation escaping.
//! Outbound module/file tree:
//! src/cli/acp/builtins.rs
//! ├── src/cli/acp.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/builtins.rs
//! └── src/cli/acp.rs
use super::*;
#[derive(Debug, PartialEq, Eq)]
pub(super) enum AcpSlashCommand {
    Model(Option<String>),
    Models,
    Effort(Option<String>),
    /// `/compact [instructions]`: the focus the summary should prioritise.
    Compact(Option<String>),
}
pub(super) fn parse_acp_slash_command(text: &str) -> Option<Result<AcpSlashCommand>> {
    let body = text.trim_end().strip_prefix('/')?;
    let mut parts = body.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or_default();
    let arg = parts
        .next()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned);
    match name {
        "model" => Some(Ok(AcpSlashCommand::Model(arg))),
        "models" if arg.is_none() => Some(Ok(AcpSlashCommand::Models)),
        "models" => Some(Err(anyhow::anyhow!("/models does not accept an argument"))),
        "effort" => Some(Ok(AcpSlashCommand::Effort(arg))),
        // Same grammar as the TUI; mode and threshold have no ACP control.
        "compact" => Some(
            match crate::session_commands::parse_compact_text(arg.as_deref().unwrap_or("")) {
                Ok(crate::session_commands::CompactIntent::Run { focus }) => {
                    Ok(AcpSlashCommand::Compact(focus))
                }
                Ok(_) => Err(anyhow::anyhow!(
                    "/compact mode and /compact threshold are not available over ACP"
                )),
                Err(key) => Err(anyhow::anyhow!(crate::session_commands::compact_notice(
                    key
                ))),
            },
        ),
        _ => None,
    }
}
pub(super) fn resolve_acp_skill_invocation(
    skills: &crate::skill::SkillRegistry,
    text: &str,
) -> Option<(String, Option<String>)> {
    let text = text.trim_end();
    let normalized = if let Some(rest) = text.strip_prefix('$') {
        format!("/{rest}")
    } else if text.starts_with('/') {
        text.to_owned()
    } else {
        return None;
    };
    let invocation = skills.resolve_invocation(&normalized)?;
    skills.get(invocation.name)?;
    Some((invocation.name.into(), invocation.prompt.map(str::to_owned)))
}
/// Skills go out as `$name`: T3 lists those in its skill menu and sends `$name` back.
pub(super) fn acp_skill_commands(skills: &crate::skill::SkillRegistry) -> Vec<Value> {
    skills.list().into_iter().filter(|s|!s.name.is_empty()&&!s.name.contains(char::is_whitespace)&&!["model","models","effort"].contains(&s.name.as_str()))
        .map(|s|json!({"name":format!("${}",s.name),"description":s.description,"input":{"hint":"request for this skill (optional)"}})).collect()
}
impl AcpRuntime {
    pub(super) async fn run_session_command(
        &self,
        session: &DaemonSession,
        command: AcpSlashCommand,
    ) -> Result<String> {
        match command {
            AcpSlashCommand::Model(None) => {
                let state = session.ui_state.lock().await;
                Ok(state
                    .model
                    .as_ref()
                    .map(|m| format!("Current model: `{m}`"))
                    .unwrap_or_else(|| "The daemon did not report a current model.".into()))
            }
            AcpSlashCommand::Model(Some(model)) => {
                let id = session.next_id();
                set_session_model(session, id, &model).await?;
                self.write_config_option_update(session).await?;
                let selected = session.ui_state.lock().await.model.clone().unwrap_or(model);
                Ok(format!("Switched model to `{selected}`."))
            }
            AcpSlashCommand::Models => {
                let ServerEvent::History {
                    provider_name,
                    provider_model,
                    available_models,
                    available_model_routes,
                    reasoning_effort,
                    ..
                } = request_model_catalog(session).await?
                else {
                    unreachable!("request_model_catalog only returns history")
                };
                let models = {
                    let mut state = session.ui_state.lock().await;
                    apply_model_catalog(
                        &mut state,
                        provider_name,
                        provider_model,
                        available_models,
                        available_model_routes,
                        reasoning_effort,
                    );
                    let current = state.current_model_id();
                    state
                        .model_choices()
                        .into_iter()
                        .map(|(id, name)| {
                            let selected = if current.as_ref() == Some(&id) {
                                " (current)"
                            } else {
                                ""
                            };
                            format!("{id} {name}{selected}")
                        })
                        .collect::<Vec<_>>()
                };
                self.write_config_option_update(session).await?;
                Ok(format_model_catalog(None, &models))
            }
            AcpSlashCommand::Effort(None) => {
                let state = session.ui_state.lock().await;
                let current = state
                    .reasoning_effort
                    .as_deref()
                    .unwrap_or("provider default");
                let available = available_efforts(&state);
                if available.is_empty() {
                    Ok(format!("Current reasoning effort: `{current}`."))
                } else {
                    Ok(format!(
                        "Current reasoning effort: `{current}`. Available: {}.",
                        available
                            .iter()
                            .map(|e| format!("`{e}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
            AcpSlashCommand::Compact(focus) => self.start_compaction(session, focus).await,
            AcpSlashCommand::Effort(Some(effort)) => {
                let id = session.next_id();
                session
                    .send(&Request::SetReasoningEffort {
                        id,
                        effort: effort.clone(),
                        target_session_id: None,
                    })
                    .await?;
                wait_for_effort_changed(session, id).await?;
                self.write_config_option_update(session).await?;
                let selected = session
                    .ui_state
                    .lock()
                    .await
                    .reasoning_effort
                    .clone()
                    .unwrap_or(effort);
                Ok(format!("Set reasoning effort to `{selected}`."))
            }
        }
    }
    pub(super) async fn write_available_commands(&self, id: &str) -> Result<()> {
        let skills = self
            .sessions
            .lock()
            .await
            .get(id)
            .map(|s| s.skills())
            .unwrap_or_default();
        let mut commands = acp_available_commands();
        commands.push(json!({"name":"compact","description":"Summarize older context to free up the context window","input":{"hint":"what the summary should keep (optional)"}}));
        commands.extend(acp_skill_commands(&skills));
        self.write_notification("session/update",json!({"sessionId":id,"update":{"sessionUpdate":"available_commands_update","availableCommands":commands}})).await
    }
}
