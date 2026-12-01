//! Purpose: Send ambient user messages through configured notification channels.
//! Invariants: Delivery uses the existing configured channel registry.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/ambient/channel.rs
//! ├── crates/jcode-app-core/src/channel.rs
//! ├── crates/jcode-app-core/src/tool/ambient.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── external: anyhow [runtime]
//! ├── external: async_trait [runtime]
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/ambient/channel.rs
//! └── crates/jcode-app-core/src/tool/ambient.rs
use super::*;

pub struct SendChannelMessageTool;
impl Default for SendChannelMessageTool {
    fn default() -> Self {
        Self::new()
    }
}
impl SendChannelMessageTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for SendChannelMessageTool {
    fn name(&self) -> &str {
        "send_message"
    }
    fn description(&self) -> &str {
        "Send a user message."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object", "properties":{
            "intent":crate::tool::intent_schema_property(),
            "message":{"type":"string", "description":"The message text to send"},
            "channel":{"type":"string", "description":"Optional: specific channel to send to (e.g. 'telegram', 'discord'). Omit to send to all."}
        }, "required":["message"]})
    }
    async fn execute(&self, args: Value, _context: ToolContext) -> Result<ToolOutput> {
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing required parameter: message"))?;
        let channel_name = args.get("channel").and_then(|v| v.as_str());
        let config = crate::config::config();
        let registry = crate::channel::ChannelRegistry::from_config(&config.safety);
        if let Some(name) = channel_name {
            match registry.find_by_name(name) {
                Some(ch) => match ch.send(message).await {
                    Ok(()) => Ok(ToolOutput::new(format!("Message sent via {}.", name))),
                    Err(e) => Ok(ToolOutput::new(format!(
                        "Failed to send via {}: {}",
                        name, e
                    ))),
                },
                None => {
                    let available = registry.channel_names();
                    Ok(ToolOutput::new(format!(
                        "Channel '{}' not found. Available: {}",
                        name,
                        if available.is_empty() {
                            "none configured".to_string()
                        } else {
                            available.join(", ")
                        }
                    )))
                }
            }
        } else {
            let channels = registry.send_enabled();
            if channels.is_empty() {
                return Ok(ToolOutput::new(
                    "No messaging channels configured. Enable telegram or discord in config.",
                ));
            }
            let mut results = Vec::new();
            for ch in &channels {
                match ch.send(message).await {
                    Ok(()) => results.push(format!("✓ {}", ch.name())),
                    Err(e) => results.push(format!("✗ {}: {}", ch.name(), e)),
                }
            }
            Ok(ToolOutput::new(format!(
                "Message sent: {}",
                results.join(", ")
            )))
        }
    }
}
