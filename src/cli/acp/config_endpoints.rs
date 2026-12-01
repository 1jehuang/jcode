//! Purpose: Apply ACP configuration requests through daemon control routes.
//! Invariants: Session admission excludes concurrent prompts and all output exits release admission.
//! Outbound module/file tree:
//! src/cli/acp/config_endpoints.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/config_endpoints.rs
//! └── src/cli/acp.rs
use super::*;
impl AcpRuntime {
    pub(super) async fn handle_set_config_option(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let session_id = match required_session_id(&message.params) {
            Ok(value) => value,
            Err(error) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await?;
                return Ok(());
            }
        };
        let config_id = message
            .params
            .get("configId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let value = message
            .params
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (Some(config_id), Some(value)) = (config_id, value) else {
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                "session/set_config_option requires string configId and value".into(),
            )
            .await?;
            return Ok(());
        };
        let session = self.sessions.lock().await.get(&session_id).cloned();
        let Some(session) = session else {
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Unknown ACP session id: {session_id}"),
            )
            .await?;
            return Ok(());
        };
        if session.prompt_running.load(Ordering::SeqCst) {
            self.write_error_value(
                id,
                JSONRPC_SERVER_ERROR,
                format!("Session {session_id} is processing a prompt; retry when it finishes"),
            )
            .await?;
            return Ok(());
        }
        if session
            .prompt_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.write_error_value(id, JSONRPC_SERVER_ERROR, "Session is busy".into())
                .await?;
            return Ok(());
        }
        let _guard = control::PromptGuard(Arc::clone(&session));
        session.cancel_requested.store(false, Ordering::SeqCst);
        let request_id = session.next_id();
        let result = match config_id.as_str() {
            CONFIG_ID_MODEL => set_session_model(&session, request_id, &value).await,
            CONFIG_ID_EFFORT => {
                session
                    .send(&Request::SetReasoningEffort {
                        id: request_id,
                        effort: value,
                        target_session_id: None,
                    })
                    .await?;
                wait_for_effort_changed(&session, request_id).await
            }
            other => Err(anyhow::anyhow!("Unknown config option id: {other}")),
        };
        match result {
            Ok(()) => {
                let options = session_config_options(&*session.ui_state.lock().await);
                self.write_result(id, json!({"configOptions":options}))
                    .await?;
                self.write_notification("session/update", json!({"sessionId":session.session_id,"update":{"sessionUpdate":"config_option_update","configOptions":options}})).await?;
            }
            Err(error) => {
                self.write_error_value(
                    id,
                    JSONRPC_SERVER_ERROR,
                    format!("Failed to set {config_id}: {error:#}"),
                )
                .await?
            }
        }
        Ok(())
    }
    pub(super) async fn handle_compat_config_option(
        &self,
        mut message: JsonRpcMessage,
        config_id: &str,
        value_fields: &[&str],
        method: &str,
    ) -> Result<()> {
        let value = match compatibility_option_value(&message.params, value_fields, method) {
            Ok(value) => value,
            Err(error) => {
                if let Some(id) = message.id {
                    self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                        .await?;
                }
                return Ok(());
            }
        };
        let Some(params) = message.params.as_object_mut() else {
            if let Some(id) = message.id {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    format!("{method} params must be an object"),
                )
                .await?;
            }
            return Ok(());
        };
        params.insert("configId".into(), Value::String(config_id.into()));
        params.insert("value".into(), Value::String(value));
        self.handle_set_config_option(message).await
    }
}
pub(super) fn compatibility_option_value(
    params: &Value,
    fields: &[&str],
    method: &str,
) -> std::result::Result<String, String> {
    if !params.is_object() {
        return Err(format!("{method} params must be an object"));
    }
    fields
        .iter()
        .find_map(|field| {
            params
                .get(*field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| {
            format!(
                "{method} requires a non-empty string {}",
                fields.join(" or ")
            )
        })
}
