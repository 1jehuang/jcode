//! Execution Flow Tracer — GitNexus inspired call chain analysis
//!
//! Traces execution paths from program entry points through call chains,
//! building a directed graph of control flow. Essential for:
//! - Architecture review: "what happens when user clicks X?"
//! - Legacy system exploration: "how does this 5000-line main.f flow?"
//! - Business flow understanding: "which services does this API touch?"
//!
//! ## Algorithm
//!
//! 1. Identify entry points (main, app.ts, controller methods, CLI args)
//! 2. For each entry, BFS along call graph edges
//! 3. Tag nodes with depth, call frequency, and execution context
//! 4. Output: directed flow graph with annotated business logic paths

use std::collections::{HashMap, HashSet, VecDeque};

/// A single node in the execution flow graph
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FlowNode {
    /// Symbol name (e.g., "main", "UserService::create", "handle_request")
    pub symbol: String,
    /// File path
    pub file: String,
    /// Line number
    pub line: usize,
    /// Depth from entry point (0 = entry)
    pub depth: usize,
    /// Estimated call frequency (1 = always called, <1 = conditional)
    pub call_probability: f64,
    /// Symbol kind (function, method, constructor, lambda)
    pub kind: String,
    /// Business context tags (e.g., ["auth", "payment", "notification"])
    pub tags: Vec<String>,
}

/// An edge in the execution flow graph
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FlowEdge {
    pub from: String,      // caller symbol
    pub to: String,        // callee symbol
    pub file: String,      // file where the call happens
    pub line: usize,       // line of the call
    pub is_conditional: bool, // inside if/match/etc.
    pub is_async: bool,    // async/.await
}

/// Complete execution flow analysis result
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExecutionFlowGraph {
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    pub entry_points: Vec<String>,
    /// Business flow paths identified (e.g., "login_flow", "checkout_flow")
    pub business_flows: Vec<BusinessFlow>,
}

/// A named business flow — a specific end-to-end execution path
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BusinessFlow {
    pub name: String,
    pub description: String,
    pub node_sequence: Vec<String>,
    pub estimated_latency_ms: u64,
}

/// Execution flow analyzer with language-aware entry point detection
pub struct ExecutionFlowTracer {
    /// Language-specific entry point patterns
    entry_patterns: HashMap<String, Vec<String>>,
}

impl ExecutionFlowTracer {
    pub fn new() -> Self {
        let mut entry_patterns = HashMap::new();

        entry_patterns.insert("rust".to_string(), vec![
            "fn main()".to_string(),
            "#[tokio::main]".to_string(),
            "#[actix_rt::main]".to_string(),
            "pub fn serve".to_string(),
            "pub async fn run".to_string(),
        ]);

        entry_patterns.insert("typescript".to_string(), vec![
            "app.listen".to_string(),
            "express()".to_string(),
            "fastify()".to_string(),
            "@Post(".to_string(),
            "@Get(".to_string(),
        ]);

        entry_patterns.insert("python".to_string(), vec![
            "if __name__ == \"__main__\"".to_string(),
            "app.run".to_string(),
            "@app.route".to_string(),
            "@router.post".to_string(),
        ]);

        entry_patterns.insert("go".to_string(), vec![
            "func main()".to_string(),
            "func (s *Server) Run".to_string(),
            "http.HandleFunc".to_string(),
        ]);

        entry_patterns.insert("java".to_string(), vec![
            "public static void main".to_string(),
            "@PostMapping".to_string(),
            "@GetMapping".to_string(),
            "@RestController".to_string(),
        ]);

        Self { entry_patterns }
    }

    /// Detect entry points in source code by matching language-specific patterns
    pub fn detect_entries(&self, language: &str, file: &str, source: &str) -> Vec<FlowNode> {
        let patterns = match self.entry_patterns.get(language) {
            Some(p) => p,
            None => return Vec::new(),
        };

        let mut entries = Vec::new();
        for (line_no, line) in source.lines().enumerate() {
            for pattern in patterns {
                if line.contains(pattern.as_str()) {
                    let symbol = Self::extract_symbol_name(line, pattern);
                    entries.push(FlowNode {
                        symbol,
                        file: file.to_string(),
                        line: line_no + 1,
                        depth: 0,
                        call_probability: 1.0,
                        kind: "entry_point".to_string(),
                        tags: Vec::new(),
                    });
                    break; // one entry per line
                }
            }
        }
        entries
    }

    /// Trace execution flow from entry points through a call graph.
    ///
    /// call_graph: symbol → list of (callee, file, line, is_conditional)
    pub fn trace_flows(
        &self,
        entries: &[FlowNode],
        call_graph: &HashMap<String, Vec<(String, String, usize, bool, bool)>>,
        max_depth: usize,
    ) -> ExecutionFlowGraph {
        let mut nodes = entries.to_vec();
        let mut edges = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();

        for entry in entries {
            visited.insert(entry.symbol.clone());
            queue.push_back(entry.symbol.clone());
        }

        let mut _depth = 0;
        while let Some(current) = queue.pop_front() {
            if let Some(callees) = call_graph.get(&current) {
                for (callee, file, line, is_cond, is_async) in callees {
                    edges.push(FlowEdge {
                        from: current.clone(),
                        to: callee.clone(),
                        file: file.clone(),
                        line: *line,
                        is_conditional: *is_cond,
                        is_async: *is_async,
                    });

                    if visited.insert(callee.clone()) {
                        let current_node = nodes.iter().find(|n| n.symbol == current);
                        let parent_depth = current_node.map(|n| n.depth).unwrap_or(0);
                        if parent_depth < max_depth {
                            nodes.push(FlowNode {
                                symbol: callee.clone(),
                                file: file.clone(),
                                line: *line,
                                depth: parent_depth + 1,
                                call_probability: if *is_cond { 0.5 } else { 1.0 },
                                kind: "callee".to_string(),
                                tags: Self::classify_tags(callee),
                            });
                            queue.push_back(callee.clone());
                        }
                    }
                }
            }
            _depth += 1;
        }

        let business_flows = self.identify_business_flows(&nodes, &edges);

        ExecutionFlowGraph {
            nodes,
            edges,
            entry_points: entries.iter().map(|e| e.symbol.clone()).collect(),
            business_flows,
        }
    }

    /// Identify business flows by clustering related execution paths.
    ///
    /// Uses naming conventions and path patterns to group nodes into
    /// logical business flows (e.g., "auth", "payment", "notification").
    fn identify_business_flows(
        &self,
        nodes: &[FlowNode],
        _edges: &[FlowEdge],
    ) -> Vec<BusinessFlow> {
        let mut flows = Vec::new();

        // Group by domain tags
        let mut domains: HashMap<String, Vec<&FlowNode>> = HashMap::new();
        for node in nodes {
            for tag in &node.tags {
                domains.entry(tag.clone()).or_default().push(node);
            }
        }

        for (domain, domain_nodes) in &domains {
            if domain_nodes.len() >= 2 {
                flows.push(BusinessFlow {
                    name: format!("{}_flow", domain),
                    description: format!("End-to-end {} execution path", domain),
                    node_sequence: domain_nodes.iter().map(|n| n.symbol.clone()).collect(),
                    estimated_latency_ms: domain_nodes.len() as u64 * 10, // rough estimate
                });
            }
        }

        flows
    }

    // === Helpers ===

    fn extract_symbol_name(line: &str, pattern: &str) -> String {
        // Extract function/class name from declaration line
        let after_pattern = line.split(pattern).nth(1).unwrap_or(line);
        let name = after_pattern
            .trim()
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("unknown");
        if name.is_empty() { "unknown".to_string() } else { name.to_string() }
    }

    fn classify_tags(symbol: &str) -> Vec<String> {
        let lower = symbol.to_lowercase();
        let mut tags = Vec::new();

        if lower.contains("auth") || lower.contains("login") || lower.contains("token")
            || lower.contains("jwt") || lower.contains("oauth") {
            tags.push("auth".to_string());
        }
        if lower.contains("pay") || lower.contains("billing") || lower.contains("checkout")
            || lower.contains("invoice") || lower.contains("price") {
            tags.push("payment".to_string());
        }
        if lower.contains("notify") || lower.contains("email") || lower.contains("sms")
            || lower.contains("push") || lower.contains("alert") {
            tags.push("notification".to_string());
        }
        if lower.contains("db") || lower.contains("storage") || lower.contains("cache")
            || lower.contains("redis") || lower.contains("mongo") || lower.contains("sql") {
            tags.push("data".to_string());
        }
        if lower.contains("api") || lower.contains("route") || lower.contains("handler")
            || lower.contains("controller") || lower.contains("endpoint") {
            tags.push("api".to_string());
        }

        if tags.is_empty() {
            tags.push("logic".to_string());
        }
        tags
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_rust_entries() {
        let tracer = ExecutionFlowTracer::new();
        let source = "fn main() {\n    serve();\n}\n";
        let entries = tracer.detect_entries("rust", "main.rs", source);
        assert!(!entries.is_empty());
        assert_eq!(entries[0].depth, 0);
    }

    #[test]
    fn test_trace_flows() {
        let tracer = ExecutionFlowTracer::new();
        let entries = vec![FlowNode {
            symbol: "main".into(), file: "main.rs".into(), line: 1,
            depth: 0, call_probability: 1.0, kind: "entry".into(), tags: vec![],
        }];

        let mut call_graph = HashMap::new();
        call_graph.insert("main".into(), vec![
            ("serve".into(), "main.rs".into(), 3, false, false),
            ("init_db".into(), "db.rs".into(), 10, false, true),
        ]);

        let flow = tracer.trace_flows(&entries, &call_graph, 5);
        assert_eq!(flow.nodes.len(), 3);
        assert_eq!(flow.edges.len(), 2);
    }

    #[test]
    fn test_business_flow_tagging() {
        let tags = ExecutionFlowTracer::classify_tags("auth_login_handler");
        assert!(tags.contains(&"auth".to_string()));
    }
}
