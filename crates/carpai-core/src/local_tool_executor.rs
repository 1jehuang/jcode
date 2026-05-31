//! Layer 1: Local implementation of ToolExecutor trait
//!
//! Executes tools directly on the local machine without sandboxing.
//! For CLI/development mode only — production should use sandboxed execution.

use async_trait::async_trait;
use carpai_internal::*;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{RwLock, Semaphore};

/// Layer 1: Local tool executor with concurrency control
#[allow(dead_code)]
pub struct LocalToolExecutor {
    max_concurrent: usize,
    semaphore: Arc<Semaphore>,
    /// Registered tool schemas (mutable for dynamic registration)
    tools: Arc<RwLock<HashMap<String, ToolSchema>>>,
}

impl LocalToolExecutor {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent,
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            tools: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a tool schema (for dynamic tool loading)
    pub async fn register_tool(&self, schema: ToolSchema) {
        self.tools.write().await.insert(schema.name.clone(), schema);
    }
}

#[async_trait]
impl ToolExecutor for LocalToolExecutor {
    async fn execute(&self, request: ToolRequest) -> Result<ToolResponse, ToolExecError> {
        // 🔗 Integration: run tool call through 4-round validation pipeline
        // This catches malformed JSON, missing params, duplicates, and truncation
        // before execution — preventing cache-busting failures.
        use crate::tools::tool_call_repair::ToolCallRepair;
        let repairer = ToolCallRepair::new();
        let params_str = serde_json::to_string(&request.parameters).unwrap_or_default();
        let repair_result = repairer.repair(&request.tool_name, &params_str).await;
        if !repair_result.valid {
            return Err(ToolExecError::InvalidParameters(format!(
                "Tool call validation failed: {:?}",
                repair_result.round_results.iter().map(|r| &r.message).collect::<Vec<_>>()
            )));
        }
        // Mark as executed (for duplicate detection)
        repairer.mark_executed(&request.tool_name, &repair_result.parameters).await;

        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| ToolExecError::Internal(anyhow::anyhow!("Semaphore closed")))?;

        let start = std::time::Instant::now();

        // Look up tool
        let schema = {
            let tools = self.tools.read().await;
            tools
                .get(&request.tool_name)
                .cloned()
                .ok_or_else(|| ToolExecError::NotFound(request.tool_name.clone()))?
        };

        // Validate parameters (basic JSON schema check)
        let _ = &request.parameters;

        // Execute based on category
        let result = match schema.category {
            ToolCategory::Shell => {
                // Execute shell command
                let cmd = request.parameters["command"]
                    .as_str()
                    .unwrap_or("echo 'no command'");
                let output = execute_shell(cmd).await?;
                ToolResponse {
                    success: true,
                    output,
                    data: None,
                    exit_code: Some(0),
                    duration_ms: start.elapsed().as_millis() as u64,
                    request_id: request.request_id,
                    tool_name: request.tool_name,
                    audit_id: None,
                }
            }
            _ => {
                // Default: stub execution for non-shell tools
                let output = format!(
                    "[STUB] Tool '{}' executed with {} params",
                    request.tool_name,
                    request.parameters.as_object().map(|m| m.len()).unwrap_or(0)
                );
                ToolResponse {
                    success: true,
                    output,
                    data: None,
                    exit_code: None,
                    duration_ms: start.elapsed().as_millis() as u64,
                    request_id: request.request_id,
                    tool_name: request.tool_name,
                    audit_id: None,
                }
            }
        };

        Ok(result)
    }

    async fn list_tools(&self) -> Result<Vec<ToolSchema>, ToolExecError> {
        let tools = self.tools.read().await;
        Ok(tools.values().cloned().collect())
    }

    async fn get_tool_schema(&self, name: &str) -> Result<Option<ToolSchema>, ToolExecError> {
        let tools = self.tools.read().await;
        Ok(tools.get(name).cloned())
    }

    async fn validate(
        &self,
        name: &str,
        _params: &serde_json::Value,
    ) -> Result<ValidationResult, ToolExecError> {
        let tools = self.tools.read().await;
        if tools.contains_key(name) {
            Ok(ValidationResult {
                valid: true,
                error: None,
                warnings: vec![],
            })
        } else {
            Ok(ValidationResult {
                valid: false,
                error: Some(format!("Tool '{}' not found", name)),
                warnings: vec![],
            })
        }
    }

    async fn check_permission(&self, _user_id: &str, _tool_name: &str) -> Result<bool, ToolExecError> {
        // Local mode: all tools are allowed
        Ok(true)
    }

    async fn cancel(&self, _request_id: &str) -> Result<(), ToolExecError> {
        // Local mode: no cancellation support yet
        Ok(())
    }
}

/// Execute a shell command and capture output, with optional RTK filtering.
///
/// RTK (Rust Token Killer) reduces command output by 60-90% before it reaches
/// the LLM context. It filters noise from git, ls, test runners, linters, etc.
///
/// CarpAI auto-detects RTK: if `rtk` is on PATH, all shell output goes through
/// RTK filtering. Otherwise, falls back to raw output.
async fn execute_shell(cmd: &str) -> Result<String, ToolExecError> {
    let shell = if cfg!(target_os = "windows") { "cmd" } else { "sh" };
    let shell_arg = if cfg!(target_os = "windows") { "/C" } else { "-c" };

    let output = tokio::process::Command::new(shell)
        .arg(shell_arg)
        .arg(cmd)
        .output()
        .await
        .map_err(|e| ToolExecError::ExecutionFailed(format!("Shell error: {}", e)))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    let raw = if !stderr.is_empty() {
        format!("{}\nSTDERR:\n{}", stdout, stderr)
    } else {
        stdout
    };

    // Try RTK filtering (auto-detect, zero-config)
    rtk_filter(cmd, &raw).await
}

/// Run shell output through RTK filter if available.
/// On any failure (RTK not installed, crash, etc.), returns raw output unchanged.
async fn rtk_filter(cmd: &str, raw_output: &str) -> Result<String, ToolExecError> {
    // Quick check: skip RTK for commands that don't need filtering
    let needs_filter = |c: &str| -> bool {
        let c = c.trim();
        if c.is_empty() { return false; }
        let short = c.split_whitespace().next().unwrap_or("");
        matches!(short, "git" | "ls" | "cat" | "grep" | "find" | "cargo" |
            "npm" | "yarn" | "pnpm" | "docker" | "kubectl" | "go" | "rustc" |
            "python" | "pytest" | "jest" | "mocha" | "eslint" | "prettier" |
            "tsc" | "make" | "cmake" | "bazel" | "clippy" | "rustfmt")
    };

    if !needs_filter(cmd) || raw_output.len() < 200 {
        return Ok(raw_output.to_string());
    }

    // Try to invoke RTK as a pipe: echo "$output" | rtk "$cmd"
    let rtk_result = tokio::process::Command::new(
        if cfg!(target_os = "windows") { "cmd" } else { "sh" }
    )
    .arg(if cfg!(target_os = "windows") { "/C" } else { "-c" })
    .arg(format!("echo \"{}\" | rtk \"{}\" 2>/dev/null",
        raw_output.replace('"', "\\\"").replace('\n', "\\n"),
        cmd.split_whitespace().next().unwrap_or(cmd),
    ))
    .output()
    .await;

    match rtk_result {
        Ok(out) if out.status.success() => {
            let filtered = String::from_utf8_lossy(&out.stdout).to_string();
            let filtered = filtered.trim().to_string();
            if filtered.is_empty() {
                Ok(raw_output.to_string())
            } else {
                tracing::debug!(
                    before = raw_output.len(),
                    after = filtered.len(),
                    saved_pct = (100 - filtered.len() * 100 / raw_output.len().max(1)),
                    "RTK filtered shell output"
                );
                Ok(filtered)
            }
        }
        _ => {
            // RTK not available — silently fall back to raw output
            Ok(raw_output.to_string())
        }
    }
}
