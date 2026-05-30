//! Spec-Driven Refactoring Tracker — OpenSpec inspired SDD pipeline
//!
//! Before CarpAI refactors any code, it generates a structured spec proposal
//! with BDD-style scenarios. After refactoring, it verifies the output against
//! the spec. The spec lives in the repo alongside the code — never lost in
//! chat history.
//!
//! ## OpenSpec 4-step pipeline adapted for CarpAI
//!
//! 1. **Proposal** — generate spec proposal from user intent + existing code
//! 2. **Apply** — CarpAI refactoring engine executes the spec
//! 3. **Verify** — cross-check output against spec scenarios
//! 4. **Archive** — completed spec moves to archive, git-tracked

use std::collections::HashMap;
use std::path::PathBuf;

/// A complete spec proposal for a refactoring task
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecProposal {
    /// Unique proposal ID
    pub id: String,
    /// Human-readable title
    pub title: String,
    /// What capability is being changed
    pub capability: String,
    /// Current behavior (before refactoring)
    pub from: String,
    /// Target behavior (after refactoring)
    pub to: String,
    /// BDD scenarios verifying the change
    pub scenarios: Vec<SpecScenario>,
    /// Implementation tasks (ordered)
    pub tasks: Vec<SpecTask>,
    /// Design decisions made during proposal
    pub design_decisions: Vec<String>,
    /// Affected files
    pub affected_files: Vec<String>,
    /// Created timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Current status
    pub status: SpecStatus,
}

/// A single BDD-style scenario
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecScenario {
    pub name: String,
    pub given: Vec<String>,
    pub when: Vec<String>,
    pub then: Vec<String>,
    pub estimated_complexity: ScenarioComplexity,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ScenarioComplexity {
    Simple,
    Moderate,
    Complex,
}

/// A single implementation task
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecTask {
    pub id: String,
    pub description: String,
    pub dependencies: Vec<String>,
    pub estimated_minutes: u32,
    pub status: TaskStatus,
    pub assigned_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
    Verified,
    Failed(String),
}

/// Overall spec lifecycle status
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SpecStatus {
    Draft,
    Proposed,
    InProgress,
    Verifying,
    Completed,
    Archived,
    Rejected(String),
}

/// Verification result after refactoring
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecVerification {
    pub proposal_id: String,
    /// Scenarios that passed verification
    pub passed: Vec<String>,
    /// Scenarios that failed verification
    pub failed: Vec<FailedScenario>,
    /// Overall pass rate
    pub pass_rate: f64,
    /// Whether the refactoring can be accepted
    pub acceptable: bool,
    /// Summary message
    pub summary: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FailedScenario {
    pub name: String,
    pub reason: String,
    pub suggested_fix: String,
}

/// Spec-Driven Refactoring Tracker
pub struct SpecTracker {
    /// All active proposals
    proposals: HashMap<String, SpecProposal>,
    /// Completed and archived proposals
    archive: Vec<SpecProposal>,
    /// Base directory for spec storage (usually .carpai/specs/)
    storage_dir: PathBuf,
}

impl SpecTracker {
    pub fn new(storage_dir: PathBuf) -> Self {
        Self {
            proposals: HashMap::new(),
            archive: Vec::new(),
            storage_dir,
        }
    }

    // === Pipeline Step 1: Proposal ===

    /// Generate a spec proposal from user intent
    pub fn create_proposal(
        &mut self,
        title: &str,
        capability: &str,
        from: &str,
        to: &str,
        affected_files: Vec<String>,
    ) -> &SpecProposal {
        let id = format!("PROJ-{}", uuid::Uuid::new_v4().to_string().split('-').next().unwrap_or("0000"));
        let proposal = SpecProposal {
            id: id.clone(),
            title: title.to_string(),
            capability: capability.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            scenarios: self.generate_behavior_scenarios(from, to),
            tasks: self.generate_task_breakdown(title, &affected_files),
            design_decisions: vec![
                format!("Target: {}", to),
                "Compatibility: backward compatible unless specified".to_string(),
                "Testing: unit tests must pass before verification".to_string(),
            ],
            affected_files,
            created_at: chrono::Utc::now(),
            status: SpecStatus::Proposed,
        };
        self.proposals.insert(id.clone(), proposal);
        self.proposals.get(&id).unwrap()
    }

    // === Pipeline Step 3: Verify ===

    /// Verify refactoring output against the spec
    pub fn verify(&self, proposal_id: &str, test_results: &HashMap<String, bool>) -> SpecVerification {
        let proposal = match self.proposals.get(proposal_id) {
            Some(p) => p,
            None => return SpecVerification {
                proposal_id: proposal_id.to_string(),
                passed: vec![],
                failed: vec![],
                pass_rate: 0.0,
                acceptable: false,
                summary: "Proposal not found".to_string(),
            },
        };

        let mut passed = Vec::new();
        let mut failed = Vec::new();

        for scenario in &proposal.scenarios {
            let key = format!("{}.{}", proposal.capability, scenario.name);
            match test_results.get(&key) {
                Some(true) => passed.push(scenario.name.clone()),
                Some(false) => failed.push(FailedScenario {
                    name: scenario.name.clone(),
                    reason: "Test assertion failed".to_string(),
                    suggested_fix: format!("Review scenario: {}", scenario.name),
                }),
                None => {
                    // Scenario not tested — mark as failed
                    failed.push(FailedScenario {
                        name: scenario.name.clone(),
                        reason: "No test result found for this scenario".to_string(),
                        suggested_fix: "Add test coverage for this scenario".to_string(),
                    });
                }
            }
        }

        let total = proposal.scenarios.len();
        let pass_rate = if total > 0 { passed.len() as f64 / total as f64 } else { 1.0 };

        SpecVerification {
            proposal_id: proposal_id.to_string(),
            passed,
            failed: failed.clone(),
            pass_rate,
            acceptable: pass_rate >= 0.8 && failed.is_empty(),
            summary: if pass_rate >= 0.8 && failed.is_empty() {
                "All scenarios verified. Refactoring is complete.".to_string()
            } else {
                format!("{} of {} scenarios failed. Fix issues before archiving.", failed.len(), total)
            },
        }
    }

    // === Pipeline Step 4: Archive ===

    /// Archive a completed proposal
    pub fn archive(&mut self, proposal_id: &str) -> Result<(), String> {
        if let Some(mut proposal) = self.proposals.remove(proposal_id) {
            proposal.status = SpecStatus::Archived;
            self.archive.push(proposal);
            Ok(())
        } else {
            Err(format!("Proposal {} not found", proposal_id))
        }
    }

    /// Save all specs to disk
    pub fn save_to_disk(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.storage_dir).map_err(|e| e.to_string())?;

        for (id, proposal) in &self.proposals {
            let path = self.storage_dir.join(format!("{}.json", id));
            let json = serde_json::to_string_pretty(proposal).map_err(|e| e.to_string())?;
            std::fs::write(path, json).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Load specs from disk
    pub fn load_from_disk(&mut self) -> Result<usize, String> {
        if !self.storage_dir.exists() { return Ok(0); }
        let mut count = 0;
        for entry in std::fs::read_dir(&self.storage_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.path().extension().map_or(false, |e| e == "json") {
                let json = std::fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
                if let Ok(proposal) = serde_json::from_str::<SpecProposal>(&json) {
                    self.proposals.insert(proposal.id.clone(), proposal);
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// Get all active proposals
    pub fn active_proposals(&self) -> Vec<&SpecProposal> {
        self.proposals.values().collect()
    }

    /// Get a specific proposal
    pub fn get_proposal(&self, id: &str) -> Option<&SpecProposal> {
        self.proposals.get(id)
    }

    // === Spec generation helpers ===

    /// Generate BDD scenarios from "from → to" descriptions
    fn generate_behavior_scenarios(&self, from: &str, to: &str) -> Vec<SpecScenario> {
        let mut scenarios = Vec::new();

        // Basic scenario: happy path
        scenarios.push(SpecScenario {
            name: "happy_path".to_string(),
            given: vec![format!("The system is in state: {}", from)],
            when: vec![format!("The refactoring to {} is applied", to)],
            then: vec![format!("All existing behavior is preserved"),
                       format!("New {} capability is functional", to)],
            estimated_complexity: ScenarioComplexity::Moderate,
        });

        // Edge case: backward compatibility
        scenarios.push(SpecScenario {
            name: "backward_compatible".to_string(),
            given: vec!["Existing callers are using the old interface".to_string()],
            when: vec!["Callers invoke the refactored code"],
            then: vec!["No breaking changes occur",
                       "Deprecation warnings are emitted where appropriate"],
            estimated_complexity: ScenarioComplexity::Simple,
        });

        // Edge case: error handling
        scenarios.push(SpecScenario {
            name: "error_handling".to_string(),
            given: vec![format!("The system is processing {}", from)],
            when: vec!["An unexpected error occurs during refactoring"],
            then: vec!["The system recovers gracefully",
                       "Rollback to previous state is possible"],
            estimated_complexity: ScenarioComplexity::Complex,
        });

        scenarios
    }

    /// Generate task breakdown for implementation
    fn generate_task_breakdown(&self, title: &str, files: &[String]) -> Vec<SpecTask> {
        let mut tasks = Vec::new();

        if !files.is_empty() {
            for (i, file) in files.iter().enumerate().take(5) {
                tasks.push(SpecTask {
                    id: format!("T{}", i + 1),
                    description: format!("Refactor: {}", file),
                    dependencies: if i > 0 { vec![format!("T{}", i)] } else { vec![] },
                    estimated_minutes: 30,
                    status: TaskStatus::Pending,
                    assigned_agent: None,
                });
            }
        }

        // Always add verification task
        tasks.push(SpecTask {
            id: format!("T{}", tasks.len() + 1),
            description: "Verify all scenarios pass".to_string(),
            dependencies: tasks.iter().map(|t| t.id.clone()).collect(),
            estimated_minutes: 15,
            status: TaskStatus::Pending,
            assigned_agent: None,
        });

        tasks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_and_verify_proposal() {
        let mut tracker = SpecTracker::new(PathBuf::from("/tmp/carpai_specs"));
        let proposal = tracker.create_proposal(
            "Migrate auth to JWT",
            "auth",
            "Session-based tokens",
            "JWT stateless tokens",
            vec!["src/auth.rs".to_string()],
        );

        assert_eq!(proposal.status, SpecStatus::Proposed);
        assert!(!proposal.scenarios.is_empty());
        assert!(!proposal.tasks.is_empty());

        // Verify
        let mut results = HashMap::new();
        results.insert("auth.happy_path".to_string(), true);
        results.insert("auth.backward_compatible".to_string(), true);
        results.insert("auth.error_handling".to_string(), true);

        let verification = tracker.verify(&proposal.id, &results);
        assert!(verification.acceptable);
        assert!((verification.pass_rate - 1.0).abs() < 0.01);
    }
}
