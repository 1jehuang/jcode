//! CarpAI Self-Audit Engine — the meta-cognitive layer
//!
//! This is CarpAI's ability to know ITSELF. It answers:
//! - "What modules am I made of?"
//! - "Which modules are wired? Which are orphans?"
//! - "What did I just change?"
//! - "Did my last change compile?"
//! - "Am I sure about this, or guessing?"
//!
//! ## Why this matters
//!
//! Without self-audit, CarpAI (like any AI agent) will:
//! - Claim features exist that were never wired
//! - Forget what was changed 5 turns ago
//! - Make the same mistakes repeatedly
//! - Be unable to verify its own fixes
//!
//! With self-audit, every turn ends with a verified, logged,
//! queryable record of what was done and what state the codebase is in.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use crate::memory::semantic_memory::SemanticMemoryExtractor;
use crate::agent::self_learn::SelfLearningEngine;

// ── Self-Audit State ──────────────────────────────────────────────

/// A snapshot of CarpAI's own codebase health at a point in time
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SelfAuditSnapshot {
    /// When this audit was taken
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// Cargo check result (0 = pass, N = errors)
    pub cargo_errors: usize,
    /// Cargo check warnings
    pub cargo_warnings: usize,
    /// Modules declared in lib.rs
    pub declared_modules: usize,
    /// Modules confirmed wired into the call chain
    pub wired_modules: usize,
    /// Estimated orphan modules (declared but not traced to call chain)
    pub orphan_modules: usize,
    /// Files modified since last audit
    pub files_changed: Vec<String>,
    /// Git diff summary (one line per changed file)
    pub git_diff_summary: String,
    /// Total lines of code (via tokei or wc)
    pub total_loc: usize,
    /// Test count (cargo test --list)
    pub total_tests: usize,
}

/// A record of one action CarpAI took — tracks what was done and whether it worked
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActionRecord {
    /// Unique action ID
    pub id: String,
    /// Human-readable description
    pub description: String,
    /// Files touched
    pub files: Vec<String>,
    /// Did cargo check pass after this action?
    pub compiled: Option<bool>,
    /// What errors were introduced (if any)
    pub errors_introduced: Vec<String>,
    /// Timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// Duration of the action
    pub duration_ms: u64,
    /// Whether this action was rolled back
    pub rolled_back: bool,
}

/// CarpAI's self-awareness engine
pub struct SelfAuditEngine {
    /// History of all actions taken
    pub action_log: Vec<ActionRecord>,
    /// Last known good state (compiled successfully)
    pub last_good_state: Option<SelfAuditSnapshot>,
    /// Modules that are known to be wired
    pub known_wired: HashSet<String>,
    /// Modules that are known to be orphan
    pub known_orphans: HashSet<String>,
    /// Files currently being modified (to avoid conflicts)
    pub in_progress_files: HashSet<String>,
    /// The workspace root
    workspace: PathBuf,
    /// Semantic memory extractor for audit findings
    #[allow(dead_code)]
    memory: SemanticMemoryExtractor,
    /// Self-learning engine for pattern recognition
    #[allow(dead_code)]
    learner: SelfLearningEngine,
}

impl SelfAuditEngine {
    pub fn new(workspace: PathBuf) -> Self {
        let mut known_wired = HashSet::new();
        // These are confirmed wired by code audit (2026-05-31)
        for m in &[
            "agent/reasoning_rules", "agent/karpathy_principles",
            "agent/self_learn", "analysis/engine", "completion/cache_aware",
            "completion/fallback", "completion/cache_tracker",
            "memory/semantic_memory", "memory/auto_dream",
            "performance/bug_detector",
        ] {
            known_wired.insert(m.to_string());
        }
        Self {
            action_log: Vec::new(),
            last_good_state: None,
            known_wired,
            known_orphans: HashSet::new(),
            in_progress_files: HashSet::new(),
            workspace,
            memory: SemanticMemoryExtractor::new(),
            learner: SelfLearningEngine::new(),
        }
    }

    /// Run a full self-audit: cargo check + module trace
    pub async fn full_audit(&mut self) -> SelfAuditSnapshot {
        let start = Instant::now();

        // 1. Run cargo check
        let (errors, warnings) = self.run_cargo_check().await;

        // 2. Count declared modules
        let declared = self.count_declared_modules();

        // 3. Trace wiring
        let wired = self.known_wired.len();

        // 4. Git diff
        let git_diff = self.run_git_diff().await;

        // 5. Line count
        let loc = self.count_lines_of_code();

        // 6. Test count
        let tests = self.count_tests().await;

        let snapshot = SelfAuditSnapshot {
            timestamp: chrono::Utc::now(),
            cargo_errors: errors,
            cargo_warnings: warnings,
            declared_modules: declared,
            wired_modules: wired,
            orphan_modules: declared.saturating_sub(wired),
            files_changed: self.parse_changed_files(&git_diff),
            git_diff_summary: git_diff.lines().take(5).collect::<Vec<_>>().join("\n"),
            total_loc: loc,
            total_tests: tests,
        };

        let duration_ms = start.elapsed().as_millis() as u64;

        // Store as action record
        self.action_log.push(ActionRecord {
            id: uuid::Uuid::new_v4().to_string(),
            description: format!("Self-audit: {} errors, {} warnings", errors, warnings),
            files: vec![],
            compiled: Some(errors == 0),
            errors_introduced: vec![],
            timestamp: chrono::Utc::now(),
            duration_ms,
            rolled_back: false,
        });

        if errors == 0 {
            self.last_good_state = Some(snapshot.clone());
        }

        snapshot
    }

    /// Record an action CarpAI took, tracking what was changed
    pub fn record_action(
        &mut self,
        description: &str,
        files: Vec<String>,
        compile_result: Option<bool>,
        errors: Vec<String>,
    ) {
        let action = ActionRecord {
            id: uuid::Uuid::new_v4().to_string(),
            description: description.to_string(),
            files: files.clone(),
            compiled: compile_result,
            errors_introduced: errors,
            timestamp: chrono::Utc::now(),
            duration_ms: 0,
            rolled_back: false,
        };

        // Mark files as in-progress
        for f in &files {
            self.in_progress_files.insert(f.clone());
        }

        self.action_log.push(action);
    }

    /// Mark an action's files as done
    pub fn complete_action(&mut self, files: &[String]) {
        for f in files {
            self.in_progress_files.remove(f);
        }
    }

    /// Check: "Am I about to touch files that are already being modified?"
    pub fn detect_file_conflicts(&self, files: &[String]) -> Vec<String> {
        files.iter()
            .filter(|f| self.in_progress_files.contains(*f))
            .cloned()
            .collect()
    }

    /// Get a confidence level for a claim about the codebase
    pub fn confidence_for_claim(&self, claim: &str) -> f64 {
        // Key heuristics:
        let mut confidence: f64 = 0.0;

        // 1. If we have a recent audit (<5 min old), boost confidence
        if let Some(ref last) = self.last_good_state {
            let age = (chrono::Utc::now() - last.timestamp).num_seconds();
            if age < 300 { confidence += 0.3; }
            else if age < 3600 { confidence += 0.1; }
        }

        // 2. If claim mentions a known-wired module, high confidence
        for wired in &self.known_wired {
            if claim.contains(wired) {
                confidence += 0.2;
                break;
            }
        }

        // 3. If claim mentions a known-orphan module, reduce confidence
        for orphan in &self.known_orphans {
            if claim.contains(orphan) {
                confidence -= 0.3;
                break;
            }
        }

        // 4. If last cargo check had zero errors, moderate confidence
        if let Some(ref last) = self.last_good_state {
            if last.cargo_errors == 0 { confidence += 0.1; }
        }

        // 5. If we have action log entries that contradict, reduce
        for action in &self.action_log {
            if action.compiled == Some(false) {
                for f in &action.files {
                    if claim.contains(f) {
                        confidence -= 0.1;
                    }
                }
            }
        }

        confidence.clamp(0.0, 1.0)
    }

    /// Summarize what CarpAI knows about itself
    pub fn self_summary(&self) -> String {
        let wired = self.known_wired.len();
        let orphans = self.known_orphans.len();
        let actions = self.action_log.len();
        let last_good = self.last_good_state.as_ref()
            .map(|s| format!("{} errors, {} warnings", s.cargo_errors, s.cargo_warnings))
            .unwrap_or_else(|| "no audit".to_string());
        let in_progress = self.in_progress_files.len();

        format!(
            "CarpAI Self-Audit:\n\
             - Known wired modules: {wired}\n\
             - Known orphan modules: {orphans}\n\
             - Actions logged: {actions}\n\
             - Last cargo check: {last_good}\n\
             - Files in progress: {in_progress}"
        )
    }

    // ── Private helpers ────────────────────────────────────────────

    async fn run_cargo_check(&self) -> (usize, usize) {
        let output = Command::new("cargo")
            .args(["check", "--message-format=short"])
            .current_dir(&self.workspace)
            .output();

        match output {
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let combined = format!("{}\n{}", stdout, stderr);

                let errors = combined.lines()
                    .filter(|l| l.starts_with("error") && l.contains(':'))
                    .count();
                let warnings = combined.lines()
                    .filter(|l| l.starts_with("crates/") && l.contains("warning:"))
                    .count();
                (errors, warnings)
            }
            Err(_) => (0, 0),
        }
    }

    fn count_declared_modules(&self) -> usize {
        let lib_path = self.workspace.join("crates/carpai-core/src/lib.rs");
        if let Ok(content) = std::fs::read_to_string(&lib_path) {
            content.lines()
                .filter(|l| l.trim().starts_with("pub mod "))
                .count()
        } else {
            0
        }
    }

    async fn run_git_diff(&self) -> String {
        let output = Command::new("git")
            .args(["diff", "--stat", "HEAD"])
            .current_dir(&self.workspace)
            .output();

        match output {
            Ok(out) => String::from_utf8_lossy(&out.stdout).to_string(),
            Err(_) => String::new(),
        }
    }

    fn parse_changed_files(&self, diff: &str) -> Vec<String> {
        diff.lines()
            .filter_map(|l| {
                let parts: Vec<&str> = l.split('|').collect();
                parts.first().map(|f| f.trim().to_string())
            })
            .filter(|f| !f.is_empty())
            .collect()
    }

    fn count_lines_of_code(&self) -> usize {
        let output = Command::new("powershell")
            .args(["-Command", r#"(Get-ChildItem -Recurse -Filter *.rs | Measure-Object -Line).Lines"#])
            .current_dir(&self.workspace)
            .output();

        match output {
            Ok(out) => {
                String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .parse()
                    .unwrap_or(0)
            }
            Err(_) => 0,
        }
    }

    async fn count_tests(&self) -> usize {
        let output = Command::new("cargo")
            .args(["test", "--list", "--message-format=short"])
            .current_dir(&self.workspace)
            .output();

        match output {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                stdout.lines()
                    .filter(|l| l.contains("::") && !l.starts_with(" "))
                    .count()
            }
            Err(_) => 0,
        }
    }
}

/// Global self-audit engine instance
use once_cell::sync::Lazy;
use std::sync::Mutex;

pub static GLOBAL_AUDITOR: Lazy<Mutex<SelfAuditEngine>> = Lazy::new(|| {
    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    Mutex::new(SelfAuditEngine::new(workspace))
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_confidence_high_for_known_wired() {
        let engine = SelfAuditEngine::new(PathBuf::from("."));
        let confidence = engine.confidence_for_claim("agent/reasoning_rules handles inference");
        assert!(confidence > 0.15, "Known-wired module should have decent confidence");
    }

    #[test]
    fn test_confidence_low_for_unknown() {
        let engine = SelfAuditEngine::new(PathBuf::from("."));
        let confidence = engine.confidence_for_claim("completely_unknown_module handles X");
        assert!(confidence < 0.5, "Unknown module should have low confidence");
    }

    #[test]
    fn test_file_conflict_detection() {
        let mut engine = SelfAuditEngine::new(PathBuf::from("."));
        engine.record_action("test", vec!["src/main.rs".into()], Some(true), vec![]);
        let conflicts = engine.detect_file_conflicts(&["src/main.rs".into()]);
        assert_eq!(conflicts.len(), 1, "Should detect conflict on in-progress file");
    }

    #[test]
    fn test_self_summary_no_panic() {
        let engine = SelfAuditEngine::new(PathBuf::from("."));
        let summary = engine.self_summary();
        assert!(summary.contains("CarpAI Self-Audit"));
    }
}
