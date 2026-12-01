//! Purpose: Classify protocol requests and encode newline-delimited JSON frames.
//! Invariants: Request IDs and control classification remain exhaustive and legacy model routes retain their decoding fallback.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/transport.rs
//! ├── crates/jcode-protocol/src/wire.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/transport.rs
//! ├── crates/jcode-protocol/src/lib.rs
//! └── crates/jcode-protocol/src/planning_mode_tests.rs

use crate::wire::{Request, ServerEvent};

impl Request {
    pub fn id(&self) -> u64 {
        match self {
            Request::RuntimeCommand { id, .. }
            | Request::ScreenContext { id, .. }
            | Request::ConfigureTools { id, .. }
            | Request::ListTools { id }
            | Request::ToolResult { id, .. }
            | Request::Message { id, .. }
            | Request::Cancel { id }
            | Request::BackgroundTool { id }
            | Request::SoftInterrupt { id, .. }
            | Request::CancelSoftInterrupts { id, .. }
            | Request::Clear { id }
            | Request::Rewind { id, .. }
            | Request::RewindUndo { id }
            | Request::ListRewindCheckpoints { id }
            | Request::RewindCheckpoint { id, .. }
            | Request::Ping { id }
            | Request::GetState { id }
            | Request::GetTodos { id }
            | Request::ClientFocus { id, .. }
            | Request::DebugCommand { id, .. }
            | Request::ClientDebugCommand { id, .. }
            | Request::ClientDebugResponse { id, .. }
            | Request::Subscribe { id, .. }
            | Request::PrepareDisconnect { id }
            | Request::GetHistory { id }
            | Request::GetModelCatalog { id, .. }
            | Request::GetCompactedHistory { id, .. }
            | Request::Reload { id, .. }
            | Request::UpgradeRuntime { id, .. }
            | Request::ResumeSession { id, .. }
            | Request::ResumeAllSessions { id }
            | Request::NotifySession { id, .. }
            | Request::AppletAction { id, .. }
            | Request::CloseApplet { id, .. }
            | Request::Transcript { id, .. }
            | Request::VoiceActivity { id, .. }
            | Request::InputShell { id, .. }
            | Request::CycleModel { id, .. }
            | Request::RefreshModels { id }
            | Request::SetModel { id, .. }
            | Request::SetContextCap { id, .. }
            | Request::SetRoute { id, .. }
            | Request::SetSubagentModel { id, .. }
            | Request::SetAgentModel { id, .. }
            | Request::RunSubagent { id, .. }
            | Request::SetReasoningEffort { id, .. }
            | Request::SetServiceTier { id, .. }
            | Request::SetTransport { id, .. }
            | Request::SetPremiumMode { id, .. }
            | Request::SetFeature { id, .. }
            | Request::SetCompactionMode { id, .. }
            | Request::SetPlanningMode { id, .. }
            | Request::RenameSession { id, .. }
            | Request::SetSessionEnv { id, .. }
            | Request::SetSessionSaved { id, .. }
            | Request::PersistSession { id }
            | Request::Split { id, .. }
            | Request::Transfer { id }
            | Request::Compact { id, .. }
            | Request::TriggerMemoryExtraction { id }
            | Request::NotifyAuthChanged { id, .. }
            | Request::SwitchAnthropicAccount { id, .. }
            | Request::SwitchOpenAiAccount { id, .. }
            | Request::SetSessionAccount { id, .. }
            | Request::SetDefaultAccount { id, .. }
            | Request::SetAccountFailover { id, .. }
            | Request::ReplaceSessionAccountIdentity { id, .. }
            | Request::AccountUsage { id, .. }
            | Request::InvalidateOpenAiUsage { id, .. }
            | Request::InvalidateAnthropicUsage { id, .. }
            | Request::StdinResponse { id, .. }
            | Request::AskUserResponse { id, .. }
            | Request::SetToolApproval { id, .. }
            | Request::ToolApprovalResponse { id, .. }
            | Request::AgentRegister { id, .. }
            | Request::AgentTask { id, .. }
            | Request::AgentCapabilities { id }
            | Request::AgentContext { id }
            | Request::CommShare { id, .. }
            | Request::CommRead { id, .. }
            | Request::CommMessage { id, .. }
            | Request::CommList { id, .. }
            | Request::CommListChannels { id, .. }
            | Request::CommListSwarms { id, .. }
            | Request::CommSetSwarmLabel { id, .. }
            | Request::CommChannelMembers { id, .. }
            | Request::CommProposePlan { id, .. }
            | Request::CommApprovePlan { id, .. }
            | Request::CommRejectPlan { id, .. }
            | Request::CommSpawn { id, .. }
            | Request::CommListModels { id, .. }
            | Request::CommStop { id, .. }
            | Request::CommAssignRole { id, .. }
            | Request::CommSummary { id, .. }
            | Request::CommStatus { id, .. }
            | Request::CommReport { id, .. }
            | Request::CommReadContext { id, .. }
            | Request::CommResyncPlan { id, .. }
            | Request::CommPlanStatus { id, .. }
            | Request::CommAssignTask { id, .. }
            | Request::CommAssignNext { id, .. }
            | Request::CommTaskControl { id, .. }
            | Request::CommSubscribeChannel { id, .. }
            | Request::CommUnsubscribeChannel { id, .. }
            | Request::CommAwaitMembers { id, .. } => *id,
        }
    }

    pub fn is_lightweight_control_request(&self) -> bool {
        matches!(
            self,
            Request::Ping { .. }
                | Request::UpgradeRuntime { .. }
                // Usage invalidation only touches process-wide caches, so a
                // one-shot client can send it without subscribing to a session.
                | Request::AccountUsage { .. }
                | Request::InvalidateOpenAiUsage { .. }
                | Request::InvalidateAnthropicUsage { .. }
                // One-shot login clients report new credentials without a
                // session. Subscribed connections still take the
                // session-local path that also switches their model.
                | Request::NotifyAuthChanged { .. }
                | Request::NotifySession { .. }
                | Request::AppletAction { .. }
                | Request::CloseApplet { .. }
                | Request::CommShare { .. }
                | Request::CommRead { .. }
                | Request::CommMessage { .. }
                | Request::CommList { .. }
                | Request::CommListChannels { .. }
                | Request::CommListSwarms { .. }
                | Request::CommSetSwarmLabel { .. }
                | Request::CommChannelMembers { .. }
                | Request::CommProposePlan { .. }
                | Request::CommApprovePlan { .. }
                | Request::CommRejectPlan { .. }
                | Request::CommSpawn { .. }
                | Request::CommListModels { .. }
                | Request::CommStop { .. }
                | Request::CommAssignRole { .. }
                | Request::CommSummary { .. }
                | Request::CommStatus { .. }
                | Request::CommReport { .. }
                | Request::CommPlanStatus { .. }
                | Request::CommReadContext { .. }
                | Request::CommResyncPlan { .. }
                | Request::CommAssignTask { .. }
                | Request::CommAssignNext { .. }
                | Request::CommTaskControl { .. }
                | Request::CommSubscribeChannel { .. }
                | Request::CommUnsubscribeChannel { .. }
                | Request::CommAwaitMembers { .. }
        )
    }
}

/// Encode an event as a newline-terminated JSON string
pub fn encode_event(event: &ServerEvent) -> String {
    let mut json = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    json.push('\n');
    json
}

/// Encode the same newline-terminated JSON as [`encode_event`], reusing storage
/// for ordinary streaming events. Oversized snapshots are not retained on the
/// next call. Callers should also release buffers over 64 KiB after writing to
/// avoid retaining a large final snapshot while the connection is idle.
pub fn encode_event_into(event: &ServerEvent, buffer: &mut Vec<u8>) {
    if buffer.capacity() > 64 * 1024 {
        *buffer = Vec::new();
    } else {
        buffer.clear();
    }
    if serde_json::to_writer(&mut *buffer, event).is_err() {
        buffer.clear();
        buffer.extend_from_slice(b"{}");
    }
    buffer.push(b'\n');
}

/// Decode a request from a JSON string.
///
/// Handles the legacy desktop `{"type":"set_route","model":"..."}` shape
/// by normalizing it into [`Request::SetModel`]. The structured
/// [`Request::SetRoute`] variant retains exclusive ownership of its serde tag
/// because a serde alias would shadow valid route selections.
pub fn decode_request(line: &str) -> Result<Request, serde_json::Error> {
    match serde_json::from_str::<Request>(line) {
        Ok(request) => Ok(request),
        Err(error) => {
            if let Some(request) = decode_legacy_set_route_model(line) {
                Ok(request)
            } else {
                Err(error)
            }
        }
    }
}

/// Recognize only the old bare model form and preserve other decode errors.
fn decode_legacy_set_route_model(line: &str) -> Option<Request> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let obj = value.as_object()?;
    if obj.get("type")?.as_str()? != "set_route" {
        return None;
    }
    // The structured route switch carries `selection`; never reinterpret it.
    if obj.contains_key("selection") {
        return None;
    }
    let model = obj.get("model")?.as_str()?.to_string();
    let id = obj.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    Some(Request::SetModel { id, model })
}
