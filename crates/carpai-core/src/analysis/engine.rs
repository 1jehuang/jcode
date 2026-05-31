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
    classifier::{ClassificationRequest, ClassificationResponse, LlmClassifier},
    community_detect::{ArchitectureSummary, CommunityDetector, SymbolEdge},
    context_pruner::{ContextPruner, PruneResult},
    design_verify::{DesignVerifier, VerificationResult},
    execution_flow::{ExecutionFlowGraph, ExecutionFlowTracer},
    merkle_dag::{ChangeSet, MerkleDag},
    rrf_fusion::RrfFusion,
    security_scanner::SecurityScanner,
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

    // ── Phase 2/5: Integrated analysis pipeline ───────────────────

    /// Deep-classify a code change using LLM classifier.
    /// This is the production classifier — calls the model backend for
    /// tool-call-level safety classification (Approve/Deny/Pending).
    pub async fn deep_classify(
        &self,
        tool_name: &str,
        tool_args: &serde_json::Value,
        user_prompt: Option<&str>,
    ) -> ClassificationResponse {
        let classifier = LlmClassifier::new();
        let request = ClassificationRequest {
            tool_name: tool_name.to_string(),
            tool_args: tool_args.clone(),
            context: serde_json::json!({"role": format!("{:?}", self.role)}),
            user_prompt: user_prompt.map(|s| s.to_string()),
        };
        classifier.classify(request).await
            .unwrap_or(ClassificationResponse {
                result: crate::analysis::classifier::ClassificationResult::Pending,
                confidence: 0.0,
                reason: "Classifier unavailable".into(),
                rule_matched: None,
            })
    }

    /// Prune context messages to fit token budget
    pub fn prune_context(
        &self,
        messages: Vec<crate::analysis::context_pruner::ContextMessage>,
        max_tokens: usize,
    ) -> PruneResult {
        let pruner = ContextPruner::new(max_tokens);
        pruner.prune(messages)
    }

    /// Scan source code for security issues
    pub fn scan_security(&self, file_path: &str, source: &str) -> Vec<String> {
        let scanner = SecurityScanner::new();
        scanner.scan_file(file_path, source)
            .into_iter()
            .map(|f| format!("[{}:{}] {}", f.file, f.line, f.description))
            .collect()
    }

    /// Fuse dense + sparse search results with RRF ranking
    pub fn fuse_search(
        &self,
        dense: &[crate::analysis::rrf_fusion::SearchResult],
        sparse: &[crate::analysis::rrf_fusion::SearchResult],
        top_k: usize,
    ) -> Vec<String> {
        let fusion = RrfFusion::new();
        fusion.fuse(dense, sparse, top_k)
            .into_iter()
            .map(|r| format!("{} (score: {:.2})", r.file_path, r.rrf_score))
            .collect()
    }

    /// Full analysis pipeline for a code change (classify + prune + security)
    pub async fn full_pipeline(
        &self,
        file_path: &str,
        source: &str,
        tool_name: &str,
        context_messages: Vec<crate::analysis::context_pruner::ContextMessage>,
        max_tokens: usize,
    ) -> FullAnalysisResult {
        // 1. Deep classify the code change
        let classification = self.deep_classify(
            tool_name,
            &serde_json::json!({"file": file_path}),
            Some("Classify this code change for safety"),
        ).await;

        // 2. Prune context
        let pruned = self.prune_context(context_messages, max_tokens);

        // 3. Security scan
        let security_issues = self.scan_security(file_path, source);

        FullAnalysisResult {
            category: format!("{:?}", classification.result),
            confidence: classification.confidence,
            pruned_tokens: pruned.remaining_tokens,
            security_issues,
        }
    }
}

/// Result of a full analysis pipeline run
#[derive(Debug, Clone)]
pub struct FullAnalysisResult {
    pub category: String,
    pub confidence: f64,
    pub pruned_tokens: usize,
    pub security_issues: Vec<String>,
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
