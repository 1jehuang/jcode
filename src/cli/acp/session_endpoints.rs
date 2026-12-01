//! Purpose: Handle ACP session admission, attachment and cancellation endpoints.
//! Invariants: One prompt owns session admission until its response finishes.
//! Outbound module/file tree:
//! src/cli/acp/session_endpoints.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! ├── external: serde_json [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/session_endpoints.rs
//! └── src/cli/acp.rs
use super::*;

impl AcpRuntime {
    pub(super) async fn handle_session_new(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let cwd = match cwd_from_params(&message.params) {
            Ok(cwd) => cwd,
            Err(error) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await?;
                return Ok(());
            }
        };
        let mcp_servers = match acp_mcp_servers(&message.params) {
            Ok(servers) => servers,
            Err(error) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await?;
                return Ok(());
            }
        };
        match self.create_new_session(cwd, mcp_servers).await {
            Ok(session) => {
                let session_id = session.session_id.clone();
                let planning = permission::enable_tool_approval(&session).await;
                session.ui_state.lock().await.planning_mode = planning;
                let state = session.ui_state.lock().await.clone();
                let session = Arc::new(session);
                self.sessions
                    .lock()
                    .await
                    .insert(session_id.clone(), Arc::clone(&session));
                let mut result = json!({"sessionId":session_id});
                insert_session_configuration(&mut result, &state);
                self.write_result(id, result).await?;
                self.write_available_commands(&session_id).await?;
                self.spawn_idle_events(session);
            }
            Err(error) => {
                self.write_error_value(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Failed to create Jcode session: {error:#}"),
                )
                .await?
            }
        }
        Ok(())
    }

    pub(super) async fn handle_session_load(
        &self,
        message: JsonRpcMessage,
        replay_history: bool,
    ) -> Result<()> {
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
        // A swarm worker is never attached; see replay_swarm_worker.
        if self.is_reported_worker(&session_id).await {
            return self
                .replay_swarm_worker(id, session_id, replay_history)
                .await;
        }
        let cwd = match cwd_from_params(&message.params) {
            Ok(value) => value,
            Err(error) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await?;
                return Ok(());
            }
        };
        let mcp_servers = match acp_mcp_servers(&message.params) {
            Ok(servers) => servers,
            Err(error) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await?;
                return Ok(());
            }
        };
        match self
            .attach_existing_session(session_id.clone(), cwd, replay_history, mcp_servers)
            .await
        {
            Ok(session) => {
                let planning = permission::enable_tool_approval(&session).await;
                session.ui_state.lock().await.planning_mode = planning;
                let state = session.ui_state.lock().await.clone();
                let session = Arc::new(session);
                self.sessions
                    .lock()
                    .await
                    .insert(session.session_id.clone(), Arc::clone(&session));
                let mut result = json!({});
                insert_session_configuration(&mut result, &state);
                self.write_result(id, result).await?;
                self.write_available_commands(&session_id).await?;
                self.spawn_idle_events(session);
            }
            Err(error) => {
                self.write_error_value(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Failed to attach Jcode session '{session_id}': {error:#}"),
                )
                .await?
            }
        }
        Ok(())
    }

    pub(super) async fn handle_session_prompt(&self, message: JsonRpcMessage) -> Result<()> {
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
        let explicit_skill = explicit_skill_from_params(&message.params);
        let (text, images) = match prompt_from_params(&message.params) {
            Ok(value) => value,
            Err(error) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await?;
                return Ok(());
            }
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
        if session
            .prompt_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.write_error_value(
                id,
                JSONRPC_SERVER_ERROR,
                format!("Session {session_id} is already processing a prompt"),
            )
            .await?;
            return Ok(());
        }
        session.cancel_requested.store(false, Ordering::SeqCst);
        let guard = control::PromptGuard(Arc::clone(&session));
        let runtime = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let result = runtime
                .run_prompt_inner(id.clone(), session, text, images, explicit_skill)
                .await;
            if let Err(error) = result {
                if let Err(error) = runtime
                    .write_error_value(
                        id,
                        JSONRPC_INTERNAL_ERROR,
                        format!("Prompt failed: {error:#}"),
                    )
                    .await
                {
                    crate::logging::warn(&format!("Failed to report ACP prompt error: {error:#}"));
                }
            }
        });
        Ok(())
    }

    /// `session/set_mode`: `plan` turns on the daemon's planning mode.
    pub(super) async fn handle_set_mode(&self, message: JsonRpcMessage) -> Result<()> {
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
        let planning = match message.params.get("modeId").and_then(Value::as_str) {
            Some(MODE_DEFAULT) => false,
            Some(MODE_PLAN) => true,
            other => {
                let text =
                    format!("Unknown session mode {other:?}; use {MODE_DEFAULT} or {MODE_PLAN}");
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, text)
                    .await?;
                return Ok(());
            }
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
        if session
            .prompt_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.write_error_value(
                id,
                JSONRPC_SERVER_ERROR,
                format!("Session {session_id} is processing a prompt; retry when it finishes"),
            )
            .await?;
            return Ok(());
        }
        let _guard = control::PromptGuard(Arc::clone(&session));
        let request_id = session.next_id();
        let result = match session
            .send(&Request::SetPlanningMode {
                id: request_id,
                enabled: planning,
            })
            .await
        {
            Ok(()) => wait_for_done(&session, request_id).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.write_error_value(
                id,
                JSONRPC_SERVER_ERROR,
                format!("Failed to set session mode: {error:#}"),
            )
            .await?;
            return Ok(());
        }
        session.ui_state.lock().await.planning_mode = planning;
        self.write_result(id, json!({})).await?;
        let mode = if planning { MODE_PLAN } else { MODE_DEFAULT };
        self.write_notification(
            "session/update",
            json!({"sessionId":session_id,"update":{"sessionUpdate":"current_mode_update","currentModeId":mode}}),
        )
        .await
    }

    pub(super) async fn handle_session_cancel(&self, message: JsonRpcMessage) -> Result<()> {
        let session_id = match required_session_id(&message.params) {
            Ok(value) => value,
            Err(error) => {
                if let Some(id) = message.id {
                    self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                        .await?;
                }
                return Ok(());
            }
        };
        let session = self.sessions.lock().await.get(&session_id).cloned();
        if let Some(session) = session {
            if session.prompt_running.load(Ordering::SeqCst) {
                session.cancel_requested.store(true, Ordering::SeqCst);
                session.cancel_notify.notify_waiters();
                // A queued prompt has not reached the daemon; its own turn runs on.
                if !session.prompt_queued.load(Ordering::SeqCst) {
                    let id = session.next_id();
                    let _ = session.send(&Request::Cancel { id }).await;
                }
            }
        }
        // After cancel_requested is set: requests registered later see it.
        self.client.cancel_session(&session_id);
        if let Some(id) = message.id {
            self.write_result(id, json!({})).await?;
        }
        Ok(())
    }

    pub(super) async fn handle_session_close(&self, message: JsonRpcMessage) -> Result<()> {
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
        if let Some(session) = self.sessions.lock().await.remove(&session_id) {
            session.cancel_requested.store(true, Ordering::SeqCst);
            session.cancel_notify.notify_waiters();
            let id = session.next_id();
            let _ = session.send(&Request::Cancel { id }).await;
        }
        self.client.cancel_session(&session_id);
        self.write_result(id, json!({})).await?;
        Ok(())
    }
}
