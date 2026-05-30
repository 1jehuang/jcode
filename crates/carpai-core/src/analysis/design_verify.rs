//! Design Verification — CodeGraph inspired doc↔code cross-validation
//!
//! Indexes design documents (Markdown, ADR) and cross-verifies them
//! against the actual code structure. Detects:
//! - Architecture drift: documented but not implemented
//! - Document staleness: implemented but not documented
//! - Broken contracts: API changes not reflected in docs
//!
//! ## CodeGraph's insight
//!
//! "The gap between documentation and implementation is where most
//! production incidents originate. Closing it automatically is a
//! 10x productivity multiplier for code review."

use std::collections::{HashMap, HashSet};

/// A design document entry extracted from markdown
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DesignEntry {
    /// Source document path
    pub doc_path: String,
    /// Module/component name referenced
    pub component: String,
    /// Expected symbols listed in the document
    pub symbols: Vec<String>,
    /// Expected API endpoints listed
    pub endpoints: Vec<String>,
    /// Architecture patterns referenced
    pub patterns: Vec<String>,
    /// Constraints mentioned
    pub constraints: Vec<String>,
}

/// Result of cross-verifying one design entry against code
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VerificationResult {
    pub component: String,
    pub status: VerificationStatus,
    /// Symbols in doc but NOT found in code (architectural drift)
    pub missing_symbols: Vec<String>,
    /// Symbols in code but NOT in doc (stale documentation)
    pub undocumented_symbols: Vec<String>,
    /// Endpoints in doc but NOT found in route map
    pub missing_endpoints: Vec<String>,
    /// Constraints violated by current code
    pub violated_constraints: Vec<String>,
    /// Confidence of verification (0.0-1.0)
    pub confidence: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum VerificationStatus {
    FullyMatch,
    PartialDrift,
    SignificantDrift,
    MissingImplementation,
}

/// Design verification engine
pub struct DesignVerifier {
    /// Documented components → expected symbols
    designs: Vec<DesignEntry>,
}

impl DesignVerifier {
    pub fn new() -> Self {
        Self { designs: Vec::new() }
    }

    /// Index a markdown design document, extracting component references
    pub fn index_document(&mut self, path: &str, content: &str) {
        let mut entry = DesignEntry {
            doc_path: path.to_string(),
            component: String::new(),
            symbols: Vec::new(),
            endpoints: Vec::new(),
            patterns: Vec::new(),
            constraints: Vec::new(),
        };

        let mut in_code_block = false;

        for line in content.lines() {
            let trimmed = line.trim();

            // Track code blocks
            if trimmed.starts_with("```") {
                in_code_block = !in_code_block;
                continue;
            }

            // Extract component from heading
            if trimmed.starts_with("#") {
                let component = trimmed.trim_start_matches('#').trim();
                if !component.is_empty() && !component.contains("Introduction")
                    && !component.contains("Overview") {
                    if entry.component.is_empty() {
                        entry.component = component.to_string();
                    }
                }
            }

            // Extract symbol references from inline code `SymbolName`
            for cap in extract_backtick_refs(line) {
                if is_symbol_like(&cap) {
                    entry.symbols.push(cap);
                }
            }

            // Extract API endpoints
            if let Some(endpoint) = extract_endpoint(trimmed) {
                entry.endpoints.push(endpoint);
            }

            // Extract patterns
            if let Some(pattern) = extract_pattern(trimmed) {
                entry.patterns.push(pattern);
            }

            // Extract constraints
            if let Some(constraint) = extract_constraint(trimmed) {
                entry.constraints.push(constraint);
            }
        }

        if !entry.component.is_empty() || !entry.symbols.is_empty() {
            self.designs.push(entry);
        }
    }

    /// Cross-verify all indexed designs against actual code symbols
    ///
    /// code_symbols: set of all symbols found in the actual codebase
    /// route_map: map of endpoint → handler function
    pub fn verify(
        &self,
        code_symbols: &HashSet<String>,
        route_map: &HashMap<String, String>,
    ) -> Vec<VerificationResult> {
        let mut results = Vec::new();

        for design in &self.designs {
            let mut missing_syms = Vec::new();
            let mut missing_eps = Vec::new();
            let mut violations = Vec::new();
            let mut matched = 0;

            // Check documented symbols exist in code
            for sym in &design.symbols {
                if code_symbols.contains(sym) {
                    matched += 1;
                } else {
                    // Try fuzzy match (case-insensitive, prefix)
                    let found = code_symbols.iter()
                        .any(|cs| cs.to_lowercase().contains(&sym.to_lowercase()));
                    if found {
                        matched += 1;
                    } else {
                        missing_syms.push(sym.clone());
                    }
                }
            }

            // Check documented endpoints exist in route map
            for ep in &design.endpoints {
                if route_map.contains_key(ep) {
                    matched += 1;
                } else {
                    missing_eps.push(ep.clone());
                }
            }

            // Check constraints
            for constraint in &design.constraints {
                if is_constraint_violated(constraint, code_symbols) {
                    violations.push(constraint.clone());
                }
            }

            let total = design.symbols.len() + design.endpoints.len();
            let confidence = if total > 0 { matched as f64 / total as f64 } else { 1.0 };

            let status = if missing_syms.is_empty() && missing_eps.is_empty() {
                VerificationStatus::FullyMatch
            } else if confidence > 0.7 {
                VerificationStatus::PartialDrift
            } else if confidence > 0.3 {
                VerificationStatus::SignificantDrift
            } else {
                VerificationStatus::MissingImplementation
            };

            results.push(VerificationResult {
                component: design.component.clone(),
                status,
                missing_symbols: missing_syms,
                undocumented_symbols: Vec::new(), // populated by caller
                missing_endpoints: missing_eps,
                violated_constraints: violations,
                confidence,
            });
        }

        results
    }

    /// Get all documented symbols across all sources
    pub fn documented_symbols(&self) -> HashSet<String> {
        self.designs.iter()
            .flat_map(|d| d.symbols.iter().cloned())
            .collect()
    }

    /// Number of indexed design documents
    pub fn doc_count(&self) -> usize {
        self.designs.len()
    }
}

// === Helpers ===

fn extract_backtick_refs(line: &str) -> Vec<String> {
    let mut refs = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i + 1;
            if let Some(end) = line[start..].find('`') {
                let code = &line[start..start + end];
                if code.len() > 2 && code.len() < 80 {
                    refs.push(code.to_string());
                }
                i = start + end + 1;
                continue;
            }
        }
        i += 1;
    }
    refs
}

fn is_symbol_like(s: &str) -> bool {
    s.chars().any(|c| c.is_uppercase())    // PascalCase
        && !s.contains(' ')                 // single identifier
        && !s.starts_with("http")           // not a URL
        && s.len() > 2
}

fn extract_endpoint(line: &str) -> Option<String> {
    let lower = line.to_lowercase();
    if lower.contains("get ") || lower.contains("post ") || lower.contains("put ")
        || lower.contains("delete ") || lower.contains("patch ") {
        if let Some(path_start) = line.find('/') {
            let path: String = line[path_start..]
                .chars()
                .take_while(|c| !c.is_whitespace())
                .collect();
            if path.len() > 2 {
                return Some(path);
            }
        }
    }
    None
}

fn extract_pattern(line: &str) -> Option<String> {
    let lower = line.to_lowercase();
    for pattern in &["mvc", "repository", "factory", "observer", "strategy",
                      "singleton", "builder", "adapter", "decorator", "proxy",
                      "cqrs", "event sourcing", "microservice", "layered"] {
        if lower.contains(pattern) && line.len() < 200 {
            return Some(pattern.to_string());
        }
    }
    None
}

fn extract_constraint(line: &str) -> Option<String> {
    let lower = line.to_lowercase();
    if lower.contains("must") || lower.contains("should") || lower.contains("shall")
        || lower.contains("cannot") || lower.contains("must not") {
        if line.len() < 300 {
            return Some(line.trim().to_string());
        }
    }
    None
}

fn is_constraint_violated(constraint: &str, code_symbols: &HashSet<String>) -> bool {
    // Simple heuristic: if constraint mentions a symbol that doesn't exist
    let lower = constraint.to_lowercase();
    for sym in code_symbols {
        if lower.contains(&sym.to_lowercase()) {
            return false; // symbol exists, constraint is met
        }
    }
    // If constraint mentions "must" and we can't verify, mark as potential violation
    lower.contains("must") || lower.contains("shall")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_index_markdown_doc() {
        let mut verifier = DesignVerifier::new();
        let doc = r#"
# UserService
The `UserService` handles authentication via `create_user` and `delete_user`.
API: POST /api/users
Pattern: Repository
Constraint: Must validate JWT tokens before user operations.
"#;
        verifier.index_document("architecture.md", doc);
        assert_eq!(verifier.doc_count(), 1);
    }

    #[test]
    fn test_verify_full_match() {
        let mut verifier = DesignVerifier::new();
        verifier.index_document("design.md",
            "# Auth\n`LoginHandler` handles `POST /auth/login`. Pattern: MVC");

        let mut code_syms = HashSet::new();
        code_syms.insert("LoginHandler".to_string());
        let mut routes = HashMap::new();
        routes.insert("/auth/login".to_string(), "LoginHandler".to_string());

        let results = verifier.verify(&code_syms, &routes);
        assert_eq!(results[0].status, VerificationStatus::FullyMatch);
    }

    #[test]
    fn test_detect_drift() {
        let mut verifier = DesignVerifier::new();
        verifier.index_document("design.md",
            "# Payment\n`StripeGateway` handles `POST /pay`");

        let code_syms: HashSet<String> = HashSet::new(); // empty — nothing implemented
        let routes: HashMap<String, String> = HashMap::new();

        let results = verifier.verify(&code_syms, &routes);
        assert_eq!(results[0].status, VerificationStatus::MissingImplementation);
    }
}
