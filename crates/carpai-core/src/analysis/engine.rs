//! Analysis Engine — integrates all analysis modules into a unified API.
//!
//! This is the SINGLE entry point for all code analysis in CarpAI.
//! Every agent, server handler, and CLI command calls through this engine.
//!
//! ## Integrated Modules
//!
//! - ast_splitter: AST-based code chunking for context building
//! - rrf_fusion: Hybrid dense+sparse search with RRF ranking
//! - merkle_dag: O(1) codebase change detection
//! - execution_flow: Entry-point call chain tracing
//! - community_detect: Louvain modularity clustering
//! - design_verify: Design doc ↔ code cross-validation
//! - tool_profile: Per-role tool gating

use crate::analysis::{
    ast_splitter::{AstSplitter, CodeChunk},
    community_detect::{ArchitectureSummary, CommunityDetector, SymbolEdge},
    design_verify::{DesignVerifier, VerificationResult},
    execution_flow::{ExecutionFlowGraph, ExecutionFlowTracer},
    merkle_dag::{ChangeSet, MerkleDag, MerkleSnapshot},
    tool_profile::{AgentRole, ProfileSummary, ToolMeta, ToolProfileRegistry},
};

/// Unified analysis engine — combines all analysis capabilities
pub struct AnalysisEngine {
    pub splitter: AstSplitter,
    pub profiles: ToolProfileRegistry,
    pub role: AgentRole,
}

impl AnalysisEngine {
    /// Create engine for a specific agent role
    pub fn new(role: AgentRole) -> Self {
        Self {
            splitter: AstSplitter::new(),
            profiles: ToolProfileRegistry::new(),
            role,
        }
    }

    // === Context Building ===

    /// Split a source file into AST-aware chunks for context injection
    pub fn chunk_file(&self, file_path: &str, source: &str) -> Vec<CodeChunk> {
        self.splitter.split_file(file_path, source)
    }

    // === Architecture Analysis ===

    /// Detect communities from dependency graph edges
    pub fn detect_communities(&self, edges: &[SymbolEdge]) -> ArchitectureSummary {
        let detector = CommunityDetector::new();
        let result = detector.detect(edges);
        detector.summarize(&result)
    }

    /// Generate Mermaid architecture diagram from communities + edges
    pub fn generate_mermaid(&self, edges: &[SymbolEdge], title: &str) -> String {
        let detector = CommunityDetector::new();
        let result = detector.detect(edges);

        let mut mermaid = format!("graph TD\n    title[\"{}\"]\n", title);

        // Nodes per community
        for (comm_id, members) in &result.communities {
            mermaid.push_str(&format!("    subgraph community_{}[\"Module {}\"]\n", comm_id, comm_id + 1));
            for member in members.iter().take(10) {
                let short = member.split("::").last().unwrap_or(member);
                mermaid.push_str(&format!("        {}[\"{}\"]\n", member.replace("::", "_"), short));
            }
            mermaid.push_str("    end\n");
        }

        // Edges
        for edge in edges {
            let from = edge.from.replace("::", "_");
            let to = edge.to.replace("::", "_");
            mermaid.push_str(&format!("    {} --> {}\n", from, to));
        }

        mermaid
    }

    /// Trace execution flow from entry points through call graph
    pub fn trace_execution(
        &self,
        language: &str,
        file: &str,
        source: &str,
        call_graph: &std::collections::HashMap<String, Vec<(String, String, usize, bool, bool)>>,
    ) -> ExecutionFlowGraph {
        let tracer = ExecutionFlowTracer::new();
        let entries = tracer.detect_entries(language, file, source);
        tracer.trace_flows(&entries, call_graph, 10)
    }

    // === Change Detection ===

    /// Check if codebase has changed since last snapshot
    pub fn detect_changes(&self, root_dir: &str) -> Result<ChangeSet, String> {
        let dag = MerkleDag::new();
        let snapshot = dag.compute_snapshot(root_dir)?;
        Ok(dag.diff(&snapshot))
    }

    // === Design Verification ===

    /// Verify design docs against actual code
    pub fn verify_design(
        doc_path: &str,
        doc_content: &str,
        code_symbols: &std::collections::HashSet<String>,
        route_map: &std::collections::HashMap<String, String>,
    ) -> Vec<VerificationResult> {
        let mut verifier = DesignVerifier::new();
        verifier.index_document(doc_path, doc_content);
        verifier.verify(code_symbols, route_map)
    }

    // === Tool Management ===

    /// Get available tools for current role
    pub fn available_tools(&self) -> Vec<&ToolMeta> {
        self.profiles.tools_for_role(self.role)
    }

    /// Get profile summary for this engine
    pub fn profile_summary(&self) -> ProfileSummary {
        self.profiles.profile_summary(self.role)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_engine_creation_per_role() {
        for role in [AgentRole::Architect, AgentRole::Developer, AgentRole::Reviewer] {
            let engine = AnalysisEngine::new(role);
            assert!(!engine.available_tools().is_empty());
        }
    }

    #[test]
    fn test_basic_workflow() {
        let engine = AnalysisEngine::new(AgentRole::Architect);

        // Architecture review: detect communities from a simple graph
        let edges = vec![
            SymbolEdge { from: "a".into(), to: "b".into(), weight: 1.0 },
            SymbolEdge { from: "b".into(), to: "c".into(), weight: 1.0 },
        ];
        let summary = engine.detect_communities(&edges);
        assert!(summary.community_count >= 1);

        // Context building: split a source file
        let chunks = engine.chunk_file("test.rs", "fn main() {}\nstruct Foo {}\n");
        assert!(!chunks.is_empty());
    }
}
