//! Purpose: Dispatch native lifecycle hooks and preserve gate, rewrite and feedback contracts.
//! Invariants: Hook failures preserve documented fail-open semantics and client terminal identity remains task scoped.
//! Outbound module/file tree:
//! crates/jcode-base/src/hooks.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/hooks/context.rs
//! ├── crates/jcode-base/src/hooks/native_process_tests.rs
//! ├── crates/jcode-base/src/hooks/plugin_hooks.rs
//! ├── crates/jcode-base/src/hooks/process.rs
//! ├── crates/jcode-base/src/hooks/types.rs
//! ├── crates/jcode-base/src/hooks_json_prefix_tests.rs
//! ├── crates/jcode-base/src/hooks_tests.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/platform.rs
//! ├── crates/jcode-base/src/terminal_launch.rs
//! ├── external: anyhow [runtime]
//! ├── external: dirs [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! ├── external: tokio [runtime]
//! └── external: windows_sys [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/hooks.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle.rs
//! ├── crates/jcode-base/src/hooks/native_process_tests.rs
//! ├── crates/jcode-base/src/hooks/plugin_hooks.rs
//! └── crates/jcode-base/src/lib.rs

mod plugin_hooks;
mod process;

#[cfg(all(test, unix))]
#[path = "hooks/native_process_tests.rs"]
mod native_process_tests;

use serde_json::Value;
use std::path::PathBuf;

/// Maximum bytes of tool input JSON exported to the pre_tool gate.
const TOOL_INPUT_ENV_LIMIT: usize = 16 * 1024;
/// Maximum bytes of `post_tool_feedback` stdout appended to a tool result,
/// per hook command.
const FEEDBACK_LIMIT: usize = 8 * 1024;

/// Maximum bytes of `additionalContext` accepted from one pre_tool hook.
const GATE_CONTEXT_LIMIT: usize = 8 * 1024;

mod types;
pub use types::{GateDecision, GateOutcome, HookEvent};
mod context;
use context::{BLOCK_REASON_LIMIT, apply_event_env, hooks_suppressed, truncate_bytes};
pub use context::{
    apply_current_client_terminal_env, current_client_terminal_var, inherit_client_terminal_env,
    with_client_terminal_env,
};

/// What one gate command asked for.
#[derive(Debug, Default, PartialEq)]
struct CommandVerdict {
    block: Option<String>,
    updated_input: Option<Value>,
    context: Option<String>,
}

impl CommandVerdict {
    fn block(reason: String) -> Self {
        Self {
            block: Some(reason),
            ..Self::default()
        }
    }
}

fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Parse the Codex/Claude-compatible JSON a gate may print on exit 0.
///
/// Recognized fields: top-level `decision: "block"` with `reason`;
/// `hookSpecificOutput.permissionDecision` (`allow`, `deny`, or `ask`) with
/// `permissionDecisionReason`; `hookSpecificOutput.updatedInput`;
/// `hookSpecificOutput.additionalContext`; and top-level `systemMessage`.
/// jcode has no interactive approval for hooks, so `ask` blocks. Stdout that
/// is not a JSON object is ignored, preserving the plain exit-code contract.
fn parse_gate_stdout(stdout: &str) -> CommandVerdict {
    let trimmed = stdout.trim();
    if !trimmed.starts_with('{') {
        return CommandVerdict::default();
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        crate::logging::warn("Hook 'pre_tool' printed invalid JSON on stdout (ignored)");
        return CommandVerdict::default();
    };
    let specific = value.get("hookSpecificOutput").unwrap_or(&Value::Null);
    let mut verdict = CommandVerdict::default();

    let top_decision = json_str(&value, "decision").map(str::to_ascii_lowercase);
    if matches!(top_decision.as_deref(), Some("block" | "deny")) {
        verdict.block = Some(
            json_str(&value, "reason")
                .unwrap_or("blocked by pre_tool hook")
                .to_string(),
        );
    }
    let permission = json_str(specific, "permissionDecision").map(str::to_ascii_lowercase);
    match permission.as_deref() {
        Some("deny") => {
            verdict.block = Some(
                json_str(specific, "permissionDecisionReason")
                    .or_else(|| json_str(&value, "reason"))
                    .unwrap_or("blocked by pre_tool hook")
                    .to_string(),
            );
        }
        Some("ask") => {
            let reason = json_str(specific, "permissionDecisionReason")
                .or_else(|| json_str(&value, "reason"));
            verdict.block = Some(match reason {
                Some(reason) => format!("requires user approval: {reason}"),
                None => "requires user approval (pre_tool hook asked)".to_string(),
            });
        }
        _ => {}
    }
    if let Some(reason) = verdict.block.take() {
        verdict.block = Some(truncate_bytes(&reason, BLOCK_REASON_LIMIT).to_string());
    }

    if let Some(updated) = specific.get("updatedInput")
        && updated.is_object()
    {
        verdict.updated_input = Some(updated.clone());
    }
    let context: Vec<&str> = [
        json_str(specific, "additionalContext"),
        json_str(&value, "systemMessage"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !context.is_empty() {
        verdict.context = Some(truncate_bytes(&context.join("\n"), GATE_CONTEXT_LIMIT).to_string());
    }
    verdict
}

/// The configured commands for `event`, in declaration order.
pub fn hook_commands(event: &str) -> Vec<String> {
    if hooks_suppressed() {
        return Vec::new();
    }
    let hooks = &crate::config::config().hooks;
    let raw = match event {
        "turn_start" => hooks.turn_start.as_ref(),
        "turn_end" => hooks.turn_end.as_ref(),
        "session_start" => hooks.session_start.as_ref(),
        "session_end" => hooks.session_end.as_ref(),
        "pre_tool" => hooks.pre_tool.as_ref(),
        "post_tool" => hooks.post_tool.as_ref(),
        "post_tool_feedback" => hooks.post_tool_feedback.as_ref(),
        _ => None,
    };
    raw.into_iter()
        .flat_map(|commands| commands.iter())
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The first configured command for `event`, retained for scalar callers.
pub fn hook_command(event: &str) -> Option<String> {
    hook_commands(event).into_iter().next()
}

/// Whether a hook is configured for `event`. Cheap; used by hot paths to
/// skip payload construction entirely when no hook is set.
pub fn hook_configured(event: &str) -> bool {
    !hook_commands(event).is_empty()
}

/// Scope-aware fast path for lifecycle callers. Plugin discovery never executes commands.
pub fn hook_configured_for_dir(event: &str, cwd: Option<&str>) -> bool {
    hook_configured(event)
        || (!hooks_suppressed() && cwd.is_some_and(|cwd| plugin_hooks::configured(event, cwd)))
}

/// Run configured tool-input transformers in declaration order. Transformers
/// receive the current JSON tool input on stdin and may print a complete
/// replacement JSON object to stdout. Invalid output, errors, and timeouts
/// fail open and leave the current input untouched.
pub async fn transform_tool_input(
    session_id: &str,
    working_dir: Option<&str>,
    tool_name: &str,
    input: Value,
) -> Value {
    if hooks_suppressed() {
        return input;
    }
    let commands: Vec<String> = crate::config::config()
        .hooks
        .pre_tool_transform
        .as_ref()
        .into_iter()
        .flat_map(|commands| commands.iter())
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(str::to_owned)
        .collect();
    if commands.is_empty() {
        return input;
    }

    let mut event = HookEvent::new("pre_tool_transform")
        .session_id(session_id)
        .field("TOOL_NAME", tool_name);
    if let Some(cwd) = working_dir {
        event = event.cwd(cwd);
    }

    let timeout = std::time::Duration::from_millis(
        crate::config::config()
            .hooks
            .pre_tool_transform_timeout_ms
            .max(1),
    );
    let mut current = input;
    for command_line in commands {
        let serialized = current.to_string();
        let std_cmd = match build_hook_process(&command_line, &event) {
            Ok(cmd) => cmd,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Tool transformer '{command_line}' is invalid: {error} (leaving input unchanged)"
                ));
                continue;
            }
        };
        let output = match process::run(std_cmd, serialized.as_bytes(), timeout).await {
            Ok(output) if output.status.success() => output,
            _ => continue,
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let candidate = stdout.trim();
        if candidate.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(candidate) {
            Ok(value) if value.is_object() => current = value,
            Ok(_) | Err(_) => crate::logging::warn(&format!(
                "Tool transformer '{command_line}' returned invalid JSON object (leaving input unchanged)"
            )),
        }
    }
    current
}

fn expand_home(program: &str) -> PathBuf {
    if let Some(rest) = program.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(program)
}

/// Tool input JSON truncated to the size exported in `JCODE_HOOK_TOOL_INPUT`.
pub fn truncate_tool_input(tool_input_json: &str) -> &str {
    truncate_bytes(tool_input_json, TOOL_INPUT_ENV_LIMIT)
}

/// Serialize only the UTF-8 prefix exported in `JCODE_HOOK_TOOL_INPUT`.
///
/// Like [`truncate_tool_input`], this prefix is intentionally not necessarily
/// complete, valid JSON. Serialization stops at the byte limit, without allocating
/// the discarded suffix. Accepting only `Value` avoids interrupting arbitrary
/// user-defined serializers with observable side effects.
pub fn tool_input_json_prefix(value: &serde_json::Value) -> String {
    json_prefix(value, TOOL_INPUT_ENV_LIMIT)
}

fn json_prefix(value: &serde_json::Value, limit: usize) -> String {
    struct PrefixWriter {
        bytes: Vec<u8>,
        limit: usize,
        stopped: bool,
    }
    impl std::io::Write for PrefixWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let remaining = self.limit - self.bytes.len();
            let take = remaining.min(bytes.len());
            self.bytes.extend_from_slice(&bytes[..take]);
            if take < bytes.len() || self.bytes.len() == self.limit {
                self.stopped = true;
                // Deliberate sentinel: abort serde's traversal, not a short write
                // that write_all would retry and continue serializing.
                return Err(std::io::Error::from(std::io::ErrorKind::WriteZero));
            }
            Ok(take)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = PrefixWriter {
        bytes: Vec::with_capacity(limit.min(128)),
        limit,
        stopped: false,
    };
    let result = serde_json::to_writer(&mut writer, value);
    if let Err(error) = result {
        assert!(
            writer.stopped && error.is_io(),
            "unexpected Value serialization failure: {error}"
        );
    }
    // The limit may cut an emitted multibyte character. Keep exactly the same
    // preceding character boundary as truncate_tool_input, including limits 0..3.
    match String::from_utf8(writer.bytes) {
        Ok(prefix) => prefix,
        Err(error) => {
            let end = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(end);
            String::from_utf8(bytes).expect("JSON prefix is valid UTF-8")
        }
    }
}

#[cfg(test)]
use context::payload_json;

fn build_hook_process(
    command_line: &str,
    event: &HookEvent,
) -> anyhow::Result<std::process::Command> {
    let parts = crate::terminal_launch::parse_hook_command(command_line)?;
    let (program, args) = parts
        .split_first()
        .expect("parse_hook_command guarantees at least one part");
    let mut cmd = std::process::Command::new(expand_home(program));
    cmd.args(args);
    if let Some(cwd) = event.cwd.as_deref().filter(|cwd| !cwd.is_empty())
        && std::path::Path::new(cwd).is_dir()
    {
        cmd.current_dir(cwd);
    }
    apply_event_env(&mut cmd, event);
    apply_current_client_terminal_env(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        // A hook is background work the user never asked to see. Without this the
        // child is a console application started by a process that may hold no
        // console, so Windows allocates a fresh one — and on a host where Windows
        // Terminal is the default terminal application that console is a new tab,
        // one per hook event. The flag is inherited, so a script that shells out to
        // `curl.exe` stays invisible too.
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(cmd)
}

/// Fire an observer hook for `event` if one is configured.
///
/// Detached and fire-and-forget: failures are logged, never propagated, and
/// the hook process cannot block the agent.
pub fn dispatch_observer(event: HookEvent) {
    plugin_hooks::observe(&event);
    let command_lines = hook_commands(event.event);
    if command_lines.is_empty() {
        return;
    }
    let event_name = event.event;
    for command_line in command_lines {
        match build_hook_process(&command_line, &event) {
            Ok(mut cmd) => {
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                match crate::platform::spawn_detached_without_console_window(&mut cmd) {
                    Ok(child) => {
                        crate::platform::reap_detached(child);
                        crate::logging::debug(&format!(
                            "Hook '{event_name}' dispatched to '{command_line}' (session={:?})",
                            event.session_id
                        ));
                    }
                    Err(error) => crate::logging::warn(&format!(
                        "Hook '{event_name}' command '{command_line}' failed to start: {error}"
                    )),
                }
            }
            Err(error) => crate::logging::warn(&format!(
                "Hook '{event_name}' command '{command_line}' is invalid: {error}"
            )),
        }
    }
}

/// Run the `pre_tool` gate hook for a tool call, if configured.
///
/// The hook receives `JCODE_HOOK_TOOL_NAME` plus the full tool input JSON on
/// stdin (and truncated in `JCODE_HOOK_TOOL_INPUT`). Contract:
///
/// - exit 0: allow the tool call, optionally with a JSON object on stdout
///   (see [`parse_gate_stdout`]) that can deny, rewrite input, or add context
/// - exit 2: block it; stderr becomes the error shown to the model
/// - anything else (other exits, timeout, spawn failure): fail open
pub async fn run_pre_tool_gate(
    session_id: &str,
    working_dir: Option<&str>,
    tool_name: &str,
    tool_input_json: &str,
) -> GateOutcome {
    let command_lines = hook_commands("pre_tool");
    let mut outcome = GateOutcome::allow();
    let mut event = HookEvent::new("pre_tool")
        .session_id(session_id)
        .field("TOOL_NAME", tool_name)
        .field(
            "TOOL_INPUT",
            truncate_bytes(tool_input_json, TOOL_INPUT_ENV_LIMIT),
        );
    if let Some(cwd) = working_dir {
        event = event.cwd(cwd);
    }

    let decision = plugin_hooks::gate(&event, tool_input_json).await;
    match decision {
        GateDecision::Rewrite { input } => outcome.updated_input = Some(input),
        GateDecision::Block { reason } => outcome.decision = GateDecision::Block { reason },
        GateDecision::Allow => {}
    }

    let mut current_input = outcome
        .updated_input
        .as_ref()
        .map(serde_json::Value::to_string)
        .unwrap_or_else(|| tool_input_json.to_string());
    for command_line in command_lines {
        let mut event = HookEvent::new("pre_tool")
            .session_id(session_id)
            .field("TOOL_NAME", tool_name)
            .field(
                "TOOL_INPUT",
                truncate_bytes(&current_input, TOOL_INPUT_ENV_LIMIT),
            );
        if let Some(cwd) = working_dir {
            event = event.cwd(cwd);
        }
        let verdict = run_pre_tool_command(&command_line, &event, tool_name, &current_input).await;
        if let Some(reason) = verdict.block {
            if outcome.decision == GateDecision::Allow {
                outcome.decision = GateDecision::Block { reason };
            }
        } else if outcome.decision == GateDecision::Allow
            && let Some(updated) = verdict.updated_input
        {
            current_input = updated.to_string();
            outcome.updated_input = Some(updated);
        }
        if let Some(context) = verdict.context {
            outcome.additional_context.push(context);
        }
    }
    if outcome.decision != GateDecision::Allow {
        outcome.updated_input = None;
    }
    outcome
}

async fn run_pre_tool_command(
    command_line: &str,
    event: &HookEvent,
    tool_name: &str,
    tool_input_json: &str,
) -> CommandVerdict {
    let session_id = event.session_id.as_deref().unwrap_or("unknown");
    let std_cmd = match build_hook_process(command_line, event) {
        Ok(cmd) => cmd,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' is invalid: {error} (allowing tool call)"
            ));
            return CommandVerdict::default();
        }
    };

    let timeout =
        std::time::Duration::from_millis(crate::config::config().hooks.pre_tool_timeout_ms.max(1));
    let output = match process::run(std_cmd, tool_input_json.as_bytes(), timeout).await {
        Ok(output) => output,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' failed: {error} (allowing tool call)"
            ));
            return CommandVerdict::default();
        }
    };

    match output.status.code() {
        Some(0) => {
            let verdict = parse_gate_stdout(&String::from_utf8_lossy(&output.stdout));
            if let Some(reason) = &verdict.block {
                crate::logging::info(&format!(
                    "Hook 'pre_tool' denied tool '{tool_name}' for session {session_id} via JSON: {reason}"
                ));
            }
            verdict
        }
        Some(2) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let reason = stderr.trim();
            let reason = if reason.is_empty() {
                "blocked by pre_tool hook".to_string()
            } else {
                truncate_bytes(reason, BLOCK_REASON_LIMIT).to_string()
            };
            crate::logging::info(&format!(
                "Hook 'pre_tool' blocked tool '{tool_name}' for session {session_id}: {reason}"
            ));
            CommandVerdict::block(reason)
        }
        other => {
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' exited with {other:?} (expected 0=allow or 2=block; allowing tool call)"
            ));
            CommandVerdict::default()
        }
    }
}

/// Run the `post_tool_feedback` hooks for a completed tool call, in
/// declaration order, and collect what they print to stdout.
///
/// Each hook receives the event env vars plus the full tool input JSON on
/// stdin. Trimmed stdout (capped at 8 KB per hook) is returned regardless of
/// exit code, because linters conventionally exit non-zero when they report
/// findings. Timeouts, spawn failures, and empty stdout contribute nothing.
pub async fn run_post_tool_feedback(event: &HookEvent, tool_input_json: &str) -> Option<String> {
    let command_lines = hook_commands("post_tool_feedback");
    if command_lines.is_empty() {
        return None;
    }
    let timeout = std::time::Duration::from_millis(
        crate::config::config()
            .hooks
            .post_tool_feedback_timeout_ms
            .max(1),
    );
    let mut sections = Vec::new();
    for command_line in command_lines {
        if let Some(text) =
            run_post_tool_feedback_command(&command_line, event, tool_input_json, timeout).await
        {
            sections.push(text);
        }
    }
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

async fn run_post_tool_feedback_command(
    command_line: &str,
    event: &HookEvent,
    tool_input_json: &str,
    timeout: std::time::Duration,
) -> Option<String> {
    let std_cmd = match build_hook_process(command_line, event) {
        Ok(cmd) => cmd,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook 'post_tool_feedback' command '{command_line}' is invalid: {error}"
            ));
            return None;
        }
    };
    let output = match process::run(std_cmd, tool_input_json.as_bytes(), timeout).await {
        Ok(output) => output,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook 'post_tool_feedback' command '{command_line}' failed: {error}"
            ));
            return None;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = stdout.trim();
    if text.is_empty() {
        return None;
    }
    let mut text = truncate_bytes(text, FEEDBACK_LIMIT).to_string();
    if text.len() < stdout.trim().len() {
        text.push_str("\n[feedback truncated]");
    }
    Some(text)
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)]
#[path = "hooks_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "hooks_json_prefix_tests.rs"]
mod json_prefix_tests;
