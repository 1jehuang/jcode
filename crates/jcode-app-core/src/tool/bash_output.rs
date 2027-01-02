//! Completed shell output and exit metadata.
use super::{MAX_OUTPUT_LEN, ToolOutput, truncate_str};

pub(super) fn format_command_output(mut output: String, exit_code: Option<i32>) -> String {
    if output.len() > MAX_OUTPUT_LEN {
        output = truncate_str(&output, MAX_OUTPUT_LEN).to_string();
        output.push_str("\n... (output truncated)");
    }

    match exit_code {
        Some(0) => {}
        Some(code) => output.push_str(&format!("\n\nExit code: {code}")),
        None => {
            if output.trim().is_empty() {
                output.clear();
            } else {
                output.push_str("\n\n");
            }
            output.push_str("Command terminated without an exit code.");
        }
    }

    if output.trim().is_empty() {
        "Command completed successfully (no output)".to_string()
    } else {
        output
    }
}

/// Carry the process status separately from arbitrary stdout. In particular,
/// a successful RPC can have a nonzero exit or have ended on a signal.
pub(super) fn command_receipt(output: String, exit_code: Option<i32>) -> ToolOutput {
    ToolOutput::new(format_command_output(output, exit_code))
        .with_metadata(serde_json::json!({"exit_code": exit_code}))
}
