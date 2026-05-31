//! Tool Profile System — CodeGraph inspired multi-agent role-based gating
//!
//! Different agent roles need different tool subsets:
//! - Architect: dependency graph, community detection, execution flow
//! - Developer: symbolic search, callers/callees, context building
//! - Reviewer: PR context, impact analysis, design verification
//! - Security: vulnerability patterns, auth coverage, data flow
//!
//! CodeGraph's `--profile core|graph|memory|security` pattern enables
//! one server to serve multiple agent roles without overwhelming any
//! single agent with irrelevant tools.

use std::collections::HashSet;

/// Agent role determines which tools are available
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum AgentRole {
    Architect,
    Developer,
    Reviewer,
    Security,
    Operations,
    Full,
}

/// Tool category for profile filtering
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ToolCategory {
    SymbolSearch,
    CallGraph,
    ImpactAnalysis,
    ComplexityAnalysis,
    CommunityDetection,
    ExecutionFlow,
    DependencyGraph,
    DesignVerify,
    PrContext,
    SecurityScan,
    MemoryManagement,
    Documentation,
    IndexRebuild,
    HotReload,
}

/// Tool metadata for profile registration
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolMeta {
    pub name: String,
    pub description: String,
    pub category: ToolCategory,
    pub is_expensive: bool,    // requires heavy compute
    pub is_destructive: bool,  // modifies state
    pub min_token_budget: usize,
}

/// Profile-based tool gate — controls which tools each agent role can access
#[allow(dead_code)]
pub struct ToolProfile {
    name: String,
    roles: HashSet<AgentRole>,
    categories: HashSet<ToolCategory>,
    tools: Vec<ToolMeta>,
}

/// Profile registry — manages tool accessibility per agent role
pub struct ToolProfileRegistry {
    profiles: Vec<ToolProfile>,
}

impl ToolProfileRegistry {
    /// Create a new registry with sensible defaults for all agent roles
    pub fn new() -> Self {
        let mut registry = Self { profiles: Vec::new() };

        // === Core Profile (everyone gets these) ===
        registry.add_profile(ToolProfile {
            name: "core".to_string(),
            roles: AgentRole::all_set(),
            categories: HashSet::from([
                ToolCategory::SymbolSearch,
            ]),
            tools: vec![
                ToolMeta { name: "symbol_search".into(), description: "Search symbols by name/pattern".into(), category: ToolCategory::SymbolSearch, is_expensive: false, is_destructive: false, min_token_budget: 0 },
                ToolMeta { name: "get_callers".into(), description: "Who calls this symbol?".into(), category: ToolCategory::CallGraph, is_expensive: false, is_destructive: false, min_token_budget: 0 },
                ToolMeta { name: "get_callees".into(), description: "What does this symbol call?".into(), category: ToolCategory::CallGraph, is_expensive: false, is_destructive: false, min_token_budget: 0 },
            ],
        });

        // === Architect Profile ===
        registry.add_profile(ToolProfile {
            name: "architect".to_string(),
            roles: HashSet::from([AgentRole::Architect, AgentRole::Full]),
            categories: HashSet::from([
                ToolCategory::DependencyGraph,
                ToolCategory::CommunityDetection,
                ToolCategory::ExecutionFlow,
                ToolCategory::ComplexityAnalysis,
                ToolCategory::DesignVerify,
            ]),
            tools: vec![
                ToolMeta { name: "get_dependency_graph".into(), description: "File/module import relationships with depth control".into(), category: ToolCategory::DependencyGraph, is_expensive: false, is_destructive: false, min_token_budget: 2000 },
                ToolMeta { name: "detect_communities".into(), description: "Cluster symbols into functional modules via community detection".into(), category: ToolCategory::CommunityDetection, is_expensive: true, is_destructive: false, min_token_budget: 5000 },
                ToolMeta { name: "trace_execution_flow".into(), description: "Trace full call chains from entry points".into(), category: ToolCategory::ExecutionFlow, is_expensive: true, is_destructive: false, min_token_budget: 3000 },
                ToolMeta { name: "analyze_complexity".into(), description: "Cyclomatic complexity with branch/loop analysis".into(), category: ToolCategory::ComplexityAnalysis, is_expensive: false, is_destructive: false, min_token_budget: 1000 },
                ToolMeta { name: "verify_design".into(), description: "Cross-validate design docs against actual code structure".into(), category: ToolCategory::DesignVerify, is_expensive: true, is_destructive: false, min_token_budget: 4000 },
                ToolMeta { name: "find_circular_deps".into(), description: "Detect cross-file circular imports/dependencies".into(), category: ToolCategory::DependencyGraph, is_expensive: false, is_destructive: false, min_token_budget: 1000 },
                ToolMeta { name: "find_hot_paths".into(), description: "Most-called functions ranked by call count".into(), category: ToolCategory::ComplexityAnalysis, is_expensive: false, is_destructive: false, min_token_budget: 500 },
            ],
        });

        // === Developer Profile ===
        registry.add_profile(ToolProfile {
            name: "developer".to_string(),
            roles: HashSet::from([AgentRole::Developer, AgentRole::Full]),
            categories: HashSet::from([
                ToolCategory::SymbolSearch,
                ToolCategory::CallGraph,
                ToolCategory::ImpactAnalysis,
                ToolCategory::Documentation,
            ]),
            tools: vec![
                ToolMeta { name: "analyze_impact".into(), description: "Predict blast radius of modifying/deleting a symbol".into(), category: ToolCategory::ImpactAnalysis, is_expensive: false, is_destructive: false, min_token_budget: 2000 },
                ToolMeta { name: "find_related_tests".into(), description: "Find test functions for a given symbol".into(), category: ToolCategory::SymbolSearch, is_expensive: false, is_destructive: false, min_token_budget: 500 },
                ToolMeta { name: "find_entry_points".into(), description: "Detect main/CLI/HTTP handler entry points".into(), category: ToolCategory::SymbolSearch, is_expensive: false, is_destructive: false, min_token_budget: 1000 },
                ToolMeta { name: "find_dead_imports".into(), description: "Detect unused import modules across codebase".into(), category: ToolCategory::SymbolSearch, is_expensive: false, is_destructive: false, min_token_budget: 1000 },
            ],
        });

        // === Reviewer Profile ===
        registry.add_profile(ToolProfile {
            name: "reviewer".to_string(),
            roles: HashSet::from([AgentRole::Reviewer, AgentRole::Full]),
            categories: HashSet::from([
                ToolCategory::PrContext,
                ToolCategory::ImpactAnalysis,
                ToolCategory::DesignVerify,
                ToolCategory::Documentation,
            ]),
            tools: vec![
                ToolMeta { name: "pr_context".into(), description: "One-tool PR review: impact scope, test gaps, stale docs, reviewer suggestions".into(), category: ToolCategory::PrContext, is_expensive: true, is_destructive: false, min_token_budget: 5000 },
                ToolMeta { name: "generate_architecture_doc".into(), description: "Generate Markdown architecture documentation from graph".into(), category: ToolCategory::Documentation, is_expensive: true, is_destructive: false, min_token_budget: 8000 },
            ],
        });

        // === Security Profile ===
        registry.add_profile(ToolProfile {
            name: "security".to_string(),
            roles: HashSet::from([AgentRole::Security, AgentRole::Full]),
            categories: HashSet::from([
                ToolCategory::SecurityScan,
                ToolCategory::ImpactAnalysis,
            ]),
            tools: vec![
                ToolMeta { name: "scan_security".into(), description: "40+ dangerous function patterns, taint tracking, auth coverage".into(), category: ToolCategory::SecurityScan, is_expensive: true, is_destructive: false, min_token_budget: 8000 },
                ToolMeta { name: "security_trace_data_flow".into(), description: "Trace sensitive data through function call chains".into(), category: ToolCategory::SecurityScan, is_expensive: true, is_destructive: false, min_token_budget: 5000 },
            ],
        });

        registry
    }

    fn add_profile(&mut self, profile: ToolProfile) {
        self.profiles.push(profile);
    }

    /// Get tools available for a given agent role
    pub fn tools_for_role(&self, role: AgentRole) -> Vec<&ToolMeta> {
        self.profiles.iter()
            .filter(|p| p.roles.contains(&role))
            .flat_map(|p| p.tools.iter())
            .collect()
    }

    /// Filter tools by token budget (exclude tools that need more tokens than available)
    pub fn tools_within_budget(&self, role: AgentRole, token_budget: usize) -> Vec<&ToolMeta> {
        self.tools_for_role(role)
            .into_iter()
            .filter(|t| t.min_token_budget <= token_budget)
            .collect()
    }

    /// Get profile summary for agent initialization display
    pub fn profile_summary(&self, role: AgentRole) -> ProfileSummary {
        let tools = self.tools_for_role(role);
        ProfileSummary {
            role: format!("{:?}", role),
            tool_count: tools.len(),
            categories: tools.iter()
                .map(|t| format!("{:?}", t.category))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect(),
            max_token_needed: tools.iter()
                .map(|t| t.min_token_budget)
                .max()
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProfileSummary {
    pub role: String,
    pub tool_count: usize,
    pub categories: Vec<String>,
    pub max_token_needed: usize,
}

impl AgentRole {
    fn all_set() -> HashSet<AgentRole> {
        HashSet::from([
            AgentRole::Architect, AgentRole::Developer,
            AgentRole::Reviewer, AgentRole::Security,
            AgentRole::Operations, AgentRole::Full,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_architect_gets_7_tools() {
        let registry = ToolProfileRegistry::new();
        let tools = registry.tools_for_role(AgentRole::Architect);
        assert!(tools.len() >= 7, "Architect should have at least 7 tools (core + architect)");
    }

    #[test]
    fn test_developer_gets_fewer_than_architect() {
        let registry = ToolProfileRegistry::new();
        let arch = registry.tools_for_role(AgentRole::Architect).len();
        let dev = registry.tools_for_role(AgentRole::Developer).len();
        assert!(arch >= dev, "Architect should have >= developer tools");
    }

    #[test]
    fn test_budget_filtering() {
        let registry = ToolProfileRegistry::new();
        let all = registry.tools_for_role(AgentRole::Architect).len();
        let filtered = registry.tools_within_budget(AgentRole::Architect, 2000).len();
        assert!(filtered <= all, "Budget filter should reduce tool count");
    }
}
