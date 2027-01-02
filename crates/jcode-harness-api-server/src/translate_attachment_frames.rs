use super::*;

impl BridgeState {
    /// Tool identity of a daemon `tool` history row, if it carries one.
    pub(super) fn history_tool(message: &Value) -> Option<jcode_harness_api::HistoryTool> {
        let data = &message["tool_data"];
        let id = data["id"].as_str().filter(|id| !id.is_empty())?;
        (message["role"] == "tool").then(|| jcode_harness_api::HistoryTool {
            id: id.to_string(),
            name: data["name"].as_str().unwrap_or("").to_string(),
            input: data["input"].clone(),
        })
    }

    pub(super) fn attachment_recovery(event: &Value) -> Option<ServerFrame> {
        if event["messages"].as_array().is_none_or(Vec::is_empty)
            || event["activity"]["is_processing"].as_bool() == Some(true)
        {
            return None;
        }
        let directive = &event["reload_recovery"];
        let (continuation_message, reconnect_notice) = if let Some(message) =
            directive["continuation_message"].as_str()
        {
            (
                message.to_string(),
                directive["reconnect_notice"].as_str().map(str::to_string),
            )
        } else if event["was_interrupted"].as_bool() == Some(true) {
            // Compatibility with daemons predating reload_recovery. Keep in
            // sync with ReloadContext::interrupted_session_continuation_message.
            ("Your session was interrupted by a server reload while a tool was running. The tool was aborted and results may be incomplete. Continue exactly where you left off and do not ask the user what to do next.".to_string(), None)
        } else {
            return None;
        };
        if continuation_message.trim().is_empty() {
            return None;
        }
        Some(ServerFrame::event(ApiEvent::SessionRecovery {
            session_id: event["session_id"].as_str()?.to_string(),
            continuation_message,
            reconnect_notice,
        }))
    }

    pub(super) fn applet_frame(session_id: &str, snapshot: &Value) -> Option<ServerFrame> {
        if session_id.is_empty() {
            return None;
        }
        // Missing means empty; malformed must not clear a valid snapshot.
        let snapshot = if snapshot.is_null() {
            jcode_harness_api::jcode_applet_types::AgentApplets::default()
        } else {
            serde_json::from_value(snapshot.clone()).ok()?
        };
        Some(ServerFrame::event(ApiEvent::AppletState {
            session_id: session_id.to_string(),
            snapshot,
        }))
    }

    pub(super) fn side_panel_frame(session_id: &str, snapshot: &Value) -> Option<ServerFrame> {
        if session_id.is_empty() {
            return None;
        }
        // Missing history state means empty: native history omits empty panels.
        // Malformed snapshots must not clear a previously valid document.
        let snapshot = if snapshot.is_null() {
            jcode_harness_api::SidePanelSnapshot::default()
        } else {
            serde_json::from_value(snapshot.clone()).ok()?
        };
        Some(ServerFrame::event(ApiEvent::SidePanelState {
            session_id: session_id.to_string(),
            snapshot,
        }))
    }
}

impl BridgeState {
    // This is attachment control, never part of a turn stream. Do
    // not forward during a switch or infer the target from focus.
    pub(super) fn mobile_close(&self, event: &Value) -> Vec<ServerFrame> {
        let Some(name) = &self.client_name else {
            return vec![];
        };
        let (Some(session_id), Some(expires_at_ms)) = (
            event["session_id"].as_str(),
            event["expires_at_ms"].as_u64(),
        ) else {
            return vec![];
        };
        if !name
            .split('/')
            .skip(1)
            .any(|part| part == "mobile_session_close_v1")
            || name.split('/').any(|part| part == "global-events")
            || session_id.is_empty()
            || self.session_id.as_deref() != Some(session_id)
            || self.pending_attach_id.is_some()
            || self.pending_fork_id.is_some()
            || self
                .pending_simple
                .iter()
                .any(|(_, _, kind)| *kind == SimpleKind::Detach)
            || self.observed_turn_active
            || self.pending_message_id.is_some()
            || self.pending_no_reply_message_id.is_some()
            || !self.pending_soft_interrupt_ids.is_empty()
            || !(1..=15_000).contains(&expires_at_ms.saturating_sub(Self::now_ms()))
        {
            return vec![];
        }
        vec![ServerFrame::event(ApiEvent::MobileSessionCloseRequested {
            session_id: session_id.to_owned(),
            expires_at_ms,
        })]
    }

    pub(super) fn peer_message(&mut self, event: &Value) -> Vec<ServerFrame> {
        // The daemon excludes the sender. Its peer event has no session
        // id, so never guess which attachment owns it during a switch.
        let (Some(session_id), Some(content)) =
            (self.session_id.as_deref(), event["content"].as_str())
        else {
            return vec![];
        };
        if self.pending_attach_id.is_some() || session_id.is_empty() || content.trim().is_empty() {
            return vec![];
        }
        // Older daemons have no turn_started. Observe completion even
        // if the turn ends before any assistant output arrives.
        if !self.turn_fence.scoped() {
            self.observed_turn_active = true;
            self.activity_version += 1;
        }
        vec![ServerFrame::event(ApiEvent::PeerUserMessage {
            session_id: session_id.into(),
            content: content.into(),
        })]
    }
}
