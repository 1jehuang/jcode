//! Run the manual subagent command through the shared swarm lifecycle.

use crate::agent::Agent;
use crate::protocol::ServerEvent;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, mpsc};

fn derive_subagent_description(prompt: &str) -> String {
    let words: Vec<&str> = prompt.split_whitespace().take(4).collect();
    if words.is_empty() {
        "Manual subagent".to_string()
    } else {
        words.join(" ")
    }
}

pub(in crate::server) fn handle_run_subagent(
    id: u64,
    prompt: String,
    subagent_type: String,
    model: Option<String>,
    session_id: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let agent = Arc::clone(agent);
    let tx = client_event_tx.clone();

    crate::runtime_activity::spawn(async move {
        let description = derive_subagent_description(&prompt);
        let tool_call_id = crate::id::new_id("call");
        let tool_name = "subagent".to_string();
        let tool_input = serde_json::json!({
            "description": description,
            "prompt": prompt,
            "subagent_type": subagent_type,
            "model": model,
            "session_id": session_id,
            "command": "/subagent",
        });

        let message_id = {
            let mut agent_guard = agent.lock().await;
            match agent_guard.add_manual_tool_use(
                tool_call_id.clone(),
                tool_name.clone(),
                tool_input.clone(),
            ) {
                Ok(message_id) => message_id,
                Err(error) => {
                    if let Err(error) = tx.send(ServerEvent::Error {
                        id,
                        message: crate::util::format_error_chain(&error),
                        retry_after_secs: None,
                    }) {
                        crate::logging::debug(&format!(
                            "Manual subagent request {id}: client disconnected before event delivery: {error}"
                        ));
                    }
                    return;
                }
            }
        };

        if let Err(error) = tx.send(ServerEvent::ToolStart {
            id: tool_call_id.clone(),
            name: tool_name.clone(),
        }) {
            crate::logging::debug(&format!(
                "Manual subagent request {id}: client disconnected before event delivery: {error}"
            ));
        }
        if let Err(error) = tx.send(ServerEvent::ToolInput {
            id: Some(tool_call_id.clone()),
            delta: tool_input.to_string(),
        }) {
            crate::logging::debug(&format!(
                "Manual subagent request {id}: client disconnected before event delivery: {error}"
            ));
        }
        if let Err(error) = tx.send(ServerEvent::ToolExec {
            id: tool_call_id.clone(),
            name: tool_name.clone(),
        }) {
            crate::logging::debug(&format!(
                "Manual subagent request {id}: client disconnected before event delivery: {error}"
            ));
        }

        let (registry, owner_session_id, working_dir) = {
            let agent_guard = agent.lock().await;
            (
                agent_guard.registry(),
                agent_guard.session_id().to_string(),
                agent_guard.working_dir().map(std::path::PathBuf::from),
            )
        };

        let ctx = crate::tool::ToolContext {
            session_id: owner_session_id,
            message_id,
            tool_call_id: tool_call_id.clone(),
            working_dir,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::Direct,
        };

        let started = Instant::now();
        let result = match crate::runtime_activity::spawn(async move {
            let input = crate::tool::manual_subagent_input(
                &prompt,
                &subagent_type,
                model.as_deref(),
                session_id.as_deref(),
            )?;
            registry.execute("swarm", input, ctx).await
        }) {
            Some(handle) => match handle.await {
                Ok(result) => result,
                Err(error) => Err(anyhow::anyhow!("Tool task panicked: {}", error)),
            },
            None => Err(anyhow::anyhow!(
                "Tool task was not admitted because the runtime is shutting down"
            )),
        };
        let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;

        match result {
            Ok(output) => {
                let output_text = output.output.clone();
                if let Err(error) = tx.send(ServerEvent::ToolDone {
                    id: tool_call_id.clone(),
                    name: tool_name,
                    output: output_text,
                    error: None,
                }) {
                    crate::logging::debug(&format!(
                        "Manual subagent request {id}: client disconnected before event delivery: {error}"
                    ));
                }
                let persist = {
                    let mut agent_guard = agent.lock().await;
                    agent_guard.add_manual_tool_result(tool_call_id, output, duration_ms)
                };
                if let Err(error) = persist {
                    if let Err(error) = tx.send(ServerEvent::Error {
                        id,
                        message: crate::util::format_error_chain(&error),
                        retry_after_secs: None,
                    }) {
                        crate::logging::debug(&format!(
                            "Manual subagent request {id}: client disconnected before event delivery: {error}"
                        ));
                    }
                    return;
                }
                if let Err(error) = tx.send(ServerEvent::Done { id }) {
                    crate::logging::debug(&format!(
                        "Manual subagent request {id}: client disconnected before event delivery: {error}"
                    ));
                }
            }
            Err(error) => {
                let error_msg = format!("Error: {}", error);
                if let Err(error) = tx.send(ServerEvent::ToolDone {
                    id: tool_call_id.clone(),
                    name: tool_name,
                    output: error_msg.clone(),
                    error: Some(error_msg.clone()),
                }) {
                    crate::logging::debug(&format!(
                        "Manual subagent request {id}: client disconnected before event delivery: {error}"
                    ));
                }
                let persist = {
                    let mut agent_guard = agent.lock().await;
                    agent_guard.add_manual_tool_error(tool_call_id, error_msg, duration_ms)
                };
                if let Err(persist_error) = persist {
                    if let Err(error) = tx.send(ServerEvent::Error {
                        id,
                        message: crate::util::format_error_chain(&persist_error),
                        retry_after_secs: None,
                    }) {
                        crate::logging::debug(&format!(
                            "Manual subagent request {id}: client disconnected before event delivery: {error}"
                        ));
                    }
                    return;
                }
                if let Err(error) = tx.send(ServerEvent::Done { id }) {
                    crate::logging::debug(&format!(
                        "Manual subagent request {id}: client disconnected before event delivery: {error}"
                    ));
                }
            }
        }
    });
}
