//! The destructive-command gate for the `bash` tool (issue #604).
//!
//! Kept in its own file so the policy seam is easy to find and review: this is
//! the only thing standing between a model's `rm -rf` and the user's data.

pub(super) fn ensure_allowed(
    params: &super::BashInput,
    ctx: &super::ToolContext,
) -> anyhow::Result<()> {
    if let Some(refusal) = destructive_command_refusal(
        &params.command,
        params.justification.as_deref(),
        ctx.working_dir.clone(),
    ) {
        anyhow::bail!(refusal);
    }
    Ok(())
}

/// Apply the deterministic destructive-command gate, returning refusal text
/// when the command must not run as-issued.
///
/// Stage 1 is a pure blast-radius assessment; stage 2 turns a `Confirm` verdict
/// into a reflection prompt that a blind retry cannot satisfy. Catastrophic
/// targets (`/`, `$HOME`, credential stores, device nodes) are denied outright.
/// See issue #604.
fn destructive_command_refusal(
    command: &str,
    justification: Option<&str>,
    working_dir: Option<std::path::PathBuf>,
) -> Option<String> {
    // Check if the risk gate is enabled via config or env override.
    // Env takes precedence: JCODE_RISK_GATE_ENABLED=<falsy> disables the gate.
    if let Some(raw) = jcode_base::config::risk_gate::env_override_raw() {
        if !jcode_base::config::risk_gate::env_allows_gate(&raw) {
            return None;
        }
    } else if !crate::config::config().provider.risk_gate_enabled {
        return None;
    }

    let mut risk_ctx = jcode_command_risk::RiskContext::from_env(working_dir);
    // Assess the same scratch path that the child shell actually receives.
    #[cfg(not(windows))]
    {
        risk_ctx.scratch_dir = super::tool_scratch_dir();
    }
    let assessment = jcode_command_risk::assess(command, &risk_ctx);
    if assessment.level.runs_immediately() {
        return None;
    }

    let justification = jcode_command_risk::Justification {
        text: justification.map(str::to_string),
    };
    // Only the tool host can opt out, not assignments in the shell command.
    let reflect = !jcode_env::var("JCODE_DISABLE_BASH_REFLECTION").is_ok_and(|v| v == "1");
    match jcode_command_risk::gate_with_reflection(&assessment, &justification, reflect) {
        jcode_command_risk::GateOutcome::Allow => None,
        jcode_command_risk::GateOutcome::Deny { reason } => {
            crate::logging::warn(&format!("[bash] denied destructive command: {command}"));
            Some(reason)
        }
        jcode_command_risk::GateOutcome::Reflect { prompt } => {
            crate::logging::info(&format!(
                "[bash] destructive command held for justification: {command}"
            ));
            Some(prompt)
        }
    }
}

/// The `bash` tool's JSON schema, including the `justification` field the
/// destructive-command gate consumes.
///
/// Lives beside the gate so the schema and the policy that reads it stay in
/// sync, and so bash.rs stays inside the code-size budget.
pub(super) fn bash_parameters_schema() -> serde_json::Value {
    let cmd_desc = if cfg!(windows) {
        "The Windows command to execute via cmd.exe. Use cmd.exe syntax and quoting, not Bash syntax."
    } else {
        "The bash command to execute. Put large temp files under `$JCODE_SCRATCH_DIR`, not `/tmp`."
    };
    serde_json::json!({
        "type": "object",
        "required": ["command"],
        "properties": {
            "intent": crate::tool::intent_schema_property(),
            "command": {
                "type": "string",
                "description": cmd_desc
            },
            "timeout": {
                "type": "integer",
                "description": "Timeout in MILLISECONDS (not seconds), e.g. 600000 = 10min; kills with exit 124. Omit for no timeout."
            },
            "run_in_background": {
                "type": "boolean",
                "description": "Run in background. Emit `JCODE_PROGRESS {json}` lines for progress reporting."
            },
            "notify": {
                "type": "boolean",
                "description": "Notify on completion."
            },
            "wake": {
                "type": "boolean",
                "description": "Wake on completion."
            },
            "stall_wake_seconds": {
                "type": "integer",
                "description": "With run_in_background: wake after N seconds without output/progress (min 30). For jobs that may hang."
            },
            "justification": {
                "type": "string",
                "description": "Only when re-issuing a command the destructive gate refused; explain which user request it serves."
            }
        }
    })
}

/// Test-only env guard: pins `JCODE_RISK_GATE_ENABLED` for the duration of a
/// test and restores the previous value on drop. The env-semantics tests flip
/// the variable and must not leak it into concurrently running tests, and the
/// gate-on integration tests must not see a falsy value another test set;
/// pair every use with `storage::lock_test_env()`, which serializes
/// env-mutating tests process-wide.
#[cfg(all(test, not(windows)))]
pub(super) struct RiskGateEnvGuard {
    prev: Option<String>,
}

#[cfg(all(test, not(windows)))]
impl RiskGateEnvGuard {
    pub(super) fn set(raw: &str) -> Self {
        let prev = std::env::var("JCODE_RISK_GATE_ENABLED").ok();
        unsafe { std::env::set_var("JCODE_RISK_GATE_ENABLED", raw) };
        Self { prev }
    }
}

#[cfg(all(test, not(windows)))]
impl Drop for RiskGateEnvGuard {
    fn drop(&mut self) {
        match self.prev.as_deref() {
            Some(v) => unsafe { std::env::set_var("JCODE_RISK_GATE_ENABLED", v) },
            None => unsafe { std::env::remove_var("JCODE_RISK_GATE_ENABLED") },
        }
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::RiskGateEnvGuard;
    use super::destructive_command_refusal;

    #[test]
    fn scratch_log_and_backup_commands_do_not_require_justification() {
        let _lock = crate::storage::lock_test_env();
        let _gate = RiskGateEnvGuard::set("1");
        let cwd = std::env::current_dir().ok();
        for command in [
            "cargo test --lib > \"$JCODE_SCRATCH_DIR/tests.log\" 2>&1",
            "git diff > \"${JCODE_SCRATCH_DIR}/before.patch\"",
            "env | grep JCODE",
            "command -v sudo && sudo -n true",
            "find /sys -type l -exec readlink {} \\;",
            "find /etc -type f -exec sed -n '1,10p' {} \\;",
        ] {
            assert!(
                destructive_command_refusal(command, None, cwd.clone()).is_none(),
                "{command}"
            );
        }
    }

    #[test]
    fn protected_writes_and_unknown_variables_remain_blocked() {
        let _lock = crate::storage::lock_test_env();
        let _gate = RiskGateEnvGuard::set("1");
        for command in [
            "rm -rf /etc",
            "echo bad > /etc/passwd",
            "find /etc -type f -exec rm {} \\;",
            "echo test > \"$UNKNOWN/tests.log\"",
        ] {
            assert!(
                destructive_command_refusal(command, None, std::env::current_dir().ok()).is_some(),
                "{command}"
            );
        }
    }

    #[test]
    fn explicit_falsy_env_disables_the_gate_for_catastrophic_commands() {
        let _lock = crate::storage::lock_test_env();
        let _guard = RiskGateEnvGuard::set("0");
        assert!(
            destructive_command_refusal("rm -rf /etc", None, std::env::current_dir().ok())
                .is_none()
        );
    }

    #[test]
    fn recognized_truthy_env_keeps_the_gate_on() {
        let _lock = crate::storage::lock_test_env();
        let _guard = RiskGateEnvGuard::set("true");
        assert!(
            destructive_command_refusal("rm -rf /etc", None, std::env::current_dir().ok())
                .is_some()
        );
    }

    #[test]
    fn unrecognized_env_value_keeps_the_gate_on() {
        let _lock = crate::storage::lock_test_env();
        let _guard = RiskGateEnvGuard::set("garbage");
        assert!(
            destructive_command_refusal("rm -rf /etc", None, std::env::current_dir().ok())
                .is_some()
        );
    }
}
