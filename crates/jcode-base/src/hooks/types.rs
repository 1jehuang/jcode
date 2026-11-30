//! Purpose: Define hook lifecycle events and gate outcomes shared by native and plugin execution.
//! Invariants: These contracts perform no discovery, configuration writes or subprocess execution.
//! Outbound module/file tree:
//! crates/jcode-base/src/hooks/types.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/hooks/types.rs
//! ├── crates/jcode-base/src/hooks.rs
//! ├── crates/jcode-base/src/hooks/context.rs
//! └── crates/jcode-base/src/hooks/plugin_hooks.rs
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    Block { reason: String },
    Rewrite { input: Value },
}
#[derive(Debug, Clone, PartialEq)]
pub struct GateOutcome {
    pub decision: GateDecision,
    pub updated_input: Option<Value>,
    pub additional_context: Vec<String>,
}
impl GateOutcome {
    pub(super) fn allow() -> Self {
        Self {
            decision: GateDecision::Allow,
            updated_input: None,
            additional_context: Vec::new(),
        }
    }
}
#[derive(Debug, Clone)]
pub struct HookEvent {
    pub event: &'static str,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub fields: Vec<(&'static str, String)>,
    pub(super) plugin_tool_payload: Option<(Value, Value)>,
}
impl HookEvent {
    pub fn new(event: &'static str) -> Self {
        Self {
            event,
            session_id: None,
            cwd: None,
            fields: Vec::new(),
            plugin_tool_payload: None,
        }
    }
    pub fn session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }
    pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }
    pub fn field(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.fields.push((key, value.into()));
        self
    }
    pub fn plugin_tool_payload(mut self, input: Value, response: Value) -> Self {
        self.plugin_tool_payload = Some((input, response));
        self
    }
}
