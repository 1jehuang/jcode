//! Self-Learning Bug Detector — Learns from CacheTracker + compilation data
//!
//! Detects common coding issues by analyzing patterns in:
//! - Cache violation events (repeated compilation failures on same files)
//! - Token usage spikes (unusually expensive operations)
//! - Circuit breaker trips (repeated failures on same tools)
//! - Cache optimization misses (frequently invalidated prefixes)
//!
//! Inspired by Cursor's Bugbot: learns from project-specific patterns.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Types of bugs the detector can identify
#[derive(Debug, Clone, PartialEq)]
pub enum BugPattern {
    /// Repeated compilation errors in the same file
    RepeatedCompileError { file: String, error_count: u32 },
    /// Unusually expensive operations (high token usage)
    ExpensiveOperation { tool: String, avg_tokens: u64 },
    /// Circuit breaker frequently tripped on same operation
    FrequentFailure { tool: String, fail_count: u32 },
    /// Cache prefix frequently invalidated (dynamic content in system prompt)
    CachePrefixInstability { session_id: String, changes: u32 },
    /// Memory leak pattern (continuously growing context)
    ContextBlowup { session_id: String, growth_rate: f64 },
}

/// Bug severity level
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BugSeverity {
    Info,
    Warning,
    Critical,
}

/// A detected bug with context
#[derive(Debug, Clone)]
pub struct BugReport {
    pub pattern: BugPattern,
    pub severity: BugSeverity,
    pub description: String,
    pub suggestion: String,
    pub detected_at: Instant,
    pub confidence: f64, // 0.0 - 1.0
}

/// Self-learning bug detector
pub struct BugDetector {
    /// Track compile errors per file (rolling window)
    compile_errors: Arc<RwLock<HashMap<String, VecDeque<Instant>>>>,
    /// Track expensive operations (tool → avg tokens)
    tool_costs: Arc<RwLock<HashMap<String, VecDeque<u64>>>>,
    /// Track operation failures (tool → count)
    tool_failures: Arc<RwLock<HashMap<String, u32>>>,
    /// Track prefix changes per session
    prefix_changes: Arc<RwLock<HashMap<String, u32>>>,
    /// Detected bugs (recent only)
    detected_bugs: Arc<RwLock<Vec<BugReport>>>,
    /// Detection window (how long to keep history)
    window: Duration,
    /// Minimum observations before reporting
    min_observations: u32,
}

impl BugDetector {
    pub fn new() -> Self {
        Self {
            compile_errors: Arc::new(RwLock::new(HashMap::new())),
            tool_costs: Arc::new(RwLock::new(HashMap::new())),
            tool_failures: Arc::new(RwLock::new(HashMap::new())),
            prefix_changes: Arc::new(RwLock::new(HashMap::new())),
            detected_bugs: Arc::new(RwLock::new(Vec::new())),
            window: Duration::from_secs(3600), // 1 hour window
            min_observations: 3,
        }
    }

    /// Report a compilation error (called after cargo check fails)
    pub async fn report_compile_error(&self, file: &str) {
        let mut errors = self.compile_errors.write().await;
        let now = Instant::now();
        let entry = errors.entry(file.to_string()).or_insert_with(VecDeque::new);
        entry.push_back(now);
        // Prune old entries
        while let Some(&t) = entry.front() {
            if now - t > self.window {
                entry.pop_front();
            } else {
                break;
            }
        }

        // Check threshold: ≥3 errors in the same file within window = bug
        if entry.len() >= self.min_observations as usize {
            let report = BugReport {
                pattern: BugPattern::RepeatedCompileError {
                    file: file.to_string(),
                    error_count: entry.len() as u32,
                },
                severity: BugSeverity::Warning,
                description: format!("File '{}' has {} compilation errors in the last hour", file, entry.len()),
                suggestion: "Check for type mismatches, missing imports, or module structure changes".into(),
                detected_at: now,
                confidence: (entry.len() as f64 / 10.0).min(1.0),
            };
            self.detected_bugs.write().await.push(report);
        }
    }

    /// Report a tool execution cost (for detecting expensive operations)
    pub async fn report_tool_cost(&self, tool: &str, tokens: u64) {
        let mut costs = self.tool_costs.write().await;
        let entry = costs.entry(tool.to_string()).or_insert_with(VecDeque::new);
        entry.push_back(tokens);
        if entry.len() > 100 {
            entry.pop_front();
        }

        // Check if average cost is unusually high (> 10K tokens)
        let avg: u64 = entry.iter().sum::<u64>() / entry.len().max(1) as u64;
        if avg > 10_000 && entry.len() >= 3 {
            self.detected_bugs.write().await.push(BugReport {
                pattern: BugPattern::ExpensiveOperation {
                    tool: tool.to_string(),
                    avg_tokens: avg,
                },
                severity: BugSeverity::Info,
                description: format!("Tool '{}' averages {} tokens per call — may indicate inefficiency", tool, avg),
                suggestion: "Consider breaking the task into smaller steps or using a more specific tool".into(),
                detected_at: Instant::now(),
                confidence: 0.6,
            });
        }
    }

    /// Report a tool failure (circuit breaker trip, permission denied, etc.)
    pub async fn report_tool_failure(&self, tool: &str) {
        let mut failures = self.tool_failures.write().await;
        let count = failures.entry(tool.to_string()).or_insert(0);
        *count += 1;

        if *count >= self.min_observations {
            self.detected_bugs.write().await.push(BugReport {
                pattern: BugPattern::FrequentFailure {
                    tool: tool.to_string(),
                    fail_count: *count,
                },
                severity: BugSeverity::Warning,
                description: format!("Tool '{}' has failed {} times — may be misconfigured or unavailable", tool, count),
                suggestion: "Check tool configuration, permissions, and endpoint availability".into(),
                detected_at: Instant::now(),
                confidence: 0.7,
            });
        }
    }

    /// Report a prefix change (cache invalidation)
    pub async fn report_prefix_change(&self, session_id: &str) {
        let mut changes = self.prefix_changes.write().await;
        let count = changes.entry(session_id.to_string()).or_insert(0);
        *count += 1;

        if *count >= 5 {
            self.detected_bugs.write().await.push(BugReport {
                pattern: BugPattern::CachePrefixInstability {
                    session_id: session_id.to_string(),
                    changes: *count,
                },
                severity: BugSeverity::Critical,
                description: format!(
                    "Session '{}' prefix changed {} times — KV Cache completely invalidated!",
                    session_id, count
                ),
                suggestion: "Ensure no dynamic content (timestamps, IDs) is injected into the system prompt. Use CacheAwareContextBuilder's draft zone for all dynamic data.".into(),
                detected_at: Instant::now(),
                confidence: 0.95,
            });
        }
    }

    /// Get all currently detected bugs
    pub async fn get_bugs(&self) -> Vec<BugReport> {
        self.detected_bugs.read().await.clone()
    }

    /// Get bugs filtered by severity
    pub async fn get_bugs_by_severity(&self, min_severity: BugSeverity) -> Vec<BugReport> {
        let bugs = self.detected_bugs.read().await;
        bugs.iter().filter(|b| match min_severity {
            BugSeverity::Info => true,
            BugSeverity::Warning => matches!(b.severity, BugSeverity::Warning | BugSeverity::Critical),
            BugSeverity::Critical => b.severity == BugSeverity::Critical,
        }).cloned().collect()
    }

    /// Clear detected bugs (e.g., after they've been displayed)
    pub async fn clear_bugs(&self) {
        self.detected_bugs.write().await.clear();
    }

    /// Get stats summary
    pub async fn stats(&self) -> BugDetectorStats {
        let compile_count = self.compile_errors.read().await.len();
        let tool_cost_count = self.tool_costs.read().await.len();
        let bug_count = self.detected_bugs.read().await.len();

        BugDetectorStats {
            tracked_files: compile_count as u32,
            tracked_tools: tool_cost_count as u32,
            active_bugs: bug_count as u32,
        }
    }
}

/// Bug detector statistics
#[derive(Debug, Clone)]
pub struct BugDetectorStats {
    pub tracked_files: u32,
    pub tracked_tools: u32,
    pub active_bugs: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_detect_repeated_errors() {
        let detector = BugDetector::new();
        detector.report_compile_error("src/main.rs").await;
        detector.report_compile_error("src/main.rs").await;
        detector.report_compile_error("src/main.rs").await;

        let bugs = detector.get_bugs().await;
        assert!(bugs.iter().any(|b| matches!(&b.pattern, BugPattern::RepeatedCompileError { file, .. } if file == "src/main.rs")));
    }

    #[tokio::test]
    async fn test_detect_prefix_instability() {
        let detector = BugDetector::new();
        for _ in 0..5 {
            detector.report_prefix_change("sess-1").await;
        }
        let critical = detector.get_bugs_by_severity(BugSeverity::Critical).await;
        assert!(!critical.is_empty(), "Should detect critical prefix instability");
    }
}
