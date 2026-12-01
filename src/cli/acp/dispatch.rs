//! Purpose: Dispatch ACP JSON-RPC methods without blocking cancellation input on controls.
//! Invariants: Control execution stays on the daemon request routes and never becomes a model prompt.
//! Outbound module/file tree:
//! src/cli/acp/dispatch.rs
//! ├── src/cli/acp.rs
//! ├── external: serde_json [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/dispatch.rs
//! └── src/cli/acp.rs
use super::*;
impl AcpRuntime {
    pub(super) async fn handle_message(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(method) = message.method.as_deref() else {
            if let Some(id) = message.id {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_REQUEST,
                    "JSON-RPC request missing method".into(),
                )
                .await?;
            }
            return Ok(());
        };
        match method {
            "initialize" => {
                self.client.observe_initialize(&message.params);
                let _ = self.jcode_ext.set(jcode_ext::opted_in(&message.params));
                if let Some(id) = message.id {
                    self.write_result(id, initialize_result(&message.params, self.profile))
                        .await?;
                }
            }
            "session/new" => self.handle_session_new(message).await?,
            "session/load" => self.handle_session_load(message, true).await?,
            "session/resume" => self.handle_session_load(message, false).await?,
            "session/prompt" => self.handle_session_prompt(message).await?,
            "session/cancel" => self.handle_session_cancel(message).await?,
            "session/close" => self.handle_session_close(message).await?,
            "session/list" => self.handle_session_list(message).await?,
            "session/fork" => self.handle_session_fork(message).await?,
            "_jcode/steer" => self.handle_steer(message).await?,
            "_jcode/account_usage" => {
                let runtime = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = runtime.handle_account_usage(message).await {
                        crate::logging::warn(&format!(
                            "ACP account usage output failed: {error:#}"
                        ));
                    }
                });
            }
            "session/set_config_option" => {
                let runtime = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = runtime.handle_set_config_option(message).await {
                        crate::logging::warn(&format!(
                            "ACP configuration output failed: {error:#}"
                        ));
                    }
                });
            }
            "session/set_mode" => {
                let runtime = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = runtime.handle_set_mode(message).await {
                        crate::logging::warn(&format!("ACP mode output failed: {error:#}"));
                    }
                });
            }
            "session/set_model" | "session/set_reasoning_effort" => {
                let runtime = self.clone();
                let model = method == "session/set_model";
                tokio::spawn(async move {
                    let result = if model {
                        runtime
                            .handle_compat_config_option(
                                message,
                                CONFIG_ID_MODEL,
                                &["modelId", "model"],
                                "session/set_model",
                            )
                            .await
                    } else {
                        runtime
                            .handle_compat_config_option(
                                message,
                                CONFIG_ID_EFFORT,
                                &["effort", "reasoningEffort"],
                                "session/set_reasoning_effort",
                            )
                            .await
                    };
                    if let Err(error) = result {
                        crate::logging::warn(&format!(
                            "ACP configuration output failed: {error:#}"
                        ));
                    }
                });
            }
            _ => {
                if let Some(id) = message.id {
                    let text = if method.starts_with('_') {
                        format!("Unsupported Jcode ACP extension method: {method}")
                    } else {
                        format!("Unsupported ACP method: {method}")
                    };
                    self.write_error_value(id, JSONRPC_METHOD_NOT_FOUND, text)
                        .await?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn initialize_result(params: &Value, profile: AcpProfile) -> Value {
    let _ = params;
    let mut capabilities = json!({
        "loadSession":true,
        "promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},
        // Stdio is mandatory in ACP. HTTP runs on jcode's Streamable HTTP
        // client (and natively in Claude Code); legacy SSE is not accepted.
        "mcpCapabilities":{"http":true,"sse":false},
        "sessionCapabilities":{"close":{},"resume":{},"list":{},"fork":{}}
    });
    if profile.is_extended() {
        capabilities.as_object_mut().unwrap().insert(
            "_meta".into(),
            json!({"jcode":{"profile":profile.as_str(),"extensions":["raw_server_event"]}}),
        );
    }
    jcode_ext::announce(&mut capabilities, profile);
    json!({"protocolVersion":ACP_PROTOCOL_VERSION,"agentCapabilities":capabilities,
        "agentInfo":{"name":"jcode","title":"Jcode","version":jcode_build_meta::pkg_version()},"authMethods":[]})
}
