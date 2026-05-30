//! Reasoning Rules Engine — UI UX Pro Max inspired prompt attribute extraction
//!
//! Extracts structured attributes from natural language user prompts and
//! routes them to the appropriate CarpAI capabilities. This is the same
//! pattern UI UX Pro Max uses to map "pet shop landing page" → style/color/UX
//! rules, adapted for CarpAI's code analysis domain.
//!
//! ## Pattern
//!
//! User: "refactor auth.rs to use JWT instead of session tokens"
//!  → tags: {action: refactor, target: auth, tech: JWT, from: session}
//!  → routes to: refactoring engine + security profile

use std::collections::HashMap;

/// Extracted attributes from a user prompt
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PromptAttributes {
    /// Action: refactor, analyze, debug, review, migrate, generate, explain
    pub action: String,
    /// Target component: auth, payment, notification, database, api, ui
    pub domain: String,
    /// Source technology (for migration)
    pub source_tech: Option<String>,
    /// Target technology (for migration)
    pub target_tech: Option<String>,
    /// Programming language
    pub language: Option<String>,
    /// Framework (e.g., Rocket → Axum, Express → Fastify)
    pub framework: Option<String>,
    /// Quality concern: performance, security, readability, testability
    pub quality_focus: Option<String>,
    /// Complexity level: simple, moderate, complex, enterprise
    pub complexity: Option<String>,
    /// All raw tags extracted
    pub all_tags: Vec<String>,
}

/// Reasoning rule: maps extracted attributes to CarpAI capabilities
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReasoningRule {
    /// Rule name for logging
    pub name: String,
    /// Conditions that trigger this rule (attribute → value pattern)
    pub conditions: Vec<(String, String)>,
    /// CarpAI modules to activate
    pub activate: Vec<String>,
    /// Suggested agent role
    pub suggested_role: String,
    /// Priority (lower = higher priority, for conflict resolution)
    pub priority: u32,
}

/// Reasoning rules engine — extracts attributes + matches rules
pub struct ReasoningEngine {
    /// All registered rules
    pub rules: Vec<ReasoningRule>,
    /// Technology name → canonical identifier map
    pub tech_aliases: HashMap<String, String>,
    /// Framework name → canonical identifier map
    pub framework_aliases: HashMap<String, String>,
}

impl ReasoningEngine {
    /// Create engine with default rules for CarpAI's domain
    pub fn new() -> Self {
        let mut tech_aliases = HashMap::new();
        tech_aliases.insert("jwt".into(), "JWT".into());
        tech_aliases.insert("token".into(), "JWT".into());
        tech_aliases.insert("session".into(), "session".into());
        tech_aliases.insert("oauth".into(), "OAuth".into());
        tech_aliases.insert("database".into(), "database".into());
        tech_aliases.insert("redis".into(), "Redis".into());
        tech_aliases.insert("postgres".into(), "PostgreSQL".into());
        tech_aliases.insert("mysql".into(), "MySQL".into());

        let mut framework_aliases = HashMap::new();
        framework_aliases.insert("rocket".into(), "Rocket".into());
        framework_aliases.insert("axum".into(), "Axum".into());
        framework_aliases.insert("actix".into(), "Actix".into());
        framework_aliases.insert("express".into(), "Express".into());
        framework_aliases.insert("fastify".into(), "Fastify".into());
        framework_aliases.insert("django".into(), "Django".into());
        framework_aliases.insert("flask".into(), "Flask".into());

        let rules = vec![
            // Refactoring rules
            ReasoningRule {
                name: "refactor_auth".into(),
                conditions: vec![("action".into(), "refactor".into()), ("domain".into(), "auth".into())],
                activate: vec!["refactoring_engine".into(), "security_profile".into()],
                suggested_role: "Architect".into(), priority: 10,
            },
            ReasoningRule {
                name: "migrate_framework".into(),
                conditions: vec![("action".into(), "migrate".into())],
                activate: vec!["cross_file_repair".into(), "execution_flow".into(), "community_detect".into()],
                suggested_role: "Architect".into(), priority: 5,
            },
            // Analysis rules
            ReasoningRule {
                name: "architecture_review".into(),
                conditions: vec![("action".into(), "analyze".into()), ("complexity".into(), "enterprise".into())],
                activate: vec!["community_detect".into(), "execution_flow".into(), "design_verify".into()],
                suggested_role: "Architect".into(), priority: 8,
            },
            ReasoningRule {
                name: "security_audit".into(),
                conditions: vec![("quality_focus".into(), "security".into())],
                activate: vec!["security_scan".into(), "impact_analysis".into()],
                suggested_role: "Security".into(), priority: 15,
            },
            // Debug rules
            ReasoningRule {
                name: "perf_debug".into(),
                conditions: vec![("action".into(), "debug".into()), ("quality_focus".into(), "performance".into())],
                activate: vec!["execution_flow".into(), "complexity_analysis".into()],
                suggested_role: "Developer".into(), priority: 12,
            },
            // Default fallback
            ReasoningRule {
                name: "full_analysis".into(),
                conditions: vec![("action".into(), "analyze".into())],
                activate: vec!["symbol_search".into(), "call_graph".into(), "impact_analysis".into()],
                suggested_role: "Developer".into(), priority: 20,
            },
        ];

        Self { rules, tech_aliases, framework_aliases }
    }

    /// Extract structured attributes from a user prompt
    pub fn extract_attributes(&self, prompt: &str) -> PromptAttributes {
        let lower = prompt.to_lowercase();
        let mut attrs = PromptAttributes::default();

        // Action detection
        let actions = [
            ("refactor", "refactor"), ("migrate", "migrate"), ("rewrite", "migrate"),
            ("analyze", "analyze"), ("review", "review"), ("audit", "review"),
            ("debug", "debug"), ("fix", "debug"), ("repair", "debug"),
            ("generate", "generate"), ("create", "generate"), ("build", "generate"),
            ("explain", "explain"), ("document", "explain"),
        ];
        for (keyword, action) in &actions {
            if lower.contains(keyword) { attrs.action = action.to_string(); break; }
        }
        if attrs.action.is_empty() { attrs.action = "analyze".to_string(); }

        // Domain detection
        let domains = ["auth", "payment", "notification", "database", "api",
                       "ui", "cli", "cache", "storage", "logging"];
        for d in &domains {
            if lower.contains(d) { attrs.domain = d.to_string(); break; }
        }

        // Tech detection
        for (alias, canonical) in &self.tech_aliases {
            if lower.contains(alias) {
                if attrs.source_tech.is_none() { attrs.source_tech = Some(canonical.clone()); }
                else { attrs.target_tech = Some(canonical.clone()); break; }
            }
        }

        // Framework detection
        for (alias, canonical) in &self.framework_aliases {
            if lower.contains(alias) {
                attrs.framework = Some(canonical.clone());
                break;
            }
        }

        // Language detection
        let languages = ["rust", "typescript", "python", "go", "java", "cpp", "c#"];
        for l in &languages { if lower.contains(l) { attrs.language = Some(l.to_string()); break; } }

        // Quality focus
        let quality = ["performance", "security", "readability", "testability", "maintainability"];
        for q in &quality { if lower.contains(q) { attrs.quality_focus = Some(q.to_string()); break; } }

        // Complexity
        if lower.contains("enterprise") || lower.contains("distributed") {
            attrs.complexity = Some("enterprise".into());
        } else if lower.contains("complex") || lower.contains("multi") {
            attrs.complexity = Some("complex".into());
        }

        // Collect all tags
        attrs.all_tags = vec![
            attrs.action.clone(), attrs.domain.clone(),
        ];
        if let Some(ref t) = attrs.source_tech { attrs.all_tags.push(t.clone()); }
        if let Some(ref t) = attrs.target_tech { attrs.all_tags.push(t.clone()); }
        attrs.all_tags.retain(|t| !t.is_empty());

        attrs
    }

    /// Match extracted attributes against rules, return best match
    pub fn match_rules(&self, attrs: &PromptAttributes) -> Vec<&ReasoningRule> {
        let mut matched: Vec<&ReasoningRule> = self.rules.iter()
            .filter(|rule| {
                rule.conditions.iter().all(|(key, val)| {
                    match key.as_str() {
                        "action" => &attrs.action == val,
                        "domain" => &attrs.domain == val,
                        "quality_focus" => attrs.quality_focus.as_deref() == Some(val.as_str()),
                        "complexity" => attrs.complexity.as_deref() == Some(val.as_str()),
                        _ => false,
                    }
                })
            })
            .collect();

        matched.sort_by_key(|r| r.priority);
        matched
    }

    /// Full pipeline: extract → match → return activated capabilities
    pub fn reason(&self, prompt: &str) -> ReasoningResult {
        let attrs = self.extract_attributes(prompt);
        let rules = self.match_rules(&attrs);
        let capabilities: Vec<String> = rules.iter()
            .flat_map(|r| r.activate.iter().cloned())
            .collect();
        let role = rules.first().map(|r| r.suggested_role.clone()).unwrap_or_else(|| "Developer".to_string());

        ReasoningResult {
            attributes: attrs,
            matched_rules: rules.iter().map(|r| r.name.clone()).collect(),
            activated_capabilities: capabilities,
            suggested_role: role,
        }
    }
}

/// Final output of the reasoning engine
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReasoningResult {
    pub attributes: PromptAttributes,
    pub matched_rules: Vec<String>,
    pub activated_capabilities: Vec<String>,
    pub suggested_role: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_refactor_auth() {
        let engine = ReasoningEngine::new();
        let attrs = engine.extract_attributes("refactor auth.rs to use JWT instead of session tokens");
        assert_eq!(attrs.action, "refactor");
        assert_eq!(attrs.domain, "auth");
        assert!(attrs.source_tech.unwrap().contains("JWT"));
    }

    #[test]
    fn test_migrate_framework() {
        let engine = ReasoningEngine::new();
        let attrs = engine.extract_attributes("migrate from Rocket to Axum in Rust");
        assert_eq!(attrs.action, "migrate");
        assert!(attrs.framework.unwrap().contains("Rocket"));
    }

    #[test]
    fn test_full_pipeline() {
        let engine = ReasoningEngine::new();
        let result = engine.reason("analyze the enterprise architecture for security issues");
        assert!(!result.matched_rules.is_empty());
        assert_eq!(result.attributes.action, "analyze");
    }
}
