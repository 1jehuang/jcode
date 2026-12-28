use crate::message::{ContentBlock, Role, provider_native};
use crate::session::StoredMessage;

pub const TOOL_FREE_POKE_NOTICE: &str = "Auto-poke stopped. The agent replied twice without calling a tool. Send a message to continue.";

/// One guard per user request. Only a dispatched automatic follow-up can
/// spend a turn, never the original reply, a scheduler poll or a retry.
#[derive(Default)]
pub struct AutoPokeGuard {
    start: Option<usize>,
    tool_free: u8,
}

impl AutoPokeGuard {
    pub fn begin(&mut self, messages: &[StoredMessage]) {
        self.start = Some(messages.len());
    }

    /// Check the entire reply, not just the final text after a tool round.
    /// Tool errors still count as calls. Provider metadata alone does not.
    pub fn stopped(&mut self, messages: &[StoredMessage]) -> bool {
        if let Some(start) = self.start.take() {
            let used_tool = messages.iter().skip(start).any(|message| {
                message.role == Role::Assistant
                    && message.content.iter().any(|block| match block {
                        ContentBlock::ToolUse { .. } => true,
                        ContentBlock::ProviderNative { provider, item } => {
                            provider_native::provider_native_display(provider, item)
                                .is_some_and(|tool| tool.input.is_some())
                        }
                        _ => false,
                    })
            });
            self.tool_free = if used_tool {
                0
            } else {
                self.tool_free.saturating_add(1)
            };
        }
        self.tool_free >= 2
    }
}
