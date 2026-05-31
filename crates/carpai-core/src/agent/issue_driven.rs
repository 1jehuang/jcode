//! Issue-Driven Agent Trigger — Symphony-inspired autonomous task picking
//!
//! Converts issue trackers into a control plane for CarpAI agents.
//! Supports both cloud and air-gapped (intranet) deployments.
//!
//! ## Mode 1: Webhook (Cloud & Self-Hosted)
//! GitHub / GitLab / Gitea / Gitee / Linear / Jira / Bugzilla
//!   → HTTP webhook → CarpAI server → process issue
//!
//! ## Mode 2: File Polling (Fully Air-Gapped / Intranet)
//! ~/.carpai/issues/inbox/*.issue.md
//!   → CarpAI periodically scans → processes → moves to archive/
//! Zero network requirement. Works on classified/isolated networks.
//!
//! ## Architecture
//!
//! Issue Tracker (Webhook or File) → IssueParser → CarpAI SDD Pipeline → PR / Patch File
//!                                         ↓
//!                           SpecTracker::create_proposal()
//!                           RefactorEngine::execute()
//!                           SpecTracker::verify()
//!                           GitWorkflow::create_pr()

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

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
    GitLab,
    Gitea,
    Gitee,
    Linear,
    Jira,
    Bugzilla,
    /// Generic webhook (any custom system sending JSON)
    GenericWebhook,
    /// File-based polling (fully offline/air-gapped)
    FilePolling,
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
#[allow(dead_code)]
pub struct IssueDrivenOrchestrator {
    /// Tracked repositories
    repos: HashMap<String, RepoConfig>,
    /// Active issue processing
    active_issues: HashMap<String, String>, // issue_id → proposal_id
    /// File polling configuration (for air-gapped mode)
    polling: PollingConfig,
}

/// File-based polling configuration for air-gapped deployments
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PollingConfig {
    /// Whether file polling is enabled
    pub enabled: bool,
    /// Directory to watch for new issues
    pub inbox_dir: PathBuf,
    /// Directory for processed issues
    pub archive_dir: PathBuf,
    /// Polling interval
    pub interval: Duration,
    /// File extension for issue files
    pub issue_extension: String,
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
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            repos: HashMap::new(),
            active_issues: HashMap::new(),
            polling: PollingConfig {
                enabled: false,
                inbox_dir: home.join(".carpai").join("issues").join("inbox"),
                archive_dir: home.join(".carpai").join("issues").join("archive"),
                interval: Duration::from_secs(60),
                issue_extension: ".issue.md".to_string(),
            },
        }
    }

    /// Enable air-gapped file polling mode
    pub fn enable_polling(&mut self, inbox: PathBuf, archive: PathBuf) {
        self.polling = PollingConfig {
            enabled: true,
            inbox_dir: inbox,
            archive_dir: archive,
            interval: Duration::from_secs(60),
            issue_extension: ".issue.md".to_string(),
        };
    }

    /// Scan inbox directory for new issue files (air-gapped mode)
    pub fn poll_issues(&mut self) -> Vec<ParsedIssue> {
        if !self.polling.enabled {
            return Vec::new();
        }

        let _ = std::fs::create_dir_all(&self.polling.inbox_dir);
        let _ = std::fs::create_dir_all(&self.polling.archive_dir);

        let mut issues = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.polling.inbox_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().map_or(false, |e| e == "md")
                    && path.file_name().map_or(false, |n| n.to_string_lossy().contains("issue")) {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        let issue = self.parse_file_issue(&path, &content);
                        // Move to archive after processing
                        let archive_path = self.polling.archive_dir.join(
                            path.file_name().unwrap()
                        );
                        let _ = std::fs::rename(&path, &archive_path);
                        issues.push(issue);
                    }
                }
            }
        }
        issues
    }

    /// Parse a file-based issue (air-gapped format)
    fn parse_file_issue(&self, path: &PathBuf, content: &str) -> ParsedIssue {
        let title = content.lines().next().unwrap_or("Untitled")
            .trim_start_matches('#').trim().to_string();
        let body = content.lines().skip(1).collect::<Vec<_>>().join("\n");

        let labels: Vec<String> = content.lines()
            .filter(|l| l.trim().starts_with("labels:"))
            .flat_map(|l| l.replace("labels:", "").split(',').map(|s| s.trim().to_string()).collect::<Vec<_>>())
            .collect();

        ParsedIssue {
            id: path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            title,
            body,
            labels,
            assignee: None,
            tracker: IssueTracker::FilePolling,
            created_at: path.metadata().ok()
                .and_then(|m| m.modified().ok())
                .map(|t| format!("{:?}", t))
                .unwrap_or_default(),
        }
    }

    /// Generate a template issue file for air-gapped usage
    pub fn generate_template(&self) -> String {
        r#"# Refactor: [brief description]

## What
Describe what needs to change.

## Files
- src/auth.rs
- src/middleware.rs

## From → To (for migrations)
Rocket → Axum

labels: P1, refactor
assignee: auto
"#.to_string()
    }

    /// Register a repository for issue monitoring
    pub fn register_repo(&mut self, config: RepoConfig) {
        self.repos.insert(config.name.clone(), config);
    }

    /// Parse a raw issue (from any tracker) into structured intent
    pub fn parse_issue(&self, issue: &ParsedIssue) -> IssueIntent {
        let lower_title = issue.title.to_lowercase();
        let _lower_body = issue.body.to_lowercase();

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

    fn detect_migration(&self, title: &str, _body: &str) -> Option<(String, String)> {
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

    #[test]
    fn test_file_polling_mode() {
        let mut orch = IssueDrivenOrchestrator::new();
        let inbox = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();

        // Write an issue file
        let issue_path = inbox.path().join("001-refactor-auth.issue.md");
        std::fs::write(&issue_path,
            "# Refactor auth.rs from Rocket to Axum\n\n## Files\n- src/auth.rs\n\nlabels: P1, refactor\n"
        ).unwrap();

        orch.enable_polling(inbox.into_path(), archive.into_path());
        let issues = orch.poll_issues();

        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].tracker, IssueTracker::FilePolling);
        assert!(issues[0].title.contains("Refactor"));
    }

    #[test]
    fn test_template_generation() {
        let orch = IssueDrivenOrchestrator::new();
        let template = orch.generate_template();
        assert!(template.contains("Refactor:"));
        assert!(template.contains("Files"));
        assert!(template.contains("labels:"));
    }

    #[test]
    fn test_gitea_gitlab_bugzilla_parity() {
        let orch = IssueDrivenOrchestrator::new();
        for tracker in [IssueTracker::Gitea, IssueTracker::GitLab, IssueTracker::Bugzilla, IssueTracker::Gitee] {
            let issue = ParsedIssue {
                id: "1".into(), title: "Refactor auth from session to JWT".into(),
                body: "src/auth.rs".into(), labels: vec!["P1".into()],
                assignee: None, tracker: tracker.clone(), created_at: "".into(),
            };
            let intent = orch.parse_issue(&issue);
            assert!(intent.automatable, "Failed for {:?}", tracker);
            assert_eq!(intent.target, "auth");
        }
    }
}
