//! Stub: Compilation Engine
//! Bridge to root crate's full compilation pipeline — Phase 1E will merge.

/// Result of a cargo check invocation
pub struct CompilationResult {
    pub success: bool,
    pub errors: Vec<CompileError>,
    pub warnings: Vec<String>,
    pub raw_output: String,
    pub truncated: bool,
    pub duration_ms: u64,
}

/// A single compilation error
pub struct CompileError {
    pub message: String,
    pub file: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

/// Full compilation engine with cargo check
pub struct CompilationEngine;

impl CompilationEngine {
    pub fn new(_workspace: &std::path::Path) -> Self { Self }

    pub async fn cargo_check(&self, _args: &[&str]) -> CompilationResult {
        CompilationResult {
            success: true,
            errors: vec![],
            warnings: vec![],
            raw_output: String::new(),
            truncated: false,
            duration_ms: 0,
        }
    }

    pub fn format_fix_prompt(&self, _result: &CompilationResult) -> String {
        "[STUB] No errors to fix".into()
    }

    pub async fn stats(&self) -> String {
        "[STUB] Compilation stats".into()
    }
}

/// Auto-fix loop for compilation errors (3-iteration repair)
pub struct AutoFixLoop;

impl AutoFixLoop {
    pub fn new(_workspace: &std::path::Path, _config: FixLoopConfig) -> Self { Self }
}

/// Configuration for the auto-fix loop
pub struct FixLoopConfig;

impl Default for FixLoopConfig {
    fn default() -> Self { Self }
}

/// Manager for recovering from truncated LLM output
pub struct OutputRecoveryManager;

impl OutputRecoveryManager {
    pub fn new(_max_recovery_attempts: u32) -> Self { Self }
    pub async fn try_recover(&self) -> Option<String> { None }
}
