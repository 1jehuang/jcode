//! Purpose: Answer ACP `session/list` from the session index and `session/fork` through the daemon.
//! Invariants: Listing never touches the daemon; a fork copies persisted history and leaves the source running.
//! Outbound module/file tree:
//! src/cli/acp/session_catalog.rs
//! ├── crates/jcode-base/src/recent_session_index.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! ├── src/cli/acp/daemon_events.rs
//! ├── src/cli/acp/permission.rs
//! └── src/cli/acp/subscriptions.rs
//! Inbound consuming file tree:
//! src/cli/acp/session_catalog.rs
//! └── src/cli/acp/dispatch.rs
use super::*;
use std::path::Path;

const LIST_PAGE: usize = 100;

impl AcpRuntime {
    pub(super) async fn handle_session_list(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        match list_sessions(&message.params) {
            Ok(result) => self.write_result(id, result).await,
            Err(error) => {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    format!("Failed to list Jcode sessions: {error:#}"),
                )
                .await
            }
        }
    }

    pub(super) async fn handle_session_fork(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let params = &message.params;
        let parsed = required_session_id(params).and_then(|source| {
            validate_session_fork_params(params)?;
            Ok((
                source,
                optional_absolute_cwd(params)?,
                acp_mcp_servers(params)?,
            ))
        });
        let (source_id, cwd, mcp_servers) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                return self
                    .write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await;
            }
        };
        // An omitted `cwd` keeps the source's saved working directory.
        let cwd = match cwd {
            Some(cwd) => cwd,
            None => self.saved_working_dir(&source_id).await,
        };
        let session = match self.fork_session(&source_id, cwd, mcp_servers).await {
            Ok(session) => Arc::new(session),
            Err(error) => {
                return self
                    .write_error_value(
                        id,
                        JSONRPC_INTERNAL_ERROR,
                        format!("Failed to fork Jcode session '{source_id}': {error:#}"),
                    )
                    .await;
            }
        };
        let session_id = session.session_id.clone();
        let state = session.ui_state.lock().await.clone();
        self.sessions
            .lock()
            .await
            .insert(session_id.clone(), Arc::clone(&session));
        let mut result = json!({"sessionId":session_id});
        insert_session_configuration(&mut result, &state);
        self.write_result(id, result).await?;
        self.write_available_commands(&session_id).await?;
        self.spawn_idle_events(session);
        Ok(())
    }

    /// Copy the source's history into a new daemon session (the TUI's `/split`)
    /// and attach to the copy.
    async fn fork_session(
        &self,
        source_id: &str,
        cwd: PathBuf,
        mcp_servers: AcpMcpServers,
    ) -> Result<DaemonSession> {
        let loaded = self.sessions.lock().await.get(source_id).cloned();
        let source = match loaded {
            Some(source) => source,
            None => Arc::new(
                self.attach_existing_session(
                    source_id.into(),
                    cwd.clone(),
                    false,
                    Default::default(),
                )
                .await?,
            ),
        };
        let new_session_id = split_session(&source).await?;
        let session = self
            .attach_existing_session(new_session_id.clone(), cwd, false, mcp_servers)
            .await?;
        // The client addresses the copy by the id it gets back; a different
        // attached session would answer for a conversation that is not the fork.
        anyhow::ensure!(
            session.session_id == new_session_id,
            "fork attached as '{}', expected '{new_session_id}'",
            session.session_id
        );
        // Like session/new and load: the copy asks this client before gated calls.
        let planning = permission::enable_tool_approval(&session).await;
        session.ui_state.lock().await.planning_mode = planning;
        Ok(session)
    }
}

impl AcpRuntime {
    /// Working directory of `source_id`: the attached session's, else the saved
    /// one, else this process's.
    async fn saved_working_dir(&self, source_id: &str) -> PathBuf {
        let attached = self.sessions.lock().await.get(source_id).cloned();
        if let Some(dir) = attached.and_then(|session| session.working_dir.clone()) {
            return dir;
        }
        let source_id = source_id.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::session::Session::load_startup_stub(&source_id)
                .ok()
                .and_then(|saved| saved.working_dir)
        })
        .await
        .ok()
        .flatten()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }
}

/// Jcode sessions in `cwd` (all when absent), most recently active first.
pub(super) fn list_sessions(params: &Value) -> Result<Value> {
    let cwd = params["cwd"].as_str().map(Path::new);
    let offset = match params["cursor"].as_str() {
        Some(cursor) => cursor.parse().context("invalid session/list cursor")?,
        None => 0,
    };
    // shortcut: reads the whole index for each page; page in SQL if it grows past ~100k rows.
    let entries = crate::recent_session_index::recent(usize::MAX)?;
    let mut matching = entries
        .iter()
        .filter_map(|entry| {
            // Untitled rows are sessions with no prompt yet, such as the daemon's attach placeholders.
            entry.display_title()?;
            let dir = entry.working_dir.as_deref()?;
            cwd.is_none_or(|cwd| Path::new(dir) == cwd)
                .then_some((entry, dir))
        })
        .skip(offset);
    let sessions: Vec<Value> = matching
        .by_ref()
        .take(LIST_PAGE)
        .map(|(entry, dir)| {
            let mut info =
                json!({"sessionId":entry.session_id,"cwd":dir,"title":entry.display_title()});
            let active = entry.last_active_at_ms.unwrap_or(entry.updated_at_ms);
            if let Some(at) = chrono::DateTime::from_timestamp_millis(active) {
                info["updatedAt"] = json!(at.to_rfc3339());
            }
            info
        })
        .collect();
    let mut result = json!({"sessions":sessions});
    if matching.next().is_some() {
        result["nextCursor"] = json!((offset + LIST_PAGE).to_string());
    }
    Ok(result)
}

/// Ask the daemon to copy `source` into a new session; returns the copy's id.
pub(super) async fn split_session(source: &Arc<DaemonSession>) -> Result<String> {
    if source
        .prompt_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        anyhow::bail!("the session is busy; fork it after its turn ends");
    }
    let _guard = control::PromptGuard(Arc::clone(source));
    let request = source.next_id();
    source
        .send(&Request::Split {
            id: request,
            feedback_role: None,
        })
        .await?;
    let reply = control::wait(
        source,
        request,
        |event| matches!(event, ServerEvent::SplitResponse { id, .. } if *id == request),
    )
    .await?;
    let ServerEvent::SplitResponse { new_session_id, .. } = reply else {
        unreachable!("control::wait only accepts the split response")
    };
    Ok(new_session_id)
}
