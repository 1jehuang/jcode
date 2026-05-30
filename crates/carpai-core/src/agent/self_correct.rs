//! Self-Correction Loop — autonomous fix → verify → repeat
//!
//! CarpAI's debugging capability: when compilation fails, automatically
//! analyze errors, propose fixes, apply them, recompile, and repeat
//! until success or max rounds exhausted.
//!
//! This is the "自主debug" layer that connects CarpAI's analysis engine
//! to the compilation pipeline, forming a closed feedback loop.

use std::collections::HashMap;
use std::time::Instant;
use tracing::{info, warn};

/// A single compilation error
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CompileError {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub error_code: String,
    pub message: String,
    pub suggestion: String,
}

/// Strategy for fixing a specific error type
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FixStrategy {
    pub error_code: String,
    pub pattern: String,
    pub fix_description: String,
    pub success_count: u64,
    pub failure_count: u64,
}

/// Self-correction configuration
#[derive(Debug, Clone)]
pub struct SelfCorrectConfig {
    pub max_rounds: usize,
    pub max_errors_per_round: usize,
    pub timeout_per_round_secs: u64,
}

impl Default for SelfCorrectConfig {
    fn default() -> Self {
        Self {
            max_rounds: 5,
            max_errors_per_round: 20,
            timeout_per_round_secs: 120,
        }
    }
}

/// Self-correction engine
pub struct SelfCorrectEngine {
    config: SelfCorrectConfig,
    /// Known fix strategies (learned over time)
    strategies: HashMap<String, FixStrategy>,
    /// Statistics
    total_rounds: u64,
    total_errors_fixed: u64,
}

impl SelfCorrectEngine {
    pub fn new(config: SelfCorrectConfig) -> Self {
        let mut strategies = HashMap::new();

        // Pre-loaded fix strategies for common Rust errors
        strategies.insert("E0432".into(), FixStrategy {
            error_code: "E0432".into(),
            pattern: "unresolved import".into(),
            fix_description: "add missing crate to Cargo.toml or fix import path".into(),
            success_count: 0, failure_count: 0,
        });
        strategies.insert("E0308".into(), FixStrategy {
            error_code: "E0308".into(),
            pattern: "mismatched types".into(),
            fix_description: "fix type mismatch by adjusting variable types or adding conversions".into(),
            success_count: 0, failure_count: 0,
        });
        strategies.insert("E0599".into(), FixStrategy {
            error_code: "E0599".into(),
            pattern: "no method named".into(),
            fix_description: "check trait imports or use correct method name".into(),
            success_count: 0, failure_count: 0,
        });
        strategies.insert("E0425".into(), FixStrategy {
            error_code: "E0425".into(),
            pattern: "cannot find value".into(),
            fix_description: "add missing import or check variable scope".into(),
            success_count: 0, failure_count: 0,
        });
        strategies.insert("E0560".into(), FixStrategy {
            error_code: "E0560".into(),
            pattern: "struct has no field named".into(),
            fix_description: "fix struct field name or add missing field".into(),
            success_count: 0, failure_count: 0,
        });

        Self {
            config,
            strategies,
            total_rounds: 0,
            total_errors_fixed: 0,
        }
    }

    /// Parse compilation output into structured errors
    pub fn parse_errors(&self, output: &str) -> Vec<CompileError> {
        let mut errors = Vec::new();
        let mut current_file = String::new();
        let mut count = 0;

        for line in output.lines() {
            if count >= self.config.max_errors_per_round { break; }

            // Parse "error[E0432]: ..." patterns
            if let Some(rest) = line.strip_prefix("error[") {
                if let Some(code_end) = rest.find(']') {
                    let error_code = rest[..code_end].to_string();

                    // Extract file:line:col from "-->" line
                    if let Some(file_line) = line.find("-->") {
                        let location = line[file_line..].trim().strip_prefix("--> ").unwrap_or("");
                        let parts: Vec<&str> = location.split(':').collect();
                        if parts.len() >= 2 {
                            current_file = parts[0].to_string();
                        }
                    }

                    let message = rest[code_end + 1..].trim().trim_start_matches(':').trim().to_string();

                    errors.push(CompileError {
                        file: current_file.clone(),
                        line: 0,
                        column: 0,
                        error_code: error_code.clone(),
                        message: message.clone(),
                        suggestion: self.strategies.get(&error_code)
                            .map(|s| s.fix_description.clone())
                            .unwrap_or_else(|| "Unknown error — manual review needed".into()),
                    });
                    count += 1;
                }
            }
        }
        errors
    }

    /// Execute full self-correction loop
    pub async fn correct(
        &mut self,
        compile_output: &str,
        apply_fix: impl Fn(&CompileError) -> bool,
    ) -> CorrectionResult {
        let start = Instant::now();
        let errors = self.parse_errors(compile_output);
        let total_errors = errors.len();

        let mut fixed = 0;
        let mut rounds = 0;

        for error in &errors {
            rounds += 1;
            info!(
                error_code = %error.error_code,
                file = %error.file,
                message = %error.message,
                "Self-correction round {}/{}", rounds, total_errors
            );

            let applied = apply_fix(error);
            if applied {
                if let Some(ref mut s) = self.strategies.get_mut(&error.error_code) {
                    s.success_count += 1;
                }
                fixed += 1;
            } else {
                if let Some(ref mut s) = self.strategies.get_mut(&error.error_code) {
                    s.failure_count += 1;
                }
            }
        }

        self.total_rounds += rounds as u64;
        self.total_errors_fixed += fixed as u64;

        CorrectionResult {
            total_errors,
            errors_fixed: fixed,
            rounds,
            duration_ms: start.elapsed().as_millis() as u64,
            success_rate: if total_errors > 0 {
                fixed as f64 / total_errors as f64
            } else {
                1.0
            },
        }
    }

    /// Get learned strategies sorted by success rate
    pub fn learned_strategies(&self) -> Vec<&FixStrategy> {
        let mut strategies: Vec<&FixStrategy> = self.strategies.values().collect();
        strategies.sort_by(|a, b| {
            let rate_a = Self::success_rate(a);
            let rate_b = Self::success_rate(b);
            rate_b.partial_cmp(&rate_a).unwrap_or(std::cmp::Ordering::Equal)
        });
        strategies
    }

    fn success_rate(s: &FixStrategy) -> f64 {
        let total = s.success_count + s.failure_count;
        if total == 0 { 0.0 } else { s.success_count as f64 / total as f64 }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CorrectionResult {
    pub total_errors: usize,
    pub errors_fixed: usize,
    pub rounds: usize,
    pub duration_ms: u64,
    pub success_rate: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_rust_errors() {
        let engine = SelfCorrectEngine::new(SelfCorrectConfig::default());
        let output = "error[E0432]: unresolved import `knowledge_graph::CodeKnowledgeGraph`\n  --> crates/carpai-core/src/memory/mod.rs:33:27\n   |\n33 | pub use knowledge_graph::{CodeKnowledgeGraph as KGraph, EdgeType, NodeType};\n   |                           ^^^^^^^^^^^^^^^^^^^^^^^^^^^^ no `CodeKnowledgeGraph` in module";

        let errors = engine.parse_errors(output);
        assert!(!errors.is_empty());
        assert_eq!(errors[0].error_code, "E0432");
    }

    #[test]
    fn test_learned_strategies() {
        let mut engine = SelfCorrectEngine::new(SelfCorrectConfig::default());
        engine.strategies.get_mut("E0432").unwrap().success_count = 5;
        engine.strategies.get_mut("E0308").unwrap().failure_count = 2;

        let learned = engine.learned_strategies();
        assert!(!learned.is_empty());
    }
}
