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
