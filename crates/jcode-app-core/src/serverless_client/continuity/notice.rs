//! Notifications share a transport with ordinary chat text. The desktop
//! renders only fixed local status strings, never a command or a challenge
//! supplied in a notification. Only History can show the local warning.
use super::{Outcome, Warning};

// Only a refusal *before* admitting a new message can say "Not sent". Keep
// the older no-replay marker on the wire and never render a transport cause,
// private session URL or gateway response body as a local instruction.
pub(crate) mod pending {
    pub const TIMEOUT: &str = "hosted turn outcome unknown: Not sent. The gateway did not confirm the previous turn within 15 seconds. Check your connection. Submitting your draft again will recheck that turn first.";
    pub const CONNECTION: &str = "hosted turn outcome unknown: Not sent. The connection failed while checking the previous turn. Reconnect before submitting your message again.";
    pub const ACCESS: &str = "hosted turn outcome unknown: Not sent. Jcode could not authenticate the check for the previous turn. Sign in with the original account and reopen this chat.";
    pub const UNAVAILABLE: &str = "hosted turn outcome unknown: Not sent. The gateway could not return the previous turn’s status. Wait a moment before submitting your message again.";
    pub const ACTIVE: &str = "hosted turn outcome unknown: Not sent. The gateway says the previous turn is still running. Wait for it to stop before submitting another message.";
    pub const REPLY: &str = "hosted turn outcome unknown: Not sent. The gateway saved a reply to the previous message. Reopen the original chat to review it first.";
    pub const INTERRUPTED: &str = "hosted turn outcome unknown: Not sent. The gateway has no final result for the interrupted turn. Check the workspace and reopen the original chat.";
    pub const MISMATCH: &str = "hosted turn outcome unknown: Not sent. The gateway’s record did not match the pending turn and chat history. Reopen the original chat to sync it.";
    pub const LOCAL: &str = "hosted turn outcome unknown: Not sent. Jcode could not reconcile the previous turn with the local chat history. Reopen the original chat before continuing.";
}

pub fn pending_check_notice(message: &str) -> Option<&'static str> {
    [
        pending::TIMEOUT,
        pending::CONNECTION,
        pending::ACCESS,
        pending::UNAVAILABLE,
        pending::ACTIVE,
        pending::REPLY,
        pending::INTERRUPTED,
        pending::MISMATCH,
        pending::LOCAL,
    ]
    .into_iter()
    .find(|&known| known == message)?
    .strip_prefix("hosted turn outcome unknown: ")
}

pub(crate) const CHECKING: &str = "Checking the original serverless turn. Nothing was resent.";
pub(crate) const VERIFY: &str = "The serverless result could not be confirmed. Nothing was resent. Check the original workspace and any tool effects before repeating work.";
pub(crate) const IDLE: &str =
    "The original serverless turn is no longer active. Nothing was resent.";
const PENDING: &str = "The original serverless turn is still running. Checking its result without resending anything.";
const RECOVERED: &str = "Restored confirmed serverless replies in this chat. Nothing was resent.";
const FAILED: &str = "The original serverless turn failed. Nothing was resent. Check any tool effects before sending a new message.";
const INTERRUPTED: &str =
    "The serverless turn was interrupted. Its result is not confirmed. Nothing was resent.";
const UNKNOWN: &str =
    "A tool's outcome is unknown. Check its effects in the original workspace before continuing.";

pub(crate) fn describe(outcome: &Outcome) -> Option<&'static str> {
    match outcome.warning {
        Some(Warning::Failed) => Some(FAILED),
        Some(Warning::Interrupted) => Some(INTERRUPTED),
        Some(Warning::Unknown) => Some(UNKNOWN),
        Some(Warning::Unverified) => Some(VERIFY),
        None if outcome.active => Some(PENDING),
        None if outcome.changed => Some(RECOVERED),
        None => None,
    }
}

pub fn known_reopen_status(text: &str) -> Option<&'static str> {
    [
        CHECKING,
        VERIFY,
        IDLE,
        PENDING,
        RECOVERED,
        FAILED,
        INTERRUPTED,
        UNKNOWN,
    ]
    .into_iter()
    .find(|&status| status == text)
}
