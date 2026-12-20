//! `jcode telemetry` and `jcode mobile` subcommands.

use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub(crate) enum TelemetryCommand {
    /// Show the current telemetry state without creating an installation ID
    Status {
        /// Emit JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },
    /// Enable usage telemetry, including provider OAuth account emails
    Enable,
    /// Disable all telemetry persistently
    Disable,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MobileMessagesState {
    On,
    Off,
}

#[derive(Subcommand, Debug)]
pub(crate) enum MobileCommand {
    /// Turn on transcript sync to your Jcode account (requires a subscription)
    Enable,
    /// Turn off sync and delete transcripts stored for mobile
    Disable,
    /// Show whether mobile sync is on
    Status,
    /// Run one sync pass now
    Sync,
    /// Allow or stop messages from the phone to sessions running on this
    /// computer (on by default while mobile sync is enabled)
    Messages {
        #[arg(value_enum)]
        state: MobileMessagesState,
    },
    /// Run sessions started or continued from the phone on this machine
    /// (Jcode Cloud machines do this automatically)
    Runner {
        /// Handle queued commands, then exit instead of polling forever
        #[arg(long)]
        once: bool,
    },
}
