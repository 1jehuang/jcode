//! Notifications share a transport with ordinary chat text. The desktop
//! renders only fixed local status strings, never a command or a challenge
//! supplied in a notification. Only History can show the local warning.
use super::{Outcome, Warning};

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
