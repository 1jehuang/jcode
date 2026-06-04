//! Core utilities bridge (stub)
use carpai_tui_messages::DisplayMessage;

pub(crate) trait DisplayMessageRoleExt {
    fn effective_role(&self) -> &str;
}
impl DisplayMessageRoleExt for DisplayMessage {
    fn effective_role(&self) -> &str { "assistant" }
}
