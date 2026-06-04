//! Block integration (stub - full impl in crates/carpai-cli)

use super::ui_blocks::CommandBlock;

pub struct SimpleMessage {
    pub role: String,
    pub content: String,
    pub tool_calls: Vec<ToolCallInfo>,
    pub duration_secs: Option<f64>,
    pub title: Option<String>,
}

pub struct ToolCallInfo {
    pub tool_name: String,
    pub arguments: serde_json::Value,
}

pub fn message_to_command_blocks(message: &SimpleMessage) -> Vec<CommandBlock> {
    Vec::new()
}
