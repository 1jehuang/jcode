//! Issue-Driven Agent Trigger — Symphony-inspired autonomous task picking
//!
//! Converts issue trackers (GitHub Issues, Linear, Jira) into a control plane
//! for CarpAI agents. When an issue is filed, CarpAI automatically:
//! 1. Analyzes the issue → extracts intent + scope
//! 2. Generates a spec proposal (via SpecTracker)
//! 3. Executes the refactoring (via RefactorEngine)
//! 4. Creates a PR with verification results
//!
//! ## Architecture
//!
//! Issue Tracker Webhook → IssueParser → CarpAI SDD Pipeline → PR Delivery
//!                                  ↓
//!                    SpecTracker::create_proposal()
//!                    RefactorEngine::execute()
//!                    SpecTracker::verify()
//!                    GitWorkflow::create_pr()

use std::collections::HashMap;

/// A parsed issue from any tracker (GitHub/Linear/Jira)
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedIssue {
    pub id: String,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub tracker: IssueTracker,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum IssueTracker {
    GitHub,
    Linear,
    Jira,
    Custom(String),
}

/// Extracted action from an issue
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IssueIntent {
    /// refactor | fix | add | analyze | migrate
    pub action: String,
    /// Target component (auth.rs, payment, etc.)
    pub target: String,
    /// Source → destination (for migrations)
    pub migration: Option<(String, String)>,
    /// Affected files detected from issue body
    pub affected_files: Vec<String>,
    /// Priority: critical, high, medium, low
    pub priority: String,
    /// Whether CarpAI can handle this autonomously
    pub automatable: bool,
}

/// Issue-driven agent orchestrator
pub struct IssueDrivenOrchestrator {
    /// Tracked repositories
    repos: HashMap<String, RepoConfig>,
    /// Active issue processing
    active_issues: HashMap<String, String>, // issue_id → proposal_id
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RepoConfig {
    pub name: String,
    pub tracker: IssueTracker,
    pub webhook_secret: Option<String>,
    pub auto_assign: bool,
    pub auto_pr: bool,
    pub labels_to_act_on: Vec<String>,
    pub labels_to_ignore: Vec<String>,
}

impl IssueDrivenOrchestrator {
    pub fn new() -> Self {
        Self {
            repos: HashMap::new(),
            active_issues: HashMap::new(),
        }
    }

    /// Register a repository for issue monitoring
    pub fn register_repo(&mut self, config: RepoConfig) {
        self.repos.insert(config.name.clone(), config);
    }

    /// Parse a raw issue (from any tracker) into structured intent
    pub fn parse_issue(&self, issue: &ParsedIssue) -> IssueIntent {
        let lower_title = issue.title.to_lowercase();
        let lower_body = issue.body.to_lowercase();

        // Detect action
        let action = if lower_title.contains("refactor") || lower_title.contains("migrate") {
            "refactor"
        } else if lower_title.contains("fix") || lower_title.contains("bug") {
            "fix"
        } else if lower_title.contains("add") || lower_title.contains("implement") {
            "add"
        } else if lower_title.contains("analyze") || lower_title.contains("audit") {
            "analyze"
        } else if lower_title.contains("migrate") || lower_title.contains("upgrade") {
            "migrate"
        } else {
            "unknown"
        };

        // Detect target
        let target = self.extract_target(&issue.title, &issue.body);

        // Detect migration pair
        let migration = self.detect_migration(&issue.title, &issue.body);

        // Extract affected files from body
        let affected = self.extract_files(&issue.body);

        // Priority from labels
        let priority = if issue.labels.iter().any(|l| l.contains("critical") || l.contains("P0")) {
            "critical"
        } else if issue.labels.iter().any(|l| l.contains("high") || l.contains("P1")) {
            "high"
        } else {
            "medium"
        };

        // CarpAI can automate: refactor, migrate, analyze, fix (not add)
        let automatable = action != "unknown" && action != "add";

        IssueIntent {
            action: action.to_string(),
            target,
            migration,
            affected_files: affected,
            priority: priority.to_string(),
            automatable,
        }
    }

    /// Check if CarpAI should act on this issue
    pub fn should_act(&self, issue: &ParsedIssue) -> bool {
        let repo = match self.repos.values().find(|r| {
            issue.tracker == r.tracker
        }) {
            Some(r) => r,
            None => return false,
        };

        if !repo.auto_assign { return false; }

        // Check labels
        if !repo.labels_to_act_on.is_empty() {
            let has_action_label = issue.labels.iter()
                .any(|l| repo.labels_to_act_on.contains(l));
            if !has_action_label { return false; }
        }

        if issue.labels.iter().any(|l| repo.labels_to_ignore.contains(l)) {
            return false;
        }

        let intent = self.parse_issue(issue);
        intent.automatable
    }

    // === Helpers ===

    fn extract_target(&self, title: &str, body: &str) -> String {
        for keyword in &["auth", "payment", "notification", "database", "api",
                          "ui", "cli", "config", "logging", "cache"] {
            if title.to_lowercase().contains(keyword) || body.to_lowercase().contains(keyword) {
                return keyword.to_string();
            }
        }
        "unknown".to_string()
    }

    fn detect_migration(&self, title: &str, body: &str) -> Option<(String, String)> {
        let pairs = [
            ("rocket", "axum"), ("express", "fastify"), ("django", "fastapi"),
            ("flask", "fastapi"), ("session", "jwt"), ("rest", "grpc"),
            ("sqlite", "postgres"), ("redis", "valkey"),
        ];
        for (from, to) in &pairs {
            if title.to_lowercase().contains(from) && title.to_lowercase().contains(to) {
                return Some((from.to_string(), to.to_string()));
            }
        }
        None
    }

    fn extract_files(&self, body: &str) -> Vec<String> {
        body.lines()
            .filter(|l| l.contains(".rs") || l.contains(".ts") || l.contains(".py")
                     || l.contains(".go") || l.contains(".java"))
            .filter_map(|l| {
                let start = l.find(|c: char| c.is_alphanumeric() && c != ' ')?;
                let end = l[start..].find(|c: char| c == ' ' || c == ',' || c == ')').unwrap_or(l.len() - start);
                Some(l[start..start+end.min(80)].trim().to_string())
            })
            .take(10)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_refactor_issue() {
        let orch = IssueDrivenOrchestrator::new();
        let issue = ParsedIssue {
            id: "1".into(), title: "Refactor auth.rs from Rocket to Axum".into(),
            body: "Need to migrate src/auth.rs and src/middleware.rs to Axum".into(),
            labels: vec!["P1".into()], assignee: None, tracker: IssueTracker::GitHub,
            created_at: "2026-05-01".into(),
        };
        let intent = orch.parse_issue(&issue);
        assert_eq!(intent.action, "refactor");
        assert_eq!(intent.target, "auth");
        assert!(intent.automatable);
    }

    #[test]
    fn test_should_act_with_labels() {
        let mut orch = IssueDrivenOrchestrator::new();
        orch.register_repo(RepoConfig {
            name: "test".into(), tracker: IssueTracker::GitHub,
            webhook_secret: None, auto_assign: true, auto_pr: true,
            labels_to_act_on: vec!["P0".into(), "P1".into()],
            labels_to_ignore: vec!["wontfix".into()],
        });
        let issue = ParsedIssue {
            id: "1".into(), title: "Refactor auth".into(), body: "".into(),
            labels: vec!["P1".into()], assignee: None, tracker: IssueTracker::GitHub,
            created_at: "".into(),
        };
        assert!(orch.should_act(&issue));
    }
}
