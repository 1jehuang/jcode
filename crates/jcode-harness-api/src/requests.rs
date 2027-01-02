//! Client-to-server requests: the curated stable surface.

use serde::{Deserialize, Serialize};

/// A session-local tool executed by the client, or an effective tool description.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionToolDefinition {
    pub name: String,
    pub description: String,
    /// JSON Schema for the input. Must be a JSON object.
    pub parameters: serde_json::Map<String, serde_json::Value>,
}

/// Replacement tool configuration for a live session, not a patch.
/// Reconfigure after daemon restart or loading a persisted session. Custom
/// tools execute on the configuring client's connection.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolConfiguration {
    /// Omitted/null inherits defaults. Empty disables all built-in/MCP tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
    /// Additive custom tools, overriding a built-in/MCP tool with the same name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom: Vec<SessionToolDefinition>,
}

/// Curated request surface. Internally-tagged on `"req"`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "req", rename_all = "snake_case")]
pub enum ApiRequest {
    /// Version negotiation. Must be the first frame on a connection.
    Hello {
        min_version: u32,
        max_version: u32,
        /// Client name and version, e.g. "external-client/0.1.0".
        client: String,
        /// Opt in only when this client renders user_response tool calls.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_user_response: bool,
        /// Opt in only when this client can sandbox inline_html previews.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_inline_html: bool,
        /// Accept tool_output_delta prefixes before a final tool_done.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_tool_output_delta: bool,
    },

    /// List sessions visible to this client.
    ListSessions {
        /// Include sessions the user archived through this API.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_archived: bool,
        /// Select at most this many persisted sessions, prioritizing bookmarks
        /// and then recency. Connected user sessions are included separately.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },

    /// Reversibly hide a session from the default list. Its transcript remains
    /// on disk and can be restored at any time.
    ArchiveSession { session_id: String },

    /// Put an archived session back in the default list.
    RestoreSession { session_id: String },

    /// Configure automatic archival of inactive sessions. `None` disables it.
    SetRetentionPolicy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archive_after_days: Option<u32>,
    },

    /// Create a new session (optionally in a working directory) and attach.
    CreateSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_dir: Option<String>,
        /// Replace the complete assembled system prompt for this session.
        /// An empty string is an explicit empty override.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system_prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_allowlist: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        read_only: bool,
    },

    /// Attach to an existing session and subscribe to its event stream.
    AttachSession { session_id: String },

    /// Clone an attached session's transcript into a new, idle session.
    ForkSession { session_id: String },

    /// Create a fresh session containing a runtime-compacted handoff.
    /// The parent remains unchanged. Replies with `SessionForked`.
    TransferSession { session_id: String },

    /// Detach from the currently attached session.
    DetachSession { session_id: String },

    /// Send a user message to the attached session.
    SendMessage {
        session_id: String,
        content: String,
        /// Hidden recovery/context instruction, not a user transcript message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system_reminder: Option<String>,
        /// Images and videos as `(MIME type, standard base64)` pairs, without data URL prefixes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<(String, String)>,
        /// Persist the message as context without starting a model turn.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_reply: bool,
    },

    /// Replace the attached session's tool configuration.
    ConfigureTools {
        session_id: String,
        tools: ToolConfiguration,
    },

    /// List the effective tools available to the attached session.
    ListTools { session_id: String },

    /// Complete a client-executed custom tool call. Acknowledged with `Ok`.
    ToolResult {
        session_id: String,
        call_id: String,
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    /// Cancel the in-flight generation.
    Cancel { session_id: String },

    /// Inject a message at the next safe point without cancelling.
    SoftInterrupt {
        session_id: String,
        content: String,
        /// Images and videos as `(MIME type, standard base64)` pairs, without data URL prefixes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<(String, String)>,
        #[serde(default)]
        urgent: bool,
        /// Opaque caller id. Echoed in `soft_interrupt_injected` and accepted
        /// by `cancel_soft_interrupts { client_ids }`. Requires the
        /// `soft_interrupt_ids` capability; older bridges ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
    },

    /// Fetch conversation history.
    GetHistory { session_id: String },

    /// Fetch the tail of *any* session's conversation, attached or not.
    ///
    /// `GetHistory` can only answer for the session this connection is
    /// attached to, because it is routed through the daemon's attachment.
    /// A client showing several sessions at once (a switcher, an overview, a
    /// dashboard) needs a glance at the others without attaching to each in
    /// turn, which would disturb the very sessions it is trying to preview.
    /// Served from the stored record and capped to the last `limit` messages.
    PeekSession {
        session_id: String,
        /// Messages to return from the end. Defaults to a small tail.
        #[serde(default)]
        limit: Option<u32>,
    },

    /// Clear conversation history.
    Clear { session_id: String },

    /// Rewind history to the given 1-based message index.
    Rewind {
        session_id: String,
        message_index: usize,
    },

    /// Reply to a `PermissionRequest` event.
    PermissionResponse {
        session_id: String,
        request_id: String,
        decision: PermissionDecision,
    },

    /// List the models this session can switch to.
    ///
    /// A client that cannot enumerate models cannot offer a model picker, so
    /// it is stuck on whatever the daemon defaulted to. Served from the
    /// catalog the daemon already reports on attach.
    ListModels { session_id: String },

    /// Provider routes and active runtime identity for the attached session.
    GetRuntimeInfo { session_id: String },

    /// Execute a runtime-backed command without a model turn. Requires
    /// `runtime_commands`. Invalid or unavailable actions return an error.
    RuntimeCommand {
        session_id: String,
        command: crate::RuntimeCommand,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },

    /// Persist an API-key credential in jcode's owner-only provider store and
    /// notify the daemon to reload it. OAuth tokens are intentionally excluded.
    SetApiKey { provider: String, api_key: String },

    /// Remove a previously persisted API-key credential.
    ClearApiKey { provider: String },

    /// Reload provider credentials already saved outside the harness (e.g. OAuth).
    /// No tokens or callback input travel in this request.
    NotifyAuthChanged { provider: String },

    /// Drop the daemon's cached quota and quota cooldown for one subscription
    /// login after the client redeemed a banked usage reset out of band.
    /// `provider` is `claude` or `openai`. `account_label: None` is the default
    /// login. This never redeems a reset and carries no credentials.
    InvalidateUsage {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_label: Option<String>,
    },

    /// Read one UTF-8 file under the session working directory.
    ReadFile {
        session_id: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
    },

    /// Find files by case-insensitive path substring under the session root.
    FindFiles {
        session_id: String,
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },

    /// Search UTF-8 files for a literal text string.
    SearchText {
        session_id: String,
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },

    /// Read safe filesystem metadata for a path under the session root.
    FileStatus { session_id: String, path: String },

    /// Read the session's todo state (todos, plan, goals, deferred gate
    /// observations, long-session review clock) for client-side auto-poke and
    /// quality gates. Replies with `TodoState`. Requires `todo_state`.
    GetTodoState { session_id: String },

    /// Apply the persistent effects of a follow-up decision made with
    /// `jcode_todo_policy::FollowUpPolicy` (consume the gate observation log,
    /// mark the long-session review delivered). Replies with `Ok`.
    AckTodoFollowUp {
        session_id: String,
        effects: jcode_todo_policy::TodoEffects,
    },

    /// Switch the session to a different model.
    ///
    /// `model` is an id from `ListModels`, e.g. `claude-opus-5`. A route
    /// suffix like `claude-opus-4-6[1m]` selects a specific context variant.
    SetModel { session_id: String, model: String },

    /// Override the session context budget. Null or zero restores the default.
    SetContextCap {
        session_id: String,
        max_context_tokens: Option<usize>,
    },

    /// Set how much the model deliberates before answering.
    ///
    /// The cost/quality dial: `minimal`, `low`, `medium`, `high`, `xhigh`, or
    /// `max`, depending on what the provider supports. Providers that do not
    /// support it answer with an error rather than silently ignoring it.
    SetReasoningEffort { session_id: String, effort: String },

    /// Summarize the transcript so far, freeing context.
    ///
    /// Without this a long-lived client eventually hits the context limit and
    /// has no recourse but to clear the conversation and lose everything.
    Compact { session_id: String },

    /// Set a session's title, or clear it to restore the generated one.
    RenameSession {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },

    /// Replace the session's process-local environment overlay. Empty clears it.
    SetSessionEnv {
        session_id: String,
        env: std::collections::HashMap<String, String>,
    },

    /// Bookmark (`saved: true`) or unbookmark a session. A non-empty `label`
    /// also becomes the session's title, announced with `SessionRenamed`.
    SetSessionSaved {
        session_id: String,
        saved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },

    /// The user pressed something in an agent applet instance. The server
    /// stores `state` into the instance, then delivers the action to the agent.
    AppletAction {
        session_id: String,
        instance: String,
        action: jcode_applet_types::Action,
        #[serde(default)]
        state: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_key: Option<String>,
    },

    /// The user closed an agent applet instance. The agent is not woken.
    CloseApplet {
        session_id: String,
        instance: String,
    },

    /// Restore the history that the last `Rewind` removed.
    ///
    /// `Rewind` is destructive, so without an undo a client cannot offer it
    /// safely: a mis-click costs the user their conversation.
    RewindUndo { session_id: String },

    /// Drop soft interrupts that have been queued but not yet delivered.
    ///
    /// The counterpart to `SoftInterrupt`: a client that lets a user queue a
    /// follow-up must also let them take it back before it lands.
    ///
    /// Without `client_ids`, clears the whole queue and replies `Ok`. With
    /// `client_ids`, removes only those and replies `SoftInterruptsCancelled`,
    /// decided atomically against injection.
    CancelSoftInterrupts {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_ids: Option<Vec<String>>,
    },

    /// Move the currently running tool call to the background so the turn can
    /// continue without waiting for it. The TUI's Alt+B. Replies
    /// `BackgroundToolResult` when the bridge advertises
    /// `background_tool_result`, otherwise `Ok` whether or not a tool ran.
    BackgroundTool { session_id: String },

    /// Liveness check.
    Ping,

    /// Forward-compatibility catch-all. Servers reply with an error frame.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    AllowAlways,
    Deny,
}

impl std::fmt::Debug for ApiRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Self::SetSessionEnv { session_id, .. } = self {
            return f
                .debug_struct("SetSessionEnv")
                .field("session_id", session_id)
                .field("env", &"[REDACTED]")
                .finish();
        }
        match serde_json::to_value(self) {
            Ok(value) => std::fmt::Debug::fmt(&value, f),
            Err(_) => f.write_str("ApiRequest([unavailable])"),
        }
    }
}

#[cfg(test)]
mod session_env_tests {
    use super::*;

    #[test]
    fn session_environment_roundtrips_without_debug_secrets() {
        let request = ApiRequest::SetSessionEnv {
            session_id: "session-1".into(),
            env: [("TOKEN".into(), "private-secret".into())].into(),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["req"], "set_session_env");
        assert_eq!(serde_json::from_value::<ApiRequest>(json).unwrap(), request);
        assert!(!format!("{request:?}").contains("private-secret"));
        assert!(!format!("{request:?}").contains("TOKEN"));
    }
}
